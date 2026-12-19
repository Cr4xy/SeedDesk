//! Binary `SceneRing` delta protocol and checked little-endian codec. Senders
//! place encoded batches in shared memory and name them by `(offset, len)`
//! slices; receivers decode a private copy of each slice.

use serde::{Deserialize, Serialize};

use crate::{
    nodes::{check_finite, check_unit_interval},
    AnimatableProperty, AnimationBinding, AnimationCurve, AnimationTrack, AnimationValue, BoxFill,
    BoxShadow, ClipShape, ColorRgba, ContourBand, ControlAnchor, CornerSpec, FillRule,
    ImageSampling, Keyframe, LightSource, LiveSource, LoopMode, MagneticDipole, MaterialInput,
    MaterialRef, NodeId, NodeKind, PositionedGlyph, RectF, ResourceId, SceneBudget, SceneError,
    SceneId, SceneNode, ShaderId, ShownLine, ShownTextMeta, SourceLocation, SpringSpec, StrokeCap,
    StrokeJoin, SurfaceId, TileCacheHint, Transform3D, VectorFill, VectorPathCommand, VectorStroke,
    Vertex3D,
};

/// One retained-scene mutation transported inside a [`SceneDeltaBatch`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum SceneDelta {
    Reset {
        scene_id: SceneId,
    },
    SetRoot(Option<NodeId>),
    UpsertNode(SceneNode),
    RemoveNode(NodeId),
    SetChildren {
        parent: NodeId,
        children: Vec<NodeId>,
    },
    SetTransform {
        node: NodeId,
        transform: Transform3D,
    },
    SetOpacity {
        node: NodeId,
        opacity: f32,
    },
    SetVisible {
        node: NodeId,
        visible: bool,
    },
    SetAnimations {
        node: NodeId,
        animations: Vec<AnimationBinding>,
    },
    Commit {
        sequence: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneDeltaBatch {
    pub scene_id: SceneId,
    pub sequence: u64,
    pub deltas: Vec<SceneDelta>,
}

const BATCH_MAGIC: [u8; 4] = *b"SDDB";
const BATCH_VERSION: u32 = 1;

impl SceneDeltaBatch {
    /// Encodes this batch into a deterministic little-endian byte buffer while
    /// validating finite floats, geometry, animations, and `budget`.
    pub fn encode_batch(&self, budget: &SceneBudget) -> Result<Vec<u8>, SceneError> {
        let mut w = Writer::new(budget.max_delta_bytes);
        w.write_bytes(&BATCH_MAGIC)?;
        w.write_u32(BATCH_VERSION)?;
        w.write_u64(self.scene_id.0)?;
        w.write_u64(self.sequence)?;
        w.write_slice(&self.deltas, |w, delta| encode_delta(w, delta, budget))?;
        Ok(w.finish())
    }

    /// Decodes a binary batch from `bytes`, rejecting truncated input, trailing
    /// garbage, unknown tags, non-finite values, invalid geometry/animations,
    /// and any `budget` violation without panicking.
    pub fn decode_batch(bytes: &[u8], budget: &SceneBudget) -> Result<Self, SceneError> {
        check_budget("max_delta_bytes", budget.max_delta_bytes, bytes.len())?;
        let mut r = Reader::new(bytes);
        if r.read_array::<4>()? != BATCH_MAGIC || r.read_u32()? != BATCH_VERSION {
            return Err(SceneError::CodecInvalidHeader);
        }
        let scene_id = SceneId(r.read_u64()?);
        let sequence = r.read_u64()?;
        // Each delta needs at least 1 tag byte; cap preallocation safely.
        let deltas = r.read_vec_checked(1, 256, |r| decode_delta(r, budget))?;
        if r.remaining() != 0 {
            return Err(SceneError::CodecInvalidHeader);
        }
        Ok(Self {
            scene_id,
            sequence,
            deltas,
        })
    }
}

pub fn encode_batch(batch: &SceneDeltaBatch, budget: &SceneBudget) -> Result<Vec<u8>, SceneError> {
    batch.encode_batch(budget)
}

pub fn decode_batch(bytes: &[u8], budget: &SceneBudget) -> Result<SceneDeltaBatch, SceneError> {
    SceneDeltaBatch::decode_batch(bytes, budget)
}

fn check_budget(resource: &'static str, limit: usize, actual: usize) -> Result<(), SceneError> {
    if actual > limit {
        return Err(SceneError::BudgetExceeded {
            resource,
            limit,
            actual,
        });
    }
    Ok(())
}

fn invalid_tag(kind: &'static str, tag: u8) -> SceneError {
    SceneError::CodecInvalidTag { kind, tag }
}

struct Writer {
    buf: Vec<u8>,
    max_bytes: usize,
}

impl Writer {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
        }
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }

    fn reserve_checked(&self, extra: usize) -> Result<(), SceneError> {
        check_budget(
            "max_delta_bytes",
            self.max_bytes,
            self.buf.len().saturating_add(extra),
        )
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), SceneError> {
        self.reserve_checked(bytes.len())?;
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    fn write_u8(&mut self, v: u8) -> Result<(), SceneError> {
        self.write_bytes(&[v])
    }

    fn write_bool(&mut self, v: bool) -> Result<(), SceneError> {
        self.write_u8(u8::from(v))
    }

    fn write_u16(&mut self, v: u16) -> Result<(), SceneError> {
        self.write_bytes(&v.to_le_bytes())
    }

    fn write_u32(&mut self, v: u32) -> Result<(), SceneError> {
        self.write_bytes(&v.to_le_bytes())
    }

    fn write_u64(&mut self, v: u64) -> Result<(), SceneError> {
        self.write_bytes(&v.to_le_bytes())
    }

    fn write_f32(&mut self, v: f32, field: &'static str) -> Result<(), SceneError> {
        check_finite(v, field)?;
        self.write_bytes(&v.to_le_bytes())
    }

    fn write_f32_slice(&mut self, values: &[f32], field: &'static str) -> Result<(), SceneError> {
        for &v in values {
            self.write_f32(v, field)?;
        }
        Ok(())
    }

    fn write_len(&mut self, len: usize) -> Result<(), SceneError> {
        let Ok(n) = u32::try_from(len) else {
            return Err(SceneError::BudgetExceeded {
                resource: "max_delta_bytes",
                limit: self.max_bytes,
                actual: len,
            });
        };
        self.write_u32(n)
    }

    fn write_str(&mut self, s: &str) -> Result<(), SceneError> {
        self.write_len(s.len())?;
        self.write_bytes(s.as_bytes())
    }

    fn write_opt<T>(
        &mut self,
        opt: Option<T>,
        write: impl FnOnce(&mut Self, T) -> Result<(), SceneError>,
    ) -> Result<(), SceneError> {
        match opt {
            None => self.write_u8(0),
            Some(v) => {
                self.write_u8(1)?;
                write(self, v)
            }
        }
    }

    fn write_slice<T>(
        &mut self,
        items: &[T],
        mut write: impl FnMut(&mut Self, &T) -> Result<(), SceneError>,
    ) -> Result<(), SceneError> {
        self.write_len(items.len())?;
        for item in items {
            write(self, item)?;
        }
        Ok(())
    }

    fn write_color(&mut self, c: ColorRgba, field: &'static str) -> Result<(), SceneError> {
        self.write_f32_slice(&c.0, field)
    }

    fn write_rect(&mut self, r: RectF, field: &'static str) -> Result<(), SceneError> {
        r.validate(field)?;
        self.write_f32_slice(&[r.x, r.y, r.width, r.height], field)
    }

    fn write_transform(&mut self, t: Transform3D) -> Result<(), SceneError> {
        self.write_f32_slice(&t.to_cols_array(), "transform")
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], SceneError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(SceneError::CodecUnexpectedEof)?;
        if end > self.bytes.len() {
            return Err(SceneError::CodecUnexpectedEof);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], SceneError> {
        let slice = self.read_slice(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_u8(&mut self) -> Result<u8, SceneError> {
        Ok(self.read_array::<1>()?[0])
    }

    fn read_bool(&mut self) -> Result<bool, SceneError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            tag => Err(invalid_tag("bool", tag)),
        }
    }

    fn read_u16(&mut self) -> Result<u16, SceneError> {
        Ok(u16::from_le_bytes(self.read_array::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32, SceneError> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64, SceneError> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_f32(&mut self, field: &'static str) -> Result<f32, SceneError> {
        let v = f32::from_le_bytes(self.read_array::<4>()?);
        check_finite(v, field)?;
        Ok(v)
    }

    fn read_f32_array<const N: usize>(
        &mut self,
        field: &'static str,
    ) -> Result<[f32; N], SceneError> {
        let mut out = [0.0_f32; N];
        for slot in &mut out {
            *slot = self.read_f32(field)?;
        }
        Ok(out)
    }

    fn read_str(&mut self) -> Result<String, SceneError> {
        let len = self.read_u32()? as usize;
        let slice = self.read_slice(len)?;
        // Validate the owned copy, not the input: input read twice could
        // differ between the check and the copy if another process wrote it.
        String::from_utf8(slice.to_vec()).map_err(|_| SceneError::CodecInvalidUtf8)
    }

    fn read_opt<T>(
        &mut self,
        kind: &'static str,
        read: impl FnOnce(&mut Self) -> Result<T, SceneError>,
    ) -> Result<Option<T>, SceneError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(read(self)?)),
            tag => Err(invalid_tag(kind, tag)),
        }
    }

    fn read_color(&mut self, field: &'static str) -> Result<ColorRgba, SceneError> {
        Ok(ColorRgba(self.read_f32_array(field)?))
    }

    fn read_rect(&mut self, field: &'static str) -> Result<RectF, SceneError> {
        let [x, y, width, height] = self.read_f32_array(field)?;
        let rect = RectF {
            x,
            y,
            width,
            height,
        };
        rect.validate(field)?;
        Ok(rect)
    }

    fn read_transform(&mut self) -> Result<Transform3D, SceneError> {
        Ok(Transform3D::from_cols_array(
            self.read_f32_array("transform")?,
        ))
    }

    fn read_vec_checked<T>(
        &mut self,
        min_item_bytes: usize,
        max_prealloc: usize,
        mut read: impl FnMut(&mut Self) -> Result<T, SceneError>,
    ) -> Result<Vec<T>, SceneError> {
        let count = self.read_u32()? as usize;
        let needed = count
            .checked_mul(min_item_bytes)
            .ok_or(SceneError::CodecUnexpectedEof)?;
        if needed > self.remaining() {
            return Err(SceneError::CodecUnexpectedEof);
        }
        let mut out = Vec::with_capacity(count.min(max_prealloc));
        for _ in 0..count {
            out.push(read(self)?);
        }
        Ok(out)
    }

    fn read_bounded_vec<T>(
        &mut self,
        resource: &'static str,
        limit: usize,
        min_item_bytes: usize,
        mut read: impl FnMut(&mut Self) -> Result<T, SceneError>,
    ) -> Result<Vec<T>, SceneError> {
        let count = self.read_u32()? as usize;
        check_budget(resource, limit, count)?;
        let needed = count
            .checked_mul(min_item_bytes)
            .ok_or(SceneError::CodecUnexpectedEof)?;
        if needed > self.remaining() {
            return Err(SceneError::CodecUnexpectedEof);
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(read(self)?);
        }
        Ok(out)
    }
}

fn encode_delta(
    w: &mut Writer,
    delta: &SceneDelta,
    budget: &SceneBudget,
) -> Result<(), SceneError> {
    match delta {
        SceneDelta::Reset { scene_id } => {
            w.write_u8(0)?;
            w.write_u64(scene_id.0)
        }
        SceneDelta::SetRoot(root) => {
            w.write_u8(1)?;
            w.write_opt(root.map(|id| id.0), Writer::write_u64)
        }
        SceneDelta::UpsertNode(node) => {
            node.validate(budget)?;
            w.write_u8(2)?;
            encode_node(w, node, budget)
        }
        SceneDelta::RemoveNode(id) => {
            w.write_u8(3)?;
            w.write_u64(id.0)
        }
        SceneDelta::SetChildren { parent, children } => {
            check_budget("max_nodes", budget.max_nodes, children.len())?;
            w.write_u8(4)?;
            w.write_u64(parent.0)?;
            w.write_slice(children, |w, child| w.write_u64(child.0))
        }
        SceneDelta::SetTransform { node, transform } => {
            w.write_u8(5)?;
            w.write_u64(node.0)?;
            w.write_transform(*transform)
        }
        SceneDelta::SetOpacity { node, opacity } => {
            check_unit_interval(*opacity, "set_opacity.opacity")?;
            w.write_u8(6)?;
            w.write_u64(node.0)?;
            w.write_f32(*opacity, "set_opacity.opacity")
        }
        SceneDelta::SetVisible { node, visible } => {
            w.write_u8(7)?;
            w.write_u64(node.0)?;
            w.write_bool(*visible)
        }
        SceneDelta::SetAnimations { node, animations } => {
            check_budget(
                "max_animations_per_node",
                budget.max_animations_per_node,
                animations.len(),
            )?;
            for binding in animations {
                binding.validate()?;
            }
            w.write_u8(8)?;
            w.write_u64(node.0)?;
            w.write_slice(animations, encode_animation_binding)
        }
        SceneDelta::Commit { sequence } => {
            w.write_u8(9)?;
            w.write_u64(*sequence)
        }
    }
}

fn decode_delta(r: &mut Reader<'_>, budget: &SceneBudget) -> Result<SceneDelta, SceneError> {
    match r.read_u8()? {
        0 => Ok(SceneDelta::Reset {
            scene_id: SceneId(r.read_u64()?),
        }),
        1 => Ok(SceneDelta::SetRoot(
            r.read_opt("Option<u64>", Reader::read_u64)?.map(NodeId),
        )),
        2 => {
            let node = decode_node(r, budget)?;
            node.validate(budget)?;
            Ok(SceneDelta::UpsertNode(node))
        }
        3 => Ok(SceneDelta::RemoveNode(NodeId(r.read_u64()?))),
        4 => Ok(SceneDelta::SetChildren {
            parent: NodeId(r.read_u64()?),
            children: r.read_bounded_vec("max_nodes", budget.max_nodes, 8, |r| {
                Ok(NodeId(r.read_u64()?))
            })?,
        }),
        5 => Ok(SceneDelta::SetTransform {
            node: NodeId(r.read_u64()?),
            transform: r.read_transform()?,
        }),
        6 => {
            let node = NodeId(r.read_u64()?);
            let opacity = r.read_f32("set_opacity.opacity")?;
            check_unit_interval(opacity, "set_opacity.opacity")?;
            Ok(SceneDelta::SetOpacity { node, opacity })
        }
        7 => Ok(SceneDelta::SetVisible {
            node: NodeId(r.read_u64()?),
            visible: r.read_bool()?,
        }),
        8 => Ok(SceneDelta::SetAnimations {
            node: NodeId(r.read_u64()?),
            animations: r.read_bounded_vec(
                "max_animations_per_node",
                budget.max_animations_per_node,
                2,
                |r| {
                    let binding = decode_animation_binding(r)?;
                    binding.validate()?;
                    Ok(binding)
                },
            )?,
        }),
        9 => Ok(SceneDelta::Commit {
            sequence: r.read_u64()?,
        }),
        tag => Err(invalid_tag("SceneDelta", tag)),
    }
}

fn encode_node(w: &mut Writer, node: &SceneNode, budget: &SceneBudget) -> Result<(), SceneError> {
    w.write_u64(node.id.0)?;
    w.write_bool(node.visible)?;
    w.write_u64(node.generation)?;
    encode_node_kind(w, &node.kind, budget)?;
    w.write_slice(&node.animations, encode_animation_binding)?;
    w.write_opt(node.shown_text.as_ref(), |w, meta| {
        w.write_u64(meta.node.0)?;
        w.write_str(&meta.text)?;
        w.write_opt(meta.language.as_deref(), Writer::write_str)
    })?;
    w.write_opt(node.control_anchor.as_ref(), |w, anchor| {
        w.write_u64(anchor.node.0)?;
        w.write_str(&anchor.role)?;
        w.write_str(&anchor.name)?;
        w.write_rect(anchor.bounds, "control_anchor.bounds")
    })
}

fn decode_node(r: &mut Reader<'_>, budget: &SceneBudget) -> Result<SceneNode, SceneError> {
    let id = NodeId(r.read_u64()?);
    let visible = r.read_bool()?;
    let generation = r.read_u64()?;
    let kind = decode_node_kind(r, budget)?;
    let animations = r.read_bounded_vec(
        "max_animations_per_node",
        budget.max_animations_per_node,
        2,
        decode_animation_binding,
    )?;
    let shown_text = r.read_opt("Option<ShownTextMeta>", |r| {
        Ok(ShownTextMeta {
            node: NodeId(r.read_u64()?),
            text: r.read_str()?,
            language: r.read_opt("Option<String>", Reader::read_str)?,
        })
    })?;
    let control_anchor = r.read_opt("Option<ControlAnchor>", |r| {
        Ok(ControlAnchor {
            node: NodeId(r.read_u64()?),
            role: r.read_str()?,
            name: r.read_str()?,
            bounds: r.read_rect("control_anchor.bounds")?,
        })
    })?;
    Ok(SceneNode {
        id,
        visible,
        kind,
        animations,
        shown_text,
        control_anchor,
        generation,
    })
}

fn encode_corners(w: &mut Writer, corners: [CornerSpec; 4]) -> Result<(), SceneError> {
    for corner in corners {
        match corner {
            CornerSpec::Square => w.write_u8(0)?,
            CornerSpec::Radius(r) => {
                w.write_u8(1)?;
                w.write_f32(r, "corner.radius")?;
            }
            CornerSpec::Cut(c) => {
                w.write_u8(2)?;
                w.write_f32(c, "corner.cut")?;
            }
            CornerSpec::Scoop(s) => {
                w.write_u8(3)?;
                w.write_f32(s, "corner.scoop")?;
            }
        }
    }
    Ok(())
}

fn decode_corners(r: &mut Reader<'_>) -> Result<[CornerSpec; 4], SceneError> {
    let mut out = [CornerSpec::Square; 4];
    for slot in &mut out {
        *slot = match r.read_u8()? {
            0 => CornerSpec::Square,
            1 => CornerSpec::Radius(r.read_f32("corner.radius")?),
            2 => CornerSpec::Cut(r.read_f32("corner.cut")?),
            3 => CornerSpec::Scoop(r.read_f32("corner.scoop")?),
            tag => return Err(invalid_tag("CornerSpec", tag)),
        };
    }
    Ok(out)
}

fn encode_node_kind(
    w: &mut Writer,
    kind: &NodeKind,
    _budget: &SceneBudget,
) -> Result<(), SceneError> {
    match kind {
        NodeKind::Group {
            transform,
            clip,
            opacity,
            tile_cache,
            children,
        } => {
            w.write_u8(0)?;
            w.write_transform(*transform)?;
            match clip {
                None => w.write_u8(0)?,
                Some(ClipShape::Rect(rect)) => {
                    w.write_u8(1)?;
                    w.write_rect(*rect, "clip.rect")?;
                }
                Some(ClipShape::RoundedRect { rect, corners }) => {
                    w.write_u8(2)?;
                    w.write_rect(*rect, "clip.rect")?;
                    encode_corners(w, *corners)?;
                }
            }
            w.write_f32(*opacity, "group.opacity")?;
            w.write_u8(match tile_cache {
                TileCacheHint::Auto => 0,
                TileCacheHint::Cache => 1,
                TileCacheHint::Dynamic => 2,
            })?;
            w.write_slice(children, |w, child| w.write_u64(child.0))
        }
        NodeKind::SdfBox {
            bounds,
            corners,
            fill,
            border_width,
            border_color,
            shadow,
        } => {
            w.write_u8(1)?;
            w.write_rect(*bounds, "sdf_box.bounds")?;
            encode_corners(w, *corners)?;
            match *fill {
                BoxFill::Solid(c) => {
                    w.write_u8(0)?;
                    w.write_color(c, "box_fill.solid")?;
                }
                BoxFill::LinearGradient {
                    start,
                    end,
                    from,
                    to,
                } => {
                    w.write_u8(1)?;
                    w.write_f32_slice(&start, "box_fill.linear.start")?;
                    w.write_f32_slice(&end, "box_fill.linear.end")?;
                    w.write_color(from, "box_fill.linear.from")?;
                    w.write_color(to, "box_fill.linear.to")?;
                }
                BoxFill::RadialGradient {
                    center,
                    radius,
                    from,
                    to,
                } => {
                    w.write_u8(2)?;
                    w.write_f32_slice(&center, "box_fill.radial.center")?;
                    w.write_f32(radius, "box_fill.radial.radius")?;
                    w.write_color(from, "box_fill.radial.from")?;
                    w.write_color(to, "box_fill.radial.to")?;
                }
            }
            w.write_f32(*border_width, "sdf_box.border_width")?;
            w.write_color(*border_color, "sdf_box.border_color")?;
            w.write_opt(*shadow, |w, s| {
                w.write_f32_slice(&s.offset, "box_shadow.offset")?;
                w.write_f32(s.blur_radius, "box_shadow.blur_radius")?;
                w.write_f32(s.spread, "box_shadow.spread")?;
                w.write_color(s.color, "box_shadow.color")
            })
        }
        NodeKind::GlyphRun {
            bounds,
            origin,
            color,
            font_id,
            font_size_px,
            glyphs,
            shown_line,
        } => {
            w.write_u8(2)?;
            w.write_rect(*bounds, "glyph_run.bounds")?;
            w.write_f32_slice(origin, "glyph_run.origin")?;
            w.write_color(*color, "glyph_run.color")?;
            w.write_u32(*font_id)?;
            w.write_f32(*font_size_px, "glyph_run.font_size_px")?;
            w.write_slice(glyphs, |w, g| {
                w.write_u32(g.glyph_id)?;
                w.write_f32(g.x, "glyph.x")?;
                w.write_f32(g.y, "glyph.y")?;
                w.write_f32(g.advance, "glyph.advance")
            })?;
            w.write_opt(shown_line.as_ref(), |w, line| {
                w.write_str(&line.text)?;
                w.write_f32(line.baseline, "shown_line.baseline")?;
                w.write_rect(line.bounds, "shown_line.bounds")?;
                w.write_opt(line.language.as_deref(), Writer::write_str)
            })
        }
        NodeKind::VectorPath {
            bounds,
            commands,
            fill,
            stroke,
            fill_rule,
        } => {
            w.write_u8(3)?;
            w.write_rect(*bounds, "vector_path.bounds")?;
            w.write_slice(commands, |w, &cmd| match cmd {
                VectorPathCommand::MoveTo { x, y } => {
                    w.write_u8(0)?;
                    w.write_f32_slice(&[x, y], "vector_path.command")
                }
                VectorPathCommand::LineTo { x, y } => {
                    w.write_u8(1)?;
                    w.write_f32_slice(&[x, y], "vector_path.command")
                }
                VectorPathCommand::QuadTo { x1, y1, x, y } => {
                    w.write_u8(2)?;
                    w.write_f32_slice(&[x1, y1, x, y], "vector_path.command")
                }
                VectorPathCommand::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    w.write_u8(3)?;
                    w.write_f32_slice(&[x1, y1, x2, y2, x, y], "vector_path.command")
                }
                VectorPathCommand::Close => w.write_u8(4),
            })?;
            match *fill {
                None => w.write_u8(0)?,
                Some(VectorFill::Solid(c)) => {
                    w.write_u8(1)?;
                    w.write_color(c, "vector_fill.solid")?;
                }
                Some(VectorFill::LinearGradient {
                    start,
                    end,
                    from,
                    to,
                }) => {
                    w.write_u8(2)?;
                    w.write_f32_slice(&start, "vector_fill.linear.start")?;
                    w.write_f32_slice(&end, "vector_fill.linear.end")?;
                    w.write_color(from, "vector_fill.linear.from")?;
                    w.write_color(to, "vector_fill.linear.to")?;
                }
                Some(VectorFill::RadialGradient {
                    center,
                    radius,
                    from,
                    to,
                }) => {
                    w.write_u8(3)?;
                    w.write_f32_slice(&center, "vector_fill.radial.center")?;
                    w.write_f32(radius, "vector_fill.radial.radius")?;
                    w.write_color(from, "vector_fill.radial.from")?;
                    w.write_color(to, "vector_fill.radial.to")?;
                }
            }
            w.write_opt(*stroke, |w, s| {
                w.write_color(s.color, "vector_stroke.color")?;
                w.write_f32(s.width, "vector_stroke.width")?;
                w.write_u8(match s.cap {
                    StrokeCap::Butt => 0,
                    StrokeCap::Round => 1,
                    StrokeCap::Square => 2,
                })?;
                w.write_u8(match s.join {
                    StrokeJoin::Miter => 0,
                    StrokeJoin::Round => 1,
                    StrokeJoin::Bevel => 2,
                })?;
                w.write_f32(s.miter_limit, "vector_stroke.miter_limit")
            })?;
            w.write_u8(match fill_rule {
                FillRule::NonZero => 0,
                FillRule::EvenOdd => 1,
            })
        }
        NodeKind::Image {
            bounds,
            source_rect,
            resource_id,
            tint,
            sampling,
        } => {
            w.write_u8(4)?;
            w.write_rect(*bounds, "image.bounds")?;
            w.write_rect(*source_rect, "image.source_rect")?;
            w.write_u64(resource_id.0)?;
            w.write_color(*tint, "image.tint")?;
            w.write_u8(match sampling {
                ImageSampling::ExactBox => 0,
                ImageSampling::Bilinear => 1,
            })
        }
        NodeKind::ExternalSurface {
            bounds,
            surface_id,
            buffer_id,
            source_rect,
            opacity,
            color_description_id,
        } => {
            w.write_u8(5)?;
            w.write_rect(*bounds, "external_surface.bounds")?;
            w.write_u64(surface_id.0)?;
            w.write_u64(*buffer_id)?;
            w.write_rect(*source_rect, "external_surface.source_rect")?;
            w.write_f32(*opacity, "external_surface.opacity")?;
            w.write_opt(*color_description_id, Writer::write_u64)
        }
        NodeKind::Mesh3D {
            bounds,
            vertices,
            indices,
            material,
            lights,
        } => {
            w.write_u8(6)?;
            w.write_rect(*bounds, "mesh3d.bounds")?;
            w.write_slice(vertices, |w, v| {
                w.write_f32_slice(&v.pos, "vertex3d.pos")?;
                w.write_f32_slice(&v.normal, "vertex3d.normal")?;
                w.write_f32_slice(&v.uv, "vertex3d.uv")
            })?;
            w.write_slice(indices, |w, &idx| w.write_u32(idx))?;
            w.write_opt(material.shader_id.map(|s| s.0), Writer::write_u64)?;
            w.write_color(material.base_color, "material.base_color")?;
            w.write_f32(material.roughness, "material.roughness")?;
            w.write_f32(material.metallic, "material.metallic")?;
            w.write_opt(material.albedo_texture.map(|r| r.0), Writer::write_u64)?;
            w.write_opt(material.normal_texture.map(|r| r.0), Writer::write_u64)?;
            w.write_slice(lights, |w, &light| match light {
                LightSource::Directional {
                    direction,
                    color,
                    intensity,
                } => {
                    w.write_u8(0)?;
                    w.write_f32_slice(&direction, "light.directional.direction")?;
                    w.write_color(color, "light.directional.color")?;
                    w.write_f32(intensity, "light.directional.intensity")
                }
                LightSource::Point {
                    position,
                    color,
                    intensity,
                    radius,
                } => {
                    w.write_u8(1)?;
                    w.write_f32_slice(&position, "light.point.position")?;
                    w.write_color(color, "light.point.color")?;
                    w.write_f32(intensity, "light.point.intensity")?;
                    w.write_f32(radius, "light.point.radius")
                }
                LightSource::PointerBound {
                    z_height,
                    color,
                    intensity,
                    radius,
                } => {
                    w.write_u8(2)?;
                    w.write_f32(z_height, "light.pointer_bound.z_height")?;
                    w.write_color(color, "light.pointer_bound.color")?;
                    w.write_f32(intensity, "light.pointer_bound.intensity")?;
                    w.write_f32(radius, "light.pointer_bound.radius")
                }
            })
        }
        NodeKind::MaterialPass {
            bounds,
            shader_id,
            uniforms,
            inputs,
            ping_pong_id,
            quality_cost,
        } => {
            w.write_u8(7)?;
            w.write_rect(*bounds, "material_pass.bounds")?;
            w.write_u64(shader_id.0)?;
            w.write_f32_slice(uniforms, "material_pass.uniforms")?;
            w.write_slice(inputs, |w, &input| match input {
                MaterialInput::Resource(id) => {
                    w.write_u8(0)?;
                    w.write_u64(id.0)
                }
                MaterialInput::Surface(id) => {
                    w.write_u8(1)?;
                    w.write_u64(id.0)
                }
                MaterialInput::Backdrop => w.write_u8(2),
                MaterialInput::PingPong(id) => {
                    w.write_u8(3)?;
                    w.write_u64(id)
                }
            })?;
            w.write_opt(*ping_pong_id, Writer::write_u64)?;
            w.write_u16(*quality_cost)
        }
        NodeKind::BackdropBlur {
            bounds,
            corners,
            blur_radius,
            tint,
        } => {
            w.write_u8(8)?;
            w.write_rect(*bounds, "backdrop_blur.bounds")?;
            encode_corners(w, *corners)?;
            w.write_f32(*blur_radius, "backdrop_blur.blur_radius")?;
            w.write_color(*tint, "backdrop_blur.tint")
        }
        NodeKind::ControlAnchorNode {
            control_id,
            role,
            name,
            bounds,
            source,
        } => {
            w.write_u8(9)?;
            w.write_str(control_id)?;
            w.write_str(role)?;
            w.write_str(name)?;
            w.write_rect(*bounds, "control_anchor_node.bounds")?;
            w.write_opt(source.as_ref(), |w, src| {
                w.write_str(&src.file)?;
                w.write_u32(src.line)?;
                w.write_u32(src.col)
            })
        }
        NodeKind::SolidRuns { bounds, runs } => {
            w.write_u8(10)?;
            w.write_rect(*bounds, "solid_runs.bounds")?;
            check_budget(
                "max_solid_runs_per_node",
                crate::nodes::MAX_SOLID_RUNS_PER_NODE,
                runs.len(),
            )?;
            w.write_slice(runs, |w, run| {
                w.write_rect(run.rect, "solid_run.rect")?;
                w.write_bytes(&run.rgba)
            })
        }
        NodeKind::WaveField {
            bounds,
            base,
            crest,
            swell,
            trough,
            speed,
            damping,
            displacement,
            walls,
        } => {
            w.write_u8(11)?;
            w.write_rect(*bounds, "wave_field.bounds")?;
            w.write_color(*base, "wave_field.base")?;
            w.write_color(*crest, "wave_field.crest")?;
            w.write_color(*swell, "wave_field.swell")?;
            w.write_color(*trough, "wave_field.trough")?;
            w.write_f32(*speed, "wave_field.speed")?;
            w.write_f32(*damping, "wave_field.damping")?;
            w.write_f32(*displacement, "wave_field.displacement")?;
            check_budget(
                "max_wave_field_walls",
                crate::nodes::MAX_WAVE_FIELD_WALLS,
                walls.len(),
            )?;
            w.write_slice(walls, |w, wall| w.write_rect(*wall, "wave_field.wall"))
        }
        NodeKind::Optics {
            bounds,
            centre,
            height,
            apex,
            rise,
            red_index,
            dispersion,
            bounces,
            warm,
            walls,
        } => {
            w.write_u8(12)?;
            w.write_rect(*bounds, "optics.bounds")?;
            w.write_u16(centre[0])?;
            w.write_u16(centre[1])?;
            w.write_u16(*height)?;
            w.write_u8(*apex)?;
            w.write_u8(*rise)?;
            w.write_u16(*red_index)?;
            w.write_u16(*dispersion)?;
            w.write_u8(*bounces)?;
            w.write_color(*warm, "optics.warm")?;
            check_budget(
                "max_optics_walls",
                crate::nodes::MAX_OPTICS_WALLS,
                walls.len(),
            )?;
            w.write_slice(walls, |w, wall| w.write_rect(*wall, "optics.wall"))
        }
        NodeKind::ContourChart {
            bounds,
            reach,
            roughness,
            deep,
            ink,
            coast,
            bands,
            walls,
        } => {
            w.write_u8(13)?;
            w.write_rect(*bounds, "contour_chart.bounds")?;
            w.write_f32(*reach, "contour_chart.reach")?;
            w.write_f32(*roughness, "contour_chart.roughness")?;
            w.write_color(*deep, "contour_chart.deep")?;
            w.write_color(*ink, "contour_chart.ink")?;
            w.write_color(*coast, "contour_chart.coast")?;
            check_budget(
                "max_contour_chart_bands",
                crate::nodes::MAX_CONTOUR_CHART_BANDS,
                bands.len(),
            )?;
            w.write_slice(bands, |w, band| {
                w.write_f32(band.level, "contour_band.level")?;
                w.write_color(band.fill, "contour_band.fill")
            })?;
            check_budget(
                "max_contour_chart_walls",
                crate::nodes::MAX_CONTOUR_CHART_WALLS,
                walls.len(),
            )?;
            w.write_slice(walls, |w, wall| w.write_rect(*wall, "contour_chart.wall"))
        }
        NodeKind::MagneticField {
            bounds,
            pitch,
            core,
            strength,
            step,
            glass,
            iron,
            filament,
            dipoles,
        } => {
            w.write_u8(14)?;
            w.write_rect(*bounds, "magnetic_field.bounds")?;
            w.write_f32(*pitch, "magnetic_field.pitch")?;
            w.write_f32(*core, "magnetic_field.core")?;
            w.write_f32(*strength, "magnetic_field.strength")?;
            w.write_f32(*step, "magnetic_field.step")?;
            w.write_color(*glass, "magnetic_field.glass")?;
            w.write_color(*iron, "magnetic_field.iron")?;
            w.write_color(*filament, "magnetic_field.filament")?;
            check_budget(
                "max_magnetic_dipoles",
                crate::nodes::MAX_MAGNETIC_DIPOLES,
                dipoles.len(),
            )?;
            w.write_slice(dipoles, |w, dipole| {
                w.write_f32_slice(&dipole.north, "magnetic_dipole.north")?;
                w.write_f32_slice(&dipole.south, "magnetic_dipole.south")
            })
        }
    }
}

fn decode_node_kind(r: &mut Reader<'_>, budget: &SceneBudget) -> Result<NodeKind, SceneError> {
    match r.read_u8()? {
        0 => Ok(NodeKind::Group {
            transform: r.read_transform()?,
            clip: match r.read_u8()? {
                0 => None,
                1 => Some(ClipShape::Rect(r.read_rect("clip.rect")?)),
                2 => Some(ClipShape::RoundedRect {
                    rect: r.read_rect("clip.rect")?,
                    corners: decode_corners(r)?,
                }),
                tag => return Err(invalid_tag("ClipShape", tag)),
            },
            opacity: r.read_f32("group.opacity")?,
            tile_cache: match r.read_u8()? {
                0 => TileCacheHint::Auto,
                1 => TileCacheHint::Cache,
                2 => TileCacheHint::Dynamic,
                tag => return Err(invalid_tag("TileCacheHint", tag)),
            },
            children: r.read_bounded_vec("max_nodes", budget.max_nodes, 8, |r| {
                Ok(NodeId(r.read_u64()?))
            })?,
        }),
        1 => Ok(NodeKind::SdfBox {
            bounds: r.read_rect("sdf_box.bounds")?,
            corners: decode_corners(r)?,
            fill: match r.read_u8()? {
                0 => BoxFill::Solid(r.read_color("box_fill.solid")?),
                1 => BoxFill::LinearGradient {
                    start: r.read_f32_array("box_fill.linear.start")?,
                    end: r.read_f32_array("box_fill.linear.end")?,
                    from: r.read_color("box_fill.linear.from")?,
                    to: r.read_color("box_fill.linear.to")?,
                },
                2 => BoxFill::RadialGradient {
                    center: r.read_f32_array("box_fill.radial.center")?,
                    radius: r.read_f32("box_fill.radial.radius")?,
                    from: r.read_color("box_fill.radial.from")?,
                    to: r.read_color("box_fill.radial.to")?,
                },
                tag => return Err(invalid_tag("BoxFill", tag)),
            },
            border_width: r.read_f32("sdf_box.border_width")?,
            border_color: r.read_color("sdf_box.border_color")?,
            shadow: r.read_opt("Option<BoxShadow>", |r| {
                Ok(BoxShadow {
                    offset: r.read_f32_array("box_shadow.offset")?,
                    blur_radius: r.read_f32("box_shadow.blur_radius")?,
                    spread: r.read_f32("box_shadow.spread")?,
                    color: r.read_color("box_shadow.color")?,
                })
            })?,
        }),
        2 => Ok(NodeKind::GlyphRun {
            bounds: r.read_rect("glyph_run.bounds")?,
            origin: r.read_f32_array("glyph_run.origin")?,
            color: r.read_color("glyph_run.color")?,
            font_id: r.read_u32()?,
            font_size_px: r.read_f32("glyph_run.font_size_px")?,
            glyphs: r.read_bounded_vec(
                "max_glyphs_per_run",
                budget.max_glyphs_per_run,
                16,
                |r| {
                    Ok(PositionedGlyph {
                        glyph_id: r.read_u32()?,
                        x: r.read_f32("glyph.x")?,
                        y: r.read_f32("glyph.y")?,
                        advance: r.read_f32("glyph.advance")?,
                    })
                },
            )?,
            shown_line: r.read_opt("Option<ShownLine>", |r| {
                Ok(ShownLine {
                    text: r.read_str()?,
                    baseline: r.read_f32("shown_line.baseline")?,
                    bounds: r.read_rect("shown_line.bounds")?,
                    language: r.read_opt("Option<String>", Reader::read_str)?,
                })
            })?,
        }),
        3 => Ok(NodeKind::VectorPath {
            bounds: r.read_rect("vector_path.bounds")?,
            commands: r.read_bounded_vec(
                "max_vector_commands",
                budget.max_vector_commands,
                1,
                |r| match r.read_u8()? {
                    0 => {
                        let [x, y] = r.read_f32_array("vector_path.command")?;
                        Ok(VectorPathCommand::MoveTo { x, y })
                    }
                    1 => {
                        let [x, y] = r.read_f32_array("vector_path.command")?;
                        Ok(VectorPathCommand::LineTo { x, y })
                    }
                    2 => {
                        let [x1, y1, x, y] = r.read_f32_array("vector_path.command")?;
                        Ok(VectorPathCommand::QuadTo { x1, y1, x, y })
                    }
                    3 => {
                        let [x1, y1, x2, y2, x, y] = r.read_f32_array("vector_path.command")?;
                        Ok(VectorPathCommand::CubicTo {
                            x1,
                            y1,
                            x2,
                            y2,
                            x,
                            y,
                        })
                    }
                    4 => Ok(VectorPathCommand::Close),
                    tag => Err(invalid_tag("VectorPathCommand", tag)),
                },
            )?,
            fill: match r.read_u8()? {
                0 => None,
                1 => Some(VectorFill::Solid(r.read_color("vector_fill.solid")?)),
                2 => Some(VectorFill::LinearGradient {
                    start: r.read_f32_array("vector_fill.linear.start")?,
                    end: r.read_f32_array("vector_fill.linear.end")?,
                    from: r.read_color("vector_fill.linear.from")?,
                    to: r.read_color("vector_fill.linear.to")?,
                }),
                3 => Some(VectorFill::RadialGradient {
                    center: r.read_f32_array("vector_fill.radial.center")?,
                    radius: r.read_f32("vector_fill.radial.radius")?,
                    from: r.read_color("vector_fill.radial.from")?,
                    to: r.read_color("vector_fill.radial.to")?,
                }),
                tag => return Err(invalid_tag("VectorFill", tag)),
            },
            stroke: r.read_opt("Option<VectorStroke>", |r| {
                Ok(VectorStroke {
                    color: r.read_color("vector_stroke.color")?,
                    width: r.read_f32("vector_stroke.width")?,
                    cap: match r.read_u8()? {
                        0 => StrokeCap::Butt,
                        1 => StrokeCap::Round,
                        2 => StrokeCap::Square,
                        tag => return Err(invalid_tag("StrokeCap", tag)),
                    },
                    join: match r.read_u8()? {
                        0 => StrokeJoin::Miter,
                        1 => StrokeJoin::Round,
                        2 => StrokeJoin::Bevel,
                        tag => return Err(invalid_tag("StrokeJoin", tag)),
                    },
                    miter_limit: r.read_f32("vector_stroke.miter_limit")?,
                })
            })?,
            fill_rule: match r.read_u8()? {
                0 => FillRule::NonZero,
                1 => FillRule::EvenOdd,
                tag => return Err(invalid_tag("FillRule", tag)),
            },
        }),
        4 => Ok(NodeKind::Image {
            bounds: r.read_rect("image.bounds")?,
            source_rect: r.read_rect("image.source_rect")?,
            resource_id: ResourceId(r.read_u64()?),
            tint: r.read_color("image.tint")?,
            sampling: match r.read_u8()? {
                0 => ImageSampling::ExactBox,
                1 => ImageSampling::Bilinear,
                tag => return Err(invalid_tag("ImageSampling", tag)),
            },
        }),
        5 => Ok(NodeKind::ExternalSurface {
            bounds: r.read_rect("external_surface.bounds")?,
            surface_id: SurfaceId(r.read_u64()?),
            buffer_id: r.read_u64()?,
            source_rect: r.read_rect("external_surface.source_rect")?,
            opacity: r.read_f32("external_surface.opacity")?,
            color_description_id: r.read_opt("Option<u64>", Reader::read_u64)?,
        }),
        6 => {
            Ok(NodeKind::Mesh3D {
                bounds: r.read_rect("mesh3d.bounds")?,
                vertices: r.read_bounded_vec(
                    "max_mesh_vertices",
                    budget.max_mesh_vertices,
                    32,
                    |r| {
                        Ok(Vertex3D {
                            pos: r.read_f32_array("vertex3d.pos")?,
                            normal: r.read_f32_array("vertex3d.normal")?,
                            uv: r.read_f32_array("vertex3d.uv")?,
                        })
                    },
                )?,
                indices: r.read_bounded_vec(
                    "max_mesh_indices",
                    budget.max_mesh_indices,
                    4,
                    Reader::read_u32,
                )?,
                material: MaterialRef {
                    shader_id: r.read_opt("Option<u64>", Reader::read_u64)?.map(ShaderId),
                    base_color: r.read_color("material.base_color")?,
                    roughness: r.read_f32("material.roughness")?,
                    metallic: r.read_f32("material.metallic")?,
                    albedo_texture: r.read_opt("Option<u64>", Reader::read_u64)?.map(ResourceId),
                    normal_texture: r.read_opt("Option<u64>", Reader::read_u64)?.map(ResourceId),
                },
                lights: r.read_bounded_vec("max_delta_bytes", budget.max_delta_bytes, 29, |r| {
                    match r.read_u8()? {
                        0 => Ok(LightSource::Directional {
                            direction: r.read_f32_array("light.directional.direction")?,
                            color: r.read_color("light.directional.color")?,
                            intensity: r.read_f32("light.directional.intensity")?,
                        }),
                        1 => Ok(LightSource::Point {
                            position: r.read_f32_array("light.point.position")?,
                            color: r.read_color("light.point.color")?,
                            intensity: r.read_f32("light.point.intensity")?,
                            radius: r.read_f32("light.point.radius")?,
                        }),
                        2 => Ok(LightSource::PointerBound {
                            z_height: r.read_f32("light.pointer_bound.z_height")?,
                            color: r.read_color("light.pointer_bound.color")?,
                            intensity: r.read_f32("light.pointer_bound.intensity")?,
                            radius: r.read_f32("light.pointer_bound.radius")?,
                        }),
                        tag => Err(invalid_tag("LightSource", tag)),
                    }
                })?,
            })
        }
        7 => {
            Ok(NodeKind::MaterialPass {
                bounds: r.read_rect("material_pass.bounds")?,
                shader_id: ShaderId(r.read_u64()?),
                uniforms: r.read_f32_array("material_pass.uniforms")?,
                inputs: r.read_bounded_vec("max_delta_bytes", budget.max_delta_bytes, 1, |r| {
                    match r.read_u8()? {
                        0 => Ok(MaterialInput::Resource(ResourceId(r.read_u64()?))),
                        1 => Ok(MaterialInput::Surface(SurfaceId(r.read_u64()?))),
                        2 => Ok(MaterialInput::Backdrop),
                        3 => Ok(MaterialInput::PingPong(r.read_u64()?)),
                        tag => Err(invalid_tag("MaterialInput", tag)),
                    }
                })?,
                ping_pong_id: r.read_opt("Option<u64>", Reader::read_u64)?,
                quality_cost: r.read_u16()?,
            })
        }
        8 => Ok(NodeKind::BackdropBlur {
            bounds: r.read_rect("backdrop_blur.bounds")?,
            corners: decode_corners(r)?,
            blur_radius: r.read_f32("backdrop_blur.blur_radius")?,
            tint: r.read_color("backdrop_blur.tint")?,
        }),
        9 => Ok(NodeKind::ControlAnchorNode {
            control_id: r.read_str()?,
            role: r.read_str()?,
            name: r.read_str()?,
            bounds: r.read_rect("control_anchor_node.bounds")?,
            source: r.read_opt("Option<SourceLocation>", |r| {
                Ok(SourceLocation {
                    file: r.read_str()?,
                    line: r.read_u32()?,
                    col: r.read_u32()?,
                })
            })?,
        }),
        10 => Ok(NodeKind::SolidRuns {
            bounds: r.read_rect("solid_runs.bounds")?,
            runs: r.read_bounded_vec(
                "max_solid_runs_per_node",
                crate::nodes::MAX_SOLID_RUNS_PER_NODE,
                20,
                |r| {
                    Ok(crate::nodes::SolidRun {
                        rect: r.read_rect("solid_run.rect")?,
                        rgba: r.read_array::<4>()?,
                    })
                },
            )?,
        }),
        11 => Ok(NodeKind::WaveField {
            bounds: r.read_rect("wave_field.bounds")?,
            base: r.read_color("wave_field.base")?,
            crest: r.read_color("wave_field.crest")?,
            swell: r.read_color("wave_field.swell")?,
            trough: r.read_color("wave_field.trough")?,
            speed: r.read_f32("wave_field.speed")?,
            damping: r.read_f32("wave_field.damping")?,
            displacement: r.read_f32("wave_field.displacement")?,
            walls: r.read_bounded_vec(
                "max_wave_field_walls",
                crate::nodes::MAX_WAVE_FIELD_WALLS,
                16,
                |r| r.read_rect("wave_field.wall"),
            )?,
        }),
        12 => Ok(NodeKind::Optics {
            bounds: r.read_rect("optics.bounds")?,
            centre: [r.read_u16()?, r.read_u16()?],
            height: r.read_u16()?,
            apex: r.read_u8()?,
            rise: r.read_u8()?,
            red_index: r.read_u16()?,
            dispersion: r.read_u16()?,
            bounces: r.read_u8()?,
            warm: r.read_color("optics.warm")?,
            walls: r.read_bounded_vec(
                "max_optics_walls",
                crate::nodes::MAX_OPTICS_WALLS,
                16,
                |r| r.read_rect("optics.wall"),
            )?,
        }),
        13 => Ok(NodeKind::ContourChart {
            bounds: r.read_rect("contour_chart.bounds")?,
            reach: r.read_f32("contour_chart.reach")?,
            roughness: r.read_f32("contour_chart.roughness")?,
            deep: r.read_color("contour_chart.deep")?,
            ink: r.read_color("contour_chart.ink")?,
            coast: r.read_color("contour_chart.coast")?,
            bands: r.read_bounded_vec(
                "max_contour_chart_bands",
                crate::nodes::MAX_CONTOUR_CHART_BANDS,
                20,
                |r| {
                    Ok(ContourBand {
                        level: r.read_f32("contour_band.level")?,
                        fill: r.read_color("contour_band.fill")?,
                    })
                },
            )?,
            walls: r.read_bounded_vec(
                "max_contour_chart_walls",
                crate::nodes::MAX_CONTOUR_CHART_WALLS,
                16,
                |r| r.read_rect("contour_chart.wall"),
            )?,
        }),
        14 => Ok(NodeKind::MagneticField {
            bounds: r.read_rect("magnetic_field.bounds")?,
            pitch: r.read_f32("magnetic_field.pitch")?,
            core: r.read_f32("magnetic_field.core")?,
            strength: r.read_f32("magnetic_field.strength")?,
            step: r.read_f32("magnetic_field.step")?,
            glass: r.read_color("magnetic_field.glass")?,
            iron: r.read_color("magnetic_field.iron")?,
            filament: r.read_color("magnetic_field.filament")?,
            dipoles: r.read_bounded_vec(
                "max_magnetic_dipoles",
                crate::nodes::MAX_MAGNETIC_DIPOLES,
                16,
                |r| {
                    Ok(MagneticDipole {
                        north: r.read_f32_array("magnetic_dipole.north")?,
                        south: r.read_f32_array("magnetic_dipole.south")?,
                    })
                },
            )?,
        }),
        tag => Err(invalid_tag("NodeKind", tag)),
    }
}

fn encode_animation_binding(w: &mut Writer, binding: &AnimationBinding) -> Result<(), SceneError> {
    match binding.property {
        AnimatableProperty::Opacity => w.write_u8(0)?,
        AnimatableProperty::TranslationX => w.write_u8(1)?,
        AnimatableProperty::TranslationY => w.write_u8(2)?,
        AnimatableProperty::TranslationZ => w.write_u8(3)?,
        AnimatableProperty::ScaleX => w.write_u8(4)?,
        AnimatableProperty::ScaleY => w.write_u8(5)?,
        AnimatableProperty::ScaleZ => w.write_u8(6)?,
        AnimatableProperty::RotationX => w.write_u8(7)?,
        AnimatableProperty::RotationY => w.write_u8(8)?,
        AnimatableProperty::RotationZ => w.write_u8(9)?,
        AnimatableProperty::BoundsX => w.write_u8(10)?,
        AnimatableProperty::BoundsY => w.write_u8(11)?,
        AnimatableProperty::BoundsWidth => w.write_u8(12)?,
        AnimatableProperty::BoundsHeight => w.write_u8(13)?,
        AnimatableProperty::FillColor => w.write_u8(14)?,
        AnimatableProperty::BorderColor => w.write_u8(15)?,
        AnimatableProperty::BorderWidth => w.write_u8(16)?,
        AnimatableProperty::BlurRadius => w.write_u8(17)?,
        AnimatableProperty::Uniform(idx) => {
            w.write_u8(18)?;
            w.write_u8(idx)?;
        }
    }
    match &binding.track {
        AnimationTrack::Keyframes {
            start_time_ns,
            duration_ns,
            loop_mode,
            keyframes,
            reduce_motion_snap,
        } => {
            w.write_u8(0)?;
            w.write_u64(*start_time_ns)?;
            w.write_u64(*duration_ns)?;
            match *loop_mode {
                LoopMode::Once => w.write_u8(0)?,
                LoopMode::Repeat { count } => {
                    w.write_u8(1)?;
                    w.write_opt(count, Writer::write_u32)?;
                }
                LoopMode::PingPong { count } => {
                    w.write_u8(2)?;
                    w.write_opt(count, Writer::write_u32)?;
                }
            }
            w.write_bool(*reduce_motion_snap)?;
            w.write_slice(keyframes, |w, kf| {
                w.write_f32(kf.offset, "keyframe.offset")?;
                match kf.value {
                    AnimationValue::Scalar(v) => {
                        w.write_u8(0)?;
                        w.write_f32(v, "animation_value.scalar")?;
                    }
                    AnimationValue::Color(c) => {
                        w.write_u8(1)?;
                        w.write_color(c, "animation_value.color")?;
                    }
                }
                match kf.curve {
                    AnimationCurve::Linear => w.write_u8(0),
                    AnimationCurve::Step => w.write_u8(1),
                    AnimationCurve::EaseIn => w.write_u8(2),
                    AnimationCurve::EaseOut => w.write_u8(3),
                    AnimationCurve::EaseInOut => w.write_u8(4),
                    AnimationCurve::CubicBezier { x1, y1, x2, y2 } => {
                        w.write_u8(5)?;
                        w.write_f32(x1, "animation_curve.x1")?;
                        w.write_f32(y1, "animation_curve.y1")?;
                        w.write_f32(x2, "animation_curve.x2")?;
                        w.write_f32(y2, "animation_curve.y2")
                    }
                }
            })
        }
        AnimationTrack::Spring {
            start_time_ns,
            spec,
            reduce_motion_snap,
        } => {
            w.write_u8(1)?;
            w.write_u64(*start_time_ns)?;
            w.write_f32(spec.from, "spring.from")?;
            w.write_f32(spec.to, "spring.to")?;
            w.write_f32(spec.initial_velocity, "spring.initial_velocity")?;
            w.write_f32(spec.stiffness, "spring.stiffness")?;
            w.write_f32(spec.damping, "spring.damping")?;
            w.write_f32(spec.mass, "spring.mass")?;
            w.write_f32(spec.settle_epsilon, "spring.settle_epsilon")?;
            w.write_bool(*reduce_motion_snap)
        }
        AnimationTrack::Live {
            source,
            scale,
            bias,
            min,
            max,
        } => {
            w.write_u8(2)?;
            match *source {
                LiveSource::TimeSeconds => w.write_u8(0)?,
                LiveSource::PointerX => w.write_u8(1)?,
                LiveSource::PointerY => w.write_u8(2)?,
                LiveSource::PointerVelocityX => w.write_u8(3)?,
                LiveSource::PointerVelocityY => w.write_u8(4)?,
                LiveSource::PointerDistanceToNodeCenter => w.write_u8(5)?,
                LiveSource::WindowX(id) => {
                    w.write_u8(6)?;
                    w.write_u64(id)?;
                }
                LiveSource::WindowY(id) => {
                    w.write_u8(7)?;
                    w.write_u64(id)?;
                }
                LiveSource::WindowWidth(id) => {
                    w.write_u8(8)?;
                    w.write_u64(id)?;
                }
                LiveSource::WindowHeight(id) => {
                    w.write_u8(9)?;
                    w.write_u64(id)?;
                }
                LiveSource::TransitionProgress(id) => {
                    w.write_u8(10)?;
                    w.write_u64(id)?;
                }
            }
            w.write_f32(*scale, "live.scale")?;
            w.write_f32(*bias, "live.bias")?;
            w.write_opt(*min, |w, v| w.write_f32(v, "live.min"))?;
            w.write_opt(*max, |w, v| w.write_f32(v, "live.max"))
        }
    }
}

fn decode_animation_binding(r: &mut Reader<'_>) -> Result<AnimationBinding, SceneError> {
    let property = match r.read_u8()? {
        0 => AnimatableProperty::Opacity,
        1 => AnimatableProperty::TranslationX,
        2 => AnimatableProperty::TranslationY,
        3 => AnimatableProperty::TranslationZ,
        4 => AnimatableProperty::ScaleX,
        5 => AnimatableProperty::ScaleY,
        6 => AnimatableProperty::ScaleZ,
        7 => AnimatableProperty::RotationX,
        8 => AnimatableProperty::RotationY,
        9 => AnimatableProperty::RotationZ,
        10 => AnimatableProperty::BoundsX,
        11 => AnimatableProperty::BoundsY,
        12 => AnimatableProperty::BoundsWidth,
        13 => AnimatableProperty::BoundsHeight,
        14 => AnimatableProperty::FillColor,
        15 => AnimatableProperty::BorderColor,
        16 => AnimatableProperty::BorderWidth,
        17 => AnimatableProperty::BlurRadius,
        18 => AnimatableProperty::Uniform(r.read_u8()?),
        tag => return Err(invalid_tag("AnimatableProperty", tag)),
    };
    let track = match r.read_u8()? {
        0 => AnimationTrack::Keyframes {
            start_time_ns: r.read_u64()?,
            duration_ns: r.read_u64()?,
            loop_mode: match r.read_u8()? {
                0 => LoopMode::Once,
                1 => LoopMode::Repeat {
                    count: r.read_opt("Option<u32>", Reader::read_u32)?,
                },
                2 => LoopMode::PingPong {
                    count: r.read_opt("Option<u32>", Reader::read_u32)?,
                },
                tag => return Err(invalid_tag("LoopMode", tag)),
            },
            reduce_motion_snap: r.read_bool()?,
            // Minimum encoded size of a keyframe is 4 + 1 + 4 + 1 = 10 bytes.
            keyframes: r.read_vec_checked(10, usize::MAX, |r| {
                Ok(Keyframe {
                    offset: r.read_f32("keyframe.offset")?,
                    value: match r.read_u8()? {
                        0 => AnimationValue::Scalar(r.read_f32("animation_value.scalar")?),
                        1 => AnimationValue::Color(r.read_color("animation_value.color")?),
                        tag => return Err(invalid_tag("AnimationValue", tag)),
                    },
                    curve: match r.read_u8()? {
                        0 => AnimationCurve::Linear,
                        1 => AnimationCurve::Step,
                        2 => AnimationCurve::EaseIn,
                        3 => AnimationCurve::EaseOut,
                        4 => AnimationCurve::EaseInOut,
                        5 => AnimationCurve::CubicBezier {
                            x1: r.read_f32("animation_curve.x1")?,
                            y1: r.read_f32("animation_curve.y1")?,
                            x2: r.read_f32("animation_curve.x2")?,
                            y2: r.read_f32("animation_curve.y2")?,
                        },
                        tag => return Err(invalid_tag("AnimationCurve", tag)),
                    },
                })
            })?,
        },
        1 => AnimationTrack::Spring {
            start_time_ns: r.read_u64()?,
            spec: SpringSpec {
                from: r.read_f32("spring.from")?,
                to: r.read_f32("spring.to")?,
                initial_velocity: r.read_f32("spring.initial_velocity")?,
                stiffness: r.read_f32("spring.stiffness")?,
                damping: r.read_f32("spring.damping")?,
                mass: r.read_f32("spring.mass")?,
                settle_epsilon: r.read_f32("spring.settle_epsilon")?,
            },
            reduce_motion_snap: r.read_bool()?,
        },
        2 => AnimationTrack::Live {
            source: match r.read_u8()? {
                0 => LiveSource::TimeSeconds,
                1 => LiveSource::PointerX,
                2 => LiveSource::PointerY,
                3 => LiveSource::PointerVelocityX,
                4 => LiveSource::PointerVelocityY,
                5 => LiveSource::PointerDistanceToNodeCenter,
                6 => LiveSource::WindowX(r.read_u64()?),
                7 => LiveSource::WindowY(r.read_u64()?),
                8 => LiveSource::WindowWidth(r.read_u64()?),
                9 => LiveSource::WindowHeight(r.read_u64()?),
                10 => LiveSource::TransitionProgress(r.read_u64()?),
                tag => return Err(invalid_tag("LiveSource", tag)),
            },
            scale: r.read_f32("live.scale")?,
            bias: r.read_f32("live.bias")?,
            min: r.read_opt("Option<f32>", |r| r.read_f32("live.min"))?,
            max: r.read_opt("Option<f32>", |r| r.read_f32("live.max"))?,
        },
        tag => return Err(invalid_tag("AnimationTrack", tag)),
    };
    Ok(AnimationBinding { property, track })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_svg_path;

    fn full_sample_batch() -> SceneDeltaBatch {
        let mut group_node = SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::translation(12.0, 24.0, 3.0)
                    .then(Transform3D::rotation_y(0.25)),
                clip: Some(ClipShape::RoundedRect {
                    rect: RectF {
                        x: 0.0,
                        y: 0.0,
                        width: 400.0,
                        height: 300.0,
                    },
                    corners: [
                        CornerSpec::Radius(8.0),
                        CornerSpec::Cut(4.0),
                        CornerSpec::Square,
                        CornerSpec::Scoop(12.0),
                    ],
                }),
                opacity: 0.9,
                tile_cache: TileCacheHint::Cache,
                children: vec![
                    NodeId(2),
                    NodeId(3),
                    NodeId(4),
                    NodeId(5),
                    NodeId(6),
                    NodeId(7),
                    NodeId(8),
                    NodeId(9),
                    NodeId(10),
                ],
            },
        );
        group_node.animations.push(AnimationBinding {
            property: AnimatableProperty::Opacity,
            track: AnimationTrack::Keyframes {
                start_time_ns: 100,
                duration_ns: 500,
                loop_mode: LoopMode::PingPong { count: Some(3) },
                keyframes: vec![
                    Keyframe {
                        offset: 0.0,
                        value: AnimationValue::Scalar(0.2),
                        curve: AnimationCurve::EaseInOut,
                    },
                    Keyframe {
                        offset: 1.0,
                        value: AnimationValue::Scalar(1.0),
                        curve: AnimationCurve::Step,
                    },
                ],
                reduce_motion_snap: true,
            },
        });

        let sdf_node = SceneNode {
            id: NodeId(2),
            visible: true,
            kind: NodeKind::SdfBox {
                bounds: RectF {
                    x: 10.0,
                    y: 20.0,
                    width: 120.0,
                    height: 60.0,
                },
                corners: [CornerSpec::Radius(6.0); 4],
                fill: BoxFill::LinearGradient {
                    start: [0.0, 0.0],
                    end: [1.0, 1.0],
                    from: ColorRgba([0.1, 0.2, 0.3, 1.0]),
                    to: ColorRgba([0.4, 0.5, 0.6, 1.0]),
                },
                border_width: 2.0,
                border_color: ColorRgba::WHITE,
                shadow: Some(BoxShadow {
                    offset: [0.0, 4.0],
                    blur_radius: 12.0,
                    spread: 1.0,
                    color: ColorRgba([0.0, 0.0, 0.0, 0.5]),
                }),
            },
            animations: vec![AnimationBinding {
                property: AnimatableProperty::TranslationX,
                track: AnimationTrack::Spring {
                    start_time_ns: 0,
                    spec: SpringSpec {
                        from: 0.0,
                        to: 50.0,
                        initial_velocity: 10.0,
                        stiffness: 200.0,
                        damping: 20.0,
                        mass: 1.0,
                        settle_epsilon: 0.005,
                    },
                    reduce_motion_snap: true,
                },
            }],
            shown_text: Some(ShownTextMeta {
                node: NodeId(2),
                text: "Card".to_owned(),
                language: Some("en".to_owned()),
            }),
            control_anchor: Some(ControlAnchor {
                node: NodeId(2),
                role: "panel".to_owned(),
                name: "Summary card".to_owned(),
                bounds: RectF {
                    x: 10.0,
                    y: 20.0,
                    width: 120.0,
                    height: 60.0,
                },
            }),
            generation: 4,
        };

        let glyph_node = SceneNode::new(
            NodeId(3),
            NodeKind::GlyphRun {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 80.0,
                    height: 18.0,
                },
                origin: [2.0, 14.0],
                color: ColorRgba::WHITE,
                font_id: 7,
                font_size_px: 15.0,
                glyphs: vec![PositionedGlyph {
                    glyph_id: 42,
                    x: 2.0,
                    y: 14.0,
                    advance: 9.5,
                }],
                shown_line: Some(ShownLine {
                    text: "Line".to_owned(),
                    baseline: 14.0,
                    bounds: RectF {
                        x: 0.0,
                        y: 0.0,
                        width: 80.0,
                        height: 18.0,
                    },
                    language: None,
                }),
            },
        );

        let vector_node = SceneNode::new(
            NodeId(4),
            NodeKind::VectorPath {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 32.0,
                    height: 32.0,
                },
                commands: parse_svg_path("M 0 0 L 16 0 Q 24 8 16 16 C 12 20 4 20 0 16 Z").unwrap(),
                fill: Some(VectorFill::RadialGradient {
                    center: [0.5, 0.5],
                    radius: 0.5,
                    from: ColorRgba::WHITE,
                    to: ColorRgba::BLACK,
                }),
                stroke: Some(VectorStroke {
                    color: ColorRgba::BLACK,
                    width: 1.5,
                    cap: StrokeCap::Round,
                    join: StrokeJoin::Bevel,
                    miter_limit: 4.0,
                }),
                fill_rule: FillRule::EvenOdd,
            },
        );

        let image_node = SceneNode::new(
            NodeId(5),
            NodeKind::Image {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 64.0,
                    height: 64.0,
                },
                source_rect: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 64.0,
                    height: 64.0,
                },
                resource_id: ResourceId(99),
                tint: ColorRgba::WHITE,
                sampling: ImageSampling::Bilinear,
            },
        );

        let ext_node = SceneNode::new(
            NodeId(6),
            NodeKind::ExternalSurface {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 300.0,
                    height: 200.0,
                },
                surface_id: SurfaceId(55),
                buffer_id: 777,
                source_rect: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 300.0,
                    height: 200.0,
                },
                opacity: 1.0,
                color_description_id: Some(12),
            },
        );

        let mesh_node = SceneNode::new(
            NodeId(7),
            NodeKind::Mesh3D {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0,
                },
                vertices: vec![
                    Vertex3D {
                        pos: [0.0, 0.0, 0.0],
                        normal: [0.0, 0.0, 1.0],
                        uv: [0.0, 0.0],
                    },
                    Vertex3D {
                        pos: [1.0, 0.0, 0.0],
                        normal: [0.0, 0.0, 1.0],
                        uv: [1.0, 0.0],
                    },
                    Vertex3D {
                        pos: [0.0, 1.0, 0.0],
                        normal: [0.0, 0.0, 1.0],
                        uv: [0.0, 1.0],
                    },
                ],
                indices: vec![0, 1, 2],
                material: MaterialRef {
                    shader_id: Some(ShaderId(3)),
                    base_color: ColorRgba([0.8, 0.7, 0.6, 1.0]),
                    roughness: 0.3,
                    metallic: 0.8,
                    albedo_texture: Some(ResourceId(1)),
                    normal_texture: Some(ResourceId(2)),
                },
                lights: vec![
                    LightSource::Directional {
                        direction: [0.0, -1.0, -1.0],
                        color: ColorRgba::WHITE,
                        intensity: 1.2,
                    },
                    LightSource::Point {
                        position: [10.0, 20.0, 30.0],
                        color: ColorRgba::WHITE,
                        intensity: 2.0,
                        radius: 150.0,
                    },
                    LightSource::PointerBound {
                        z_height: 40.0,
                        color: ColorRgba([0.9, 0.9, 1.0, 1.0]),
                        intensity: 0.8,
                        radius: 120.0,
                    },
                ],
            },
        );

        let mut pass_node = SceneNode::new(
            NodeId(8),
            NodeKind::MaterialPass {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 200.0,
                    height: 200.0,
                },
                shader_id: ShaderId(88),
                uniforms: [1.0; 16],
                inputs: vec![
                    MaterialInput::Resource(ResourceId(1)),
                    MaterialInput::Surface(SurfaceId(2)),
                    MaterialInput::Backdrop,
                    MaterialInput::PingPong(5),
                ],
                ping_pong_id: Some(5),
                quality_cost: 42,
            },
        );
        pass_node.animations.push(AnimationBinding {
            property: AnimatableProperty::Uniform(3),
            track: AnimationTrack::Live {
                source: LiveSource::WindowWidth(11),
                scale: 0.5,
                bias: 1.0,
                min: Some(0.0),
                max: Some(1000.0),
            },
        });

        let blur_node = SceneNode::new(
            NodeId(9),
            NodeKind::BackdropBlur {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 80.0,
                },
                corners: [CornerSpec::Cut(5.0); 4],
                blur_radius: 16.0,
                tint: ColorRgba([0.1, 0.1, 0.1, 0.4]),
            },
        );

        let anchor_node = SceneNode::new(
            NodeId(10),
            NodeKind::ControlAnchorNode {
                control_id: "menu.close".to_owned(),
                role: "push button".to_owned(),
                name: "Close".to_owned(),
                bounds: RectF {
                    x: 1.0,
                    y: 2.0,
                    width: 24.0,
                    height: 24.0,
                },
                source: Some(SourceLocation {
                    file: "ui/titlebar.rs".to_owned(),
                    line: 108,
                    col: 15,
                }),
            },
        );

        SceneDeltaBatch {
            scene_id: SceneId(42),
            sequence: 9,
            deltas: vec![
                SceneDelta::Reset {
                    scene_id: SceneId(42),
                },
                SceneDelta::UpsertNode(sdf_node),
                SceneDelta::UpsertNode(glyph_node),
                SceneDelta::UpsertNode(vector_node),
                SceneDelta::UpsertNode(image_node),
                SceneDelta::UpsertNode(ext_node),
                SceneDelta::UpsertNode(mesh_node),
                SceneDelta::UpsertNode(pass_node),
                SceneDelta::UpsertNode(blur_node),
                SceneDelta::UpsertNode(anchor_node),
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(11),
                    NodeKind::SolidRuns {
                        bounds: RectF {
                            x: 4.0,
                            y: 6.0,
                            width: 3.5,
                            height: 1.5,
                        },
                        runs: vec![
                            crate::nodes::SolidRun {
                                rect: RectF {
                                    x: 4.0,
                                    y: 6.0,
                                    width: 0.5,
                                    height: 0.5,
                                },
                                rgba: [12, 34, 56, 78],
                            },
                            crate::nodes::SolidRun {
                                rect: RectF {
                                    x: 5.0,
                                    y: 7.0,
                                    width: 2.5,
                                    height: 0.5,
                                },
                                rgba: [255, 255, 255, 255],
                            },
                        ],
                    },
                )),
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(12),
                    NodeKind::WaveField {
                        bounds: RectF {
                            x: 0.0,
                            y: 0.0,
                            width: 1920.0,
                            height: 1080.0,
                        },
                        base: ColorRgba([0.03, 0.1, 0.2, 1.0]),
                        crest: ColorRgba([0.58, 0.8, 0.82, 1.0]),
                        swell: ColorRgba([0.15, 0.4, 0.5, 1.0]),
                        trough: ColorRgba([0.0, 0.05, 0.14, 1.0]),
                        speed: 47.0,
                        damping: 1.35,
                        displacement: 0.23,
                        walls: vec![RectF {
                            x: 120.0,
                            y: 80.0,
                            width: 640.0,
                            height: 480.0,
                        }],
                    },
                )),
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(13),
                    NodeKind::Optics {
                        bounds: RectF {
                            x: 0.0,
                            y: 0.0,
                            width: 1920.0,
                            height: 1080.0,
                        },
                        centre: [340, 490],
                        height: 250,
                        apex: 60,
                        rise: 25,
                        red_index: 1470,
                        dispersion: 105,
                        bounces: 3,
                        warm: ColorRgba([1.0, 0.96, 0.9, 1.0]),
                        walls: vec![RectF {
                            x: 1450.0,
                            y: 100.0,
                            width: 300.0,
                            height: 490.0,
                        }],
                    },
                )),
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(14),
                    NodeKind::ContourChart {
                        bounds: RectF {
                            x: 0.0,
                            y: 0.0,
                            width: 1920.0,
                            height: 1080.0,
                        },
                        reach: 30.0,
                        roughness: 84.0,
                        deep: ColorRgba([0.02, 0.14, 0.24, 1.0]),
                        ink: ColorRgba([0.62, 0.85, 0.85, 1.0]),
                        coast: ColorRgba([0.09, 0.18, 0.21, 1.0]),
                        bands: vec![
                            ContourBand {
                                level: -38.0,
                                fill: ColorRgba([0.07, 0.31, 0.44, 1.0]),
                            },
                            ContourBand {
                                level: -12.0,
                                fill: ColorRgba([0.34, 0.66, 0.65, 1.0]),
                            },
                            ContourBand {
                                level: 0.0,
                                fill: ColorRgba([1.0, 0.87, 0.6, 1.0]),
                            },
                            ContourBand {
                                level: 10.0,
                                fill: ColorRgba([0.85, 0.72, 0.48, 1.0]),
                            },
                            ContourBand {
                                level: 47.0,
                                fill: ColorRgba([0.43, 0.6, 0.47, 1.0]),
                            },
                        ],
                        walls: vec![RectF {
                            x: 240.0,
                            y: 340.0,
                            width: 360.0,
                            height: 242.0,
                        }],
                    },
                )),
                SceneDelta::UpsertNode(SceneNode::new(
                    NodeId(15),
                    NodeKind::MagneticField {
                        bounds: RectF {
                            x: 0.0,
                            y: 0.0,
                            width: 1920.0,
                            height: 1080.0,
                        },
                        pitch: 14.0,
                        core: 22.0,
                        strength: 117.0,
                        step: 18.0,
                        glass: ColorRgba([0.04, 0.1, 0.13, 1.0]),
                        iron: ColorRgba([0.48, 0.82, 0.86, 1.0]),
                        filament: ColorRgba([1.0, 0.95, 0.75, 1.0]),
                        dipoles: vec![MagneticDipole {
                            north: [456.0, 418.0],
                            south: [64.0, 418.0],
                        }],
                    },
                )),
                SceneDelta::UpsertNode(group_node),
                SceneDelta::SetRoot(Some(NodeId(1))),
                SceneDelta::SetChildren {
                    parent: NodeId(1),
                    children: vec![NodeId(2), NodeId(3)],
                },
                SceneDelta::SetTransform {
                    node: NodeId(1),
                    transform: Transform3D::scale(1.5, 1.5, 1.0),
                },
                SceneDelta::SetOpacity {
                    node: NodeId(1),
                    opacity: 0.75,
                },
                SceneDelta::SetVisible {
                    node: NodeId(2),
                    visible: false,
                },
                SceneDelta::SetAnimations {
                    node: NodeId(2),
                    animations: vec![],
                },
                SceneDelta::RemoveNode(NodeId(10)),
                SceneDelta::Commit { sequence: 9 },
            ],
        }
    }

    #[test]
    fn binary_codec_round_trips_every_node_kind_and_delta_variant() {
        let budget = SceneBudget::default();
        let batch = full_sample_batch();
        let bytes = batch.encode_batch(&budget).unwrap();
        let decoded = SceneDeltaBatch::decode_batch(&bytes, &budget).unwrap();
        assert_eq!(decoded, batch);
    }

    /// A run is a premultiplied colour: one with a channel above its alpha is
    /// refused, and one at its alpha is taken.
    #[test]
    fn a_solid_run_brighter_than_its_alpha_is_refused() {
        let rect = RectF {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let node = |rgba| {
            SceneNode::new(
                NodeId(2),
                NodeKind::SolidRuns {
                    bounds: rect,
                    runs: vec![crate::nodes::SolidRun { rect, rgba }],
                },
            )
        };
        let budget = SceneBudget::default();
        node([7; 4]).validate(&budget).unwrap();
        for over in [[8, 0, 0, 7], [0, 8, 0, 7], [0, 0, 255, 7]] {
            assert_eq!(
                node(over).validate(&budget),
                Err(crate::SceneError::NotPremultiplied {
                    field: "solid_run.rgba"
                })
            );
        }
    }

    /// A node of coverage runs holds a bounded number of them: the most
    /// round-trips, and one more is refused before anything is written.
    #[test]
    fn solid_runs_are_bounded_per_node_on_encode_and_decode() {
        let budget = SceneBudget::default();
        let run = crate::nodes::SolidRun {
            rect: RectF {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            rgba: [1, 2, 3, 4],
        };
        let batch = |count: usize| SceneDeltaBatch {
            scene_id: SceneId(1),
            sequence: 1,
            deltas: vec![SceneDelta::UpsertNode(SceneNode::new(
                NodeId(2),
                NodeKind::SolidRuns {
                    bounds: run.rect,
                    runs: vec![run; count],
                },
            ))],
        };
        let most = batch(crate::nodes::MAX_SOLID_RUNS_PER_NODE);
        let bytes = most.encode_batch(&budget).unwrap();
        assert_eq!(
            SceneDeltaBatch::decode_batch(&bytes, &budget).unwrap(),
            most
        );
        assert!(matches!(
            batch(crate::nodes::MAX_SOLID_RUNS_PER_NODE + 1).encode_batch(&budget),
            Err(SceneError::BudgetExceeded {
                resource: "max_solid_runs_per_node",
                ..
            })
        ));
    }

    #[test]
    fn wave_field_walls_and_parameters_are_validated_and_client_refused() {
        let budget = SceneBudget::default();
        let rect = RectF {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        };
        let wall = RectF {
            x: 100.0,
            y: 100.0,
            width: 400.0,
            height: 300.0,
        };
        let make = |walls: Vec<RectF>, speed: f32| SceneDeltaBatch {
            scene_id: SceneId(1),
            sequence: 1,
            deltas: vec![SceneDelta::UpsertNode(SceneNode::new(
                NodeId(2),
                NodeKind::WaveField {
                    bounds: rect,
                    base: ColorRgba([0.03, 0.1, 0.2, 1.0]),
                    crest: ColorRgba([0.58, 0.8, 0.82, 1.0]),
                    swell: ColorRgba([0.15, 0.4, 0.5, 1.0]),
                    trough: ColorRgba([0.0, 0.05, 0.14, 1.0]),
                    speed,
                    damping: 1.35,
                    displacement: 0.23,
                    walls,
                },
            ))],
        };
        let valid = make(vec![wall; crate::nodes::MAX_WAVE_FIELD_WALLS], 47.0);
        let bytes = valid.encode_batch(&budget).unwrap();
        assert_eq!(
            SceneDeltaBatch::decode_batch(&bytes, &budget).unwrap(),
            valid
        );
        assert!(matches!(
            make(vec![wall; crate::nodes::MAX_WAVE_FIELD_WALLS + 1], 47.0).encode_batch(&budget),
            Err(SceneError::BudgetExceeded {
                resource: "max_wave_field_walls",
                ..
            })
        ));
        assert!(matches!(
            make(vec![], 120.0).deltas[0],
            SceneDelta::UpsertNode(ref node) if matches!(
                node.validate(&budget),
                Err(SceneError::InvalidGeometry { field: "wave_field.speed" })
            )
        ));
    }

    #[test]
    fn optics_walls_and_parameters_are_validated_and_round_trip() {
        let budget = SceneBudget::default();
        let rect = RectF {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        };
        let wall = RectF {
            x: 1450.0,
            y: 100.0,
            width: 300.0,
            height: 490.0,
        };
        let make = |walls: Vec<RectF>, apex: u8| SceneDeltaBatch {
            scene_id: SceneId(1),
            sequence: 1,
            deltas: vec![SceneDelta::UpsertNode(SceneNode::new(
                NodeId(2),
                NodeKind::Optics {
                    bounds: rect,
                    centre: [340, 490],
                    height: 250,
                    apex,
                    rise: 25,
                    red_index: 1470,
                    dispersion: 105,
                    bounces: 3,
                    warm: ColorRgba([1.0, 0.96, 0.9, 1.0]),
                    walls,
                },
            ))],
        };
        let valid = make(vec![wall; crate::nodes::MAX_OPTICS_WALLS], 60);
        let bytes = valid.encode_batch(&budget).unwrap();
        assert_eq!(
            SceneDeltaBatch::decode_batch(&bytes, &budget).unwrap(),
            valid
        );
        assert!(matches!(
            make(vec![wall; crate::nodes::MAX_OPTICS_WALLS + 1], 60).encode_batch(&budget),
            Err(SceneError::BudgetExceeded {
                resource: "max_optics_walls",
                ..
            })
        ));
        assert!(matches!(
            make(vec![], 12).deltas[0],
            SceneDelta::UpsertNode(ref node) if matches!(
                node.validate(&budget),
                Err(SceneError::InvalidGeometry { field: "optics.apex" })
            )
        ));
    }

    #[test]
    fn contour_chart_and_magnetic_field_enforce_bounds_and_budgets() {
        let budget = SceneBudget::default();
        let rect = RectF {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        };
        let wall = RectF {
            x: 100.0,
            y: 100.0,
            width: 400.0,
            height: 300.0,
        };
        let bands = [-38.0, -12.0, 0.0, 10.0, 47.0]
            .into_iter()
            .map(|level| ContourBand {
                level,
                fill: ColorRgba([0.3, 0.5, 0.6, 1.0]),
            })
            .collect::<Vec<_>>();
        let make_chart = |walls: Vec<RectF>, bands: Vec<ContourBand>, reach: f32| SceneDeltaBatch {
            scene_id: SceneId(1),
            sequence: 1,
            deltas: vec![SceneDelta::UpsertNode(SceneNode::new(
                NodeId(2),
                NodeKind::ContourChart {
                    bounds: rect,
                    reach,
                    roughness: 84.0,
                    deep: ColorRgba([0.02, 0.14, 0.24, 1.0]),
                    ink: ColorRgba([0.62, 0.85, 0.85, 1.0]),
                    coast: ColorRgba([0.09, 0.18, 0.21, 1.0]),
                    bands,
                    walls,
                },
            ))],
        };
        let valid_chart = make_chart(
            vec![wall; crate::nodes::MAX_CONTOUR_CHART_WALLS],
            bands.clone(),
            30.0,
        );
        let bytes = valid_chart.encode_batch(&budget).unwrap();
        assert_eq!(
            SceneDeltaBatch::decode_batch(&bytes, &budget).unwrap(),
            valid_chart
        );
        assert!(matches!(
            make_chart(
                vec![wall; crate::nodes::MAX_CONTOUR_CHART_WALLS + 1],
                bands.clone(),
                30.0,
            )
            .encode_batch(&budget),
            Err(SceneError::BudgetExceeded {
                resource: "max_contour_chart_walls",
                ..
            })
        ));
        assert!(matches!(
            make_chart(vec![], bands[..4].to_vec(), 30.0).deltas[0],
            SceneDelta::UpsertNode(ref node) if matches!(
                node.validate(&budget),
                Err(SceneError::InvalidGeometry { field: "contour_chart.bands" })
            )
        ));
        assert!(matches!(
            make_chart(vec![], bands, 80.0).deltas[0],
            SceneDelta::UpsertNode(ref node) if matches!(
                node.validate(&budget),
                Err(SceneError::InvalidGeometry { field: "contour_chart.reach" })
            )
        ));

        let dipole = MagneticDipole {
            north: [400.0, 300.0],
            south: [100.0, 300.0],
        };
        let make_field = |dipoles: Vec<MagneticDipole>, pitch: f32| SceneDeltaBatch {
            scene_id: SceneId(1),
            sequence: 1,
            deltas: vec![SceneDelta::UpsertNode(SceneNode::new(
                NodeId(3),
                NodeKind::MagneticField {
                    bounds: rect,
                    pitch,
                    core: 22.0,
                    strength: 117.0,
                    step: 18.0,
                    glass: ColorRgba([0.04, 0.1, 0.13, 1.0]),
                    iron: ColorRgba([0.48, 0.82, 0.86, 1.0]),
                    filament: ColorRgba([1.0, 0.95, 0.75, 1.0]),
                    dipoles,
                },
            ))],
        };
        let valid_field = make_field(vec![dipole; crate::nodes::MAX_MAGNETIC_DIPOLES], 14.0);
        let bytes = valid_field.encode_batch(&budget).unwrap();
        assert_eq!(
            SceneDeltaBatch::decode_batch(&bytes, &budget).unwrap(),
            valid_field
        );
        assert!(matches!(
            make_field(vec![dipole; crate::nodes::MAX_MAGNETIC_DIPOLES + 1], 14.0)
                .encode_batch(&budget),
            Err(SceneError::BudgetExceeded {
                resource: "max_magnetic_dipoles",
                ..
            })
        ));
        assert!(matches!(
            make_field(vec![], 4.0).deltas[0],
            SceneDelta::UpsertNode(ref node) if matches!(
                node.validate(&budget),
                Err(SceneError::InvalidGeometry { field: "magnetic_field.pitch" })
            )
        ));
    }

    #[test]
    fn binary_codec_rejects_truncation_unknown_tags_nan_and_budget_overflow() {
        let budget = SceneBudget::default();
        let batch = full_sample_batch();
        let bytes = batch.encode_batch(&budget).unwrap();

        for cut in 0..bytes.len() {
            assert!(
                SceneDeltaBatch::decode_batch(&bytes[..cut], &budget).is_err(),
                "prefix of length {cut} should fail"
            );
        }

        let mut extra = bytes.clone();
        extra.push(0);
        assert_eq!(
            SceneDeltaBatch::decode_batch(&extra, &budget),
            Err(SceneError::CodecInvalidHeader)
        );

        let mut bad_tag = Vec::new();
        bad_tag.extend_from_slice(&BATCH_MAGIC);
        bad_tag.extend_from_slice(&BATCH_VERSION.to_le_bytes());
        bad_tag.extend_from_slice(&1u64.to_le_bytes());
        bad_tag.extend_from_slice(&1u64.to_le_bytes());
        bad_tag.extend_from_slice(&1u32.to_le_bytes());
        bad_tag.push(250);
        assert_eq!(
            SceneDeltaBatch::decode_batch(&bad_tag, &budget),
            Err(SceneError::CodecInvalidTag {
                kind: "SceneDelta",
                tag: 250,
            })
        );

        let mut nan_opacity = Vec::new();
        nan_opacity.extend_from_slice(&BATCH_MAGIC);
        nan_opacity.extend_from_slice(&BATCH_VERSION.to_le_bytes());
        nan_opacity.extend_from_slice(&1u64.to_le_bytes());
        nan_opacity.extend_from_slice(&1u64.to_le_bytes());
        nan_opacity.extend_from_slice(&1u32.to_le_bytes());
        nan_opacity.push(6); // SetOpacity
        nan_opacity.extend_from_slice(&1u64.to_le_bytes());
        nan_opacity.extend_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(
            SceneDeltaBatch::decode_batch(&nan_opacity, &budget),
            Err(SceneError::NonFiniteValue {
                field: "set_opacity.opacity",
            })
        );

        let tiny = SceneBudget {
            max_delta_bytes: 32,
            ..SceneBudget::default()
        };
        assert!(matches!(
            batch.encode_batch(&tiny),
            Err(SceneError::BudgetExceeded {
                resource: "max_delta_bytes",
                ..
            })
        ));
        assert!(matches!(
            SceneDeltaBatch::decode_batch(&bytes, &tiny),
            Err(SceneError::BudgetExceeded {
                resource: "max_delta_bytes",
                ..
            })
        ));
    }
}
