//! Mesh3D vertex packing: pos=(bent_xy, shade), normal.xy=unbent_xy, albedo_texture=SurfaceId.

use anyhow::ensure;
use seeddesk_appearance::appearance::window_deform::Lattice;
use seeddesk_scene::{
    ColorRgba, MaterialRef, NodeKind, RectF, ResourceId, ShaderId, SurfaceEffectPass, SurfaceId,
    Vertex3D,
};

use super::{BuiltinEffect, WINDOW_MARGIN_MAX};

/// The longest side of one cell of a bent window's mesh, in logical pixels.
pub const BEND_CELL: f32 = 12.0;

pub const BEND_MOST_CELLS: u32 = 64;

/// Maximum logical-pixel reach any displaced lattice vertex may extend past the
/// edges of its unbent window frame.
pub const MAX_DEFORM_EXTENT: f32 = 8192.0;

pub(super) const WGSL: &str = r#"
struct DeformIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
}

struct DeformOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) shade: f32,
}

@vertex
fn vs_deform(input: DeformIn) -> DeformOut {
    let ndc_x = input.pos.x / max(fx.target_size.x, 1.0) * 2.0 - 1.0;
    let y_norm = input.pos.y / max(fx.target_size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, fx.target_size.z > 0.5);
    return DeformOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0), input.uv, input.pos.z);
}

@fragment
fn fs_deform(input: DeformOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if clipped(p) {
        discard;
    }
    let at = clamp(input.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    var c = bilinear(at * fx.source.xy, true);
    let s = clamp(input.shade, -1.0, 1.0);
    if s != 0.0 {
        c = vec4<f32>(mix(c.rgb, vec3<f32>(select(0.0, c.a, s < 0.0)), abs(s)), c.a);
    }
    return written_premul(c * clamp(fx.clock.z, 0.0, 1.0));
}
"#;

/// The cell of a lattice side of `points` points a position `at` along it
/// falls in, and how far across that cell it stands.
fn cell(at: f64, points: usize) -> (isize, f64) {
    let last = points.saturating_sub(2) as f64;
    let index = at.floor().clamp(0.0, last);
    (index as isize, (at - index).clamp(0.0, 1.0))
}

fn catmull_rom([p0, p1, p2, p3]: [f64; 4], t: f64) -> f64 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * (2.0 * p1
        + (p2 - p0) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t3)
}

/// Control-point deformation grid sampled over a reference rectangle.
#[derive(Clone, Copy, Debug)]
pub struct ControlLattice<'a> {
    pub columns: usize,
    pub rows: usize,
    /// Catmull-Rom interpolation when `true`, piecewise-linear when `false`.
    pub smooth: bool,
    /// Logical-pixel displacement `[dx, dy]` per control point, row-major (`columns * rows`).
    pub offsets: &'a [[f32; 2]],
    /// Optional per-control-point shade in `-1.0..=1.0`, empty or `columns * rows`.
    pub shade: &'a [f32],
}

/// Evaluates `control` at unbent logical `point` relative to `frame`, returning
/// `(offset, shade)` where `shade` ranges from `-1.0` (white) to `1.0` (black).
/// Points outside `frame` clamp to the nearest edge control point.
pub fn displacement_control(
    control: ControlLattice<'_>,
    frame: RectF,
    point: [f64; 2],
) -> ([f64; 2], f32) {
    let (columns, rows) = (control.columns, control.rows);
    if columns < 2 || rows < 2 || control.offsets.len() != columns * rows {
        return ([0.0, 0.0], 0.0);
    }
    let left = f64::from(frame.x);
    let top = f64::from(frame.y);
    let width = f64::from(frame.width);
    let height = f64::from(frame.height);
    let across = if width > 0.0 {
        ((point[0] - left) / width).clamp(0.0, 1.0) * (columns - 1) as f64
    } else {
        0.0
    };
    let down = if height > 0.0 {
        ((point[1] - top) / height).clamp(0.0, 1.0) * (rows - 1) as f64
    } else {
        0.0
    };
    let offset = |column: isize, row: isize, axis: usize| {
        let column = column.clamp(0, columns as isize - 1) as usize;
        let row = row.clamp(0, rows as isize - 1) as usize;
        f64::from(control.offsets[row * columns + column][axis])
    };
    let (column, along) = cell(across, columns);
    let (row, below) = cell(down, rows);
    let moved = [0, 1].map(|axis| {
        if control.smooth {
            let line = |row: isize| {
                catmull_rom(
                    [-1, 0, 1, 2].map(|step| offset(column + step, row, axis)),
                    along,
                )
            };
            catmull_rom([-1, 0, 1, 2].map(|step| line(row + step)), below)
        } else {
            let line = |row: isize| {
                offset(column, row, axis) * (1.0 - along) + offset(column + 1, row, axis) * along
            };
            line(row) * (1.0 - below) + line(row + 1) * below
        }
    });
    let shade = if control.shade.len() == columns * rows {
        let shade = |column: isize, row: isize| {
            let column = column.clamp(0, columns as isize - 1) as usize;
            let row = row.clamp(0, rows as isize - 1) as usize;
            f64::from(control.shade[row * columns + column])
        };
        let line = |row: isize| shade(column, row) * (1.0 - along) + shade(column + 1, row) * along;
        (line(row) * (1.0 - below) + line(row + 1) * below) as f32
    } else {
        0.0
    };
    (moved, shade.clamp(-1.0, 1.0))
}

/// Returns the (offset, shade) at logical point (from top-left) on a window of size bent by
/// lattice, where shade ranges from -1 (white) to 1 (black).
/// Points outside the window clamp to the nearest edge point.
pub fn displacement(lattice: &Lattice, size: [f32; 2], point: [f64; 2]) -> ([f64; 2], f32) {
    displacement_control(
        ControlLattice {
            columns: usize::from(lattice.columns),
            rows: usize::from(lattice.rows),
            smooth: lattice.smooth,
            offsets: &lattice.offsets,
            shade: &lattice.shade,
        },
        RectF::new(0.0, 0.0, size[0], size[1]),
        point,
    )
}

/// Theme-blind displaced surface lattice: `cols` × `rows` cells (each in `1..=BEND_MOST_CELLS`),
/// carrying `(cols + 1) * (rows + 1)` displaced screen-space vertex positions and optional
/// per-vertex shading in `-1.0..=1.0`.
///
/// Builds a [`NodeKind::Mesh3D`] (`BuiltinEffect::Deform`) directly for live client surfaces,
/// usable by both [`Lattice`] and external lattice evaluators.
#[derive(Clone, Debug, PartialEq)]
pub struct GenericDeformLattice {
    pub cols: u32,
    pub rows: u32,
    /// Displaced screen-space vertex positions, row-major (`(cols + 1) * (rows + 1)` entries).
    pub points: Vec<[f32; 2]>,
    /// Optional per-vertex shading in `-1.0..=1.0` (`-1` toward white, `0` none, `+1` toward
    /// black); either empty or `(cols + 1) * (rows + 1)` entries.
    pub shade: Vec<f32>,
}

fn mesh_cells_for_span(length: f32, control_spans: u32, smooth: bool) -> u32 {
    let base = ((length / BEND_CELL).ceil() as u32).clamp(1, BEND_MOST_CELLS);
    if smooth || control_spans <= 1 {
        return base;
    }
    let spans = control_spans.min(BEND_MOST_CELLS);
    let mult = base.div_ceil(spans).max(1);
    let max_aligned = (BEND_MOST_CELLS / spans).max(1) * spans;
    (mult * spans).min(max_aligned).max(spans)
}

impl GenericDeformLattice {
    /// Expected number of vertices `(cols + 1) * (rows + 1)` when dimensions are valid.
    #[must_use]
    pub fn vertex_count(&self) -> Option<usize> {
        let cols = usize::try_from(self.cols).ok()?.checked_add(1)?;
        let rows = usize::try_from(self.rows).ok()?.checked_add(1)?;
        cols.checked_mul(rows)
    }

    /// Validates dimensions, vertex/shade lengths, finiteness, shade range (`-1.0..=1.0`),
    /// and bounded displacement extent relative to `unbent_frame`.
    pub fn validate(&self, unbent_frame: RectF) -> anyhow::Result<()> {
        ensure!(
            unbent_frame.x.is_finite()
                && unbent_frame.y.is_finite()
                && unbent_frame.width.is_finite()
                && unbent_frame.height.is_finite()
                && unbent_frame.width > 0.0
                && unbent_frame.height > 0.0,
            "deform unbent frame must be finite and non-empty"
        );
        ensure!(
            (1..=BEND_MOST_CELLS).contains(&self.cols)
                && (1..=BEND_MOST_CELLS).contains(&self.rows),
            "deform lattice cells ({}x{}) outside 1..={BEND_MOST_CELLS}",
            self.cols,
            self.rows
        );
        let expected = self
            .vertex_count()
            .ok_or_else(|| anyhow::anyhow!("deform lattice vertex count overflow"))?;
        ensure!(
            self.points.len() == expected,
            "deform lattice has {} points, expected {expected}",
            self.points.len()
        );
        ensure!(
            self.shade.is_empty() || self.shade.len() == expected,
            "deform lattice has {} shade entries, expected 0 or {expected}",
            self.shade.len()
        );
        let min_x = unbent_frame.x - MAX_DEFORM_EXTENT;
        let max_x = unbent_frame.right() + MAX_DEFORM_EXTENT;
        let min_y = unbent_frame.y - MAX_DEFORM_EXTENT;
        let max_y = unbent_frame.bottom() + MAX_DEFORM_EXTENT;
        for (idx, &[x, y]) in self.points.iter().enumerate() {
            ensure!(
                x.is_finite() && y.is_finite(),
                "deform lattice vertex {idx} is not finite"
            );
            ensure!(
                (min_x..=max_x).contains(&x) && (min_y..=max_y).contains(&y),
                "deform lattice vertex {idx} ({x}, {y}) exceeds bounded extent around frame"
            );
        }
        for (idx, &s) in self.shade.iter().enumerate() {
            ensure!(
                s.is_finite() && (-1.0..=1.0).contains(&s),
                "deform lattice shade {idx} ({s}) must be finite and in -1.0..=1.0"
            );
        }
        Ok(())
    }

    /// Samples a [`Lattice`] onto a `GenericDeformLattice` over `frame`.
    #[must_use]
    pub fn from_lattice(lattice: &Lattice, frame: RectF) -> Self {
        let control_spans_x = u32::from(lattice.columns.saturating_sub(1));
        let control_spans_y = u32::from(lattice.rows.saturating_sub(1));
        let cols = mesh_cells_for_span(frame.width, control_spans_x, lattice.smooth);
        let rows = mesh_cells_for_span(frame.height, control_spans_y, lattice.smooth);
        let size = [frame.width, frame.height];
        let count = ((cols + 1) * (rows + 1)) as usize;
        let mut points = Vec::with_capacity(count);
        let mut shade = Vec::with_capacity(count);
        let mut any_shade = false;
        for row in 0..=rows {
            for col in 0..=cols {
                let unbent = [
                    f64::from(frame.width) * f64::from(col) / f64::from(cols),
                    f64::from(frame.height) * f64::from(row) / f64::from(rows),
                ];
                let (moved, s) = displacement(lattice, size, unbent);
                points.push([
                    frame.x + (unbent[0] + moved[0]) as f32,
                    frame.y + (unbent[1] + moved[1]) as f32,
                ]);
                if s != 0.0 {
                    any_shade = true;
                }
                shade.push(s);
            }
        }
        if !any_shade {
            shade.clear();
        }
        Self {
            cols,
            rows,
            points,
            shade,
        }
    }

    /// Samples a [`ControlLattice`] defined over `control_frame` onto `unbent_surface`,
    /// applying the bend first and then post-bend `scale` around `pivot` and `translation`.
    /// Returns the sampled [`GenericDeformLattice`] together with the post-transform unbent
    /// rectangle (`flat_frame`) used for plain-window fallback.
    pub fn from_control_lattice(
        control: ControlLattice<'_>,
        control_frame: RectF,
        unbent_surface: RectF,
        scale: [f32; 2],
        pivot: [f32; 2],
        translation: [f32; 2],
    ) -> anyhow::Result<(Self, RectF)> {
        ensure!(
            control.columns >= 2
                && control.rows >= 2
                && control.offsets.len() == control.columns * control.rows,
            "control lattice dimensions or offset count invalid"
        );
        ensure!(
            control.shade.is_empty() || control.shade.len() == control.columns * control.rows,
            "control lattice shade count invalid"
        );
        ensure!(
            control
                .offsets
                .iter()
                .all(|o| o[0].is_finite() && o[1].is_finite()),
            "control lattice offsets must be finite"
        );
        ensure!(
            control
                .shade
                .iter()
                .all(|&s| s.is_finite() && (-1.0..=1.0).contains(&s)),
            "control lattice shade values must be finite and in -1.0..=1.0"
        );
        ensure!(
            control_frame.x.is_finite()
                && control_frame.y.is_finite()
                && control_frame.width.is_finite()
                && control_frame.height.is_finite()
                && control_frame.width > 0.0
                && control_frame.height > 0.0,
            "control lattice frame must be finite and non-empty"
        );
        ensure!(
            unbent_surface.x.is_finite()
                && unbent_surface.y.is_finite()
                && unbent_surface.width.is_finite()
                && unbent_surface.height.is_finite()
                && unbent_surface.width > 0.0
                && unbent_surface.height > 0.0,
            "unbent surface bounds must be finite and non-empty"
        );
        ensure!(
            scale.iter().all(|&v| v.is_finite() && v > 0.0)
                && pivot.iter().all(|v| v.is_finite())
                && translation.iter().all(|v| v.is_finite()),
            "post-bend transform parameters must be finite with positive scale"
        );
        let place = |axis: usize, value: f64| -> f64 {
            f64::from(pivot[axis])
                + (value - f64::from(pivot[axis])) * f64::from(scale[axis])
                + f64::from(translation[axis])
        };
        let flat_frame = RectF::new(
            place(0, f64::from(unbent_surface.x)) as f32,
            place(1, f64::from(unbent_surface.y)) as f32,
            unbent_surface.width * scale[0],
            unbent_surface.height * scale[1],
        );
        let cols = mesh_cells_for_span(
            flat_frame.width,
            (control.columns - 1) as u32,
            control.smooth,
        );
        let rows =
            mesh_cells_for_span(flat_frame.height, (control.rows - 1) as u32, control.smooth);
        let count = ((cols + 1) * (rows + 1)) as usize;
        let mut points = Vec::with_capacity(count);
        let mut shade = Vec::with_capacity(count);
        let mut any_shade = false;
        for row in 0..=rows {
            for col in 0..=cols {
                let unbent = [
                    f64::from(unbent_surface.x)
                        + f64::from(unbent_surface.width) * f64::from(col) / f64::from(cols),
                    f64::from(unbent_surface.y)
                        + f64::from(unbent_surface.height) * f64::from(row) / f64::from(rows),
                ];
                let (moved, s) = displacement_control(control, control_frame, unbent);
                let placed = [
                    place(0, unbent[0] + moved[0]) as f32,
                    place(1, unbent[1] + moved[1]) as f32,
                ];
                points.push(placed);
                if s != 0.0 {
                    any_shade = true;
                }
                shade.push(s);
            }
        }
        if !any_shade {
            shade.clear();
        }
        let lattice = Self {
            cols,
            rows,
            points,
            shade,
        };
        lattice.validate(flat_frame)?;
        Ok((lattice, flat_frame))
    }

    /// Builds the `BuiltinEffect::Deform` [`NodeKind::Mesh3D`] covering the full surface (`0..1`).
    pub fn to_mesh_node(
        &self,
        unbent_frame: RectF,
        surface: SurfaceId,
    ) -> anyhow::Result<NodeKind> {
        self.to_mesh_node_with_uv(unbent_frame, RectF::new(0.0, 0.0, 1.0, 1.0), surface)
    }

    /// Builds the `BuiltinEffect::Deform` [`NodeKind::Mesh3D`] sampling `uv_rect` within `0..=1`.
    pub fn to_mesh_node_with_uv(
        &self,
        unbent_frame: RectF,
        uv_rect: RectF,
        surface: SurfaceId,
    ) -> anyhow::Result<NodeKind> {
        self.validate(unbent_frame)?;
        ensure!(
            uv_rect.x.is_finite()
                && uv_rect.y.is_finite()
                && uv_rect.width.is_finite()
                && uv_rect.height.is_finite()
                && uv_rect.x >= 0.0
                && uv_rect.y >= 0.0
                && uv_rect.width > 0.0
                && uv_rect.height > 0.0
                && uv_rect.right() <= 1.0001
                && uv_rect.bottom() <= 1.0001,
            "deform UV rect must be finite, non-empty, and within 0..=1"
        );
        let (across, down) = (self.cols, self.rows);
        let mut vertices = Vec::with_capacity(self.points.len());
        let mut low = [f32::INFINITY; 2];
        let mut high = [f32::NEG_INFINITY; 2];
        for row in 0..=down {
            let v_frac = row as f32 / down as f32;
            let unbent_y = unbent_frame.y + unbent_frame.height * v_frac;
            let uv_y = (uv_rect.y + uv_rect.height * v_frac).clamp(0.0, 1.0);
            for column in 0..=across {
                let u_frac = column as f32 / across as f32;
                let unbent_x = unbent_frame.x + unbent_frame.width * u_frac;
                let uv_x = (uv_rect.x + uv_rect.width * u_frac).clamp(0.0, 1.0);
                let idx = (row * (across + 1) + column) as usize;
                let pos = self.points[idx];
                let shade = self.shade.get(idx).copied().unwrap_or(0.0);
                for axis in 0..2 {
                    low[axis] = low[axis].min(pos[axis]);
                    high[axis] = high[axis].max(pos[axis]);
                }
                vertices.push(Vertex3D {
                    pos: [pos[0], pos[1], shade],
                    normal: [unbent_x, unbent_y, 0.0],
                    uv: [uv_x, uv_y],
                });
            }
        }
        let mut indices = Vec::with_capacity((across * down * 6) as usize);
        for row in 0..down {
            for column in 0..across {
                let top_left = row * (across + 1) + column;
                let bottom_left = top_left + across + 1;
                indices.extend_from_slice(&[
                    top_left,
                    top_left + 1,
                    bottom_left,
                    bottom_left,
                    top_left + 1,
                    bottom_left + 1,
                ]);
            }
        }
        let bounds = RectF::new(
            low[0].floor() - 1.0,
            low[1].floor() - 1.0,
            high[0].ceil() - low[0].floor() + 2.0,
            high[1].ceil() - low[1].floor() + 2.0,
        );
        Ok(NodeKind::Mesh3D {
            bounds,
            vertices,
            indices,
            material: MaterialRef {
                shader_id: Some(BuiltinEffect::Deform.shader_id()),
                base_color: ColorRgba::WHITE,
                roughness: 0.5,
                metallic: 0.0,
                albedo_texture: Some(ResourceId(surface.0)),
                normal_texture: None,
            },
            lights: Vec::new(),
        })
    }

    /// Builds the deformed mesh node, or cleanly falls back to a plain unbent
    /// [`NodeKind::ExternalSurface`] if validation fails so a client window can never vanish.
    #[must_use]
    pub fn to_mesh_or_plain(&self, unbent_frame: RectF, surface: SurfaceId) -> NodeKind {
        self.to_mesh_node(unbent_frame, surface)
            .unwrap_or_else(|_| NodeKind::ExternalSurface {
                bounds: unbent_frame,
                surface_id: surface,
                buffer_id: 0,
                source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                opacity: 1.0,
                color_description_id: None,
            })
    }
}

pub fn deform_mesh(lattice: &Lattice, frame: RectF, surface: SurfaceId) -> NodeKind {
    GenericDeformLattice::from_lattice(lattice, frame).to_mesh_or_plain(frame, surface)
}

/// Parameters describing a custom `WindowEffect` composed with a `Deform` lattice.
#[derive(Clone, Copy, Debug)]
pub struct WindowEffectSpec {
    pub shader_id: ShaderId,
    pub uniforms: [f32; 16],
    pub margin: [f32; 4],
    pub unscaled_size: Option<[f32; 2]>,
    pub reads_backdrop: bool,
    pub quality_cost: u16,
}

/// Maximum lattice cells added per margin strip around a deformed window effect.
const MARGIN_MOST_CELLS: u32 = 8;

/// Builds a combined `BuiltinEffect::Deform` [`NodeKind::Mesh3D`] and its paired
/// [`SurfaceEffectPass`] from a [`ControlLattice`] and [`WindowEffectSpec`].
///
/// The mesh grid covers the window plus its scaled margins with explicit grid lines aligned to
/// all four window edges so:
/// - interior vertices match standalone `Deform` identically;
/// - margin halos inherit edge displacement/shade smoothly along curved edges;
/// - flat lattices map 1:1 onto standalone `WindowEffect` without shifting or clipping halos;
/// - degrading to `Deform` alone cleanly strips margin triangles and remaps inner UVs to `0..1`.
#[allow(clippy::too_many_arguments)]
pub fn build_deformed_effect_mesh(
    control: ControlLattice<'_>,
    control_frame: RectF,
    unbent_surface: RectF,
    scale: [f32; 2],
    pivot: [f32; 2],
    translation: [f32; 2],
    surface: SurfaceId,
    spec: WindowEffectSpec,
) -> anyhow::Result<(NodeKind, SurfaceEffectPass)> {
    ensure!(
        control.columns >= 2
            && control.rows >= 2
            && control.offsets.len() == control.columns * control.rows,
        "control lattice dimensions or offset count invalid"
    );
    ensure!(
        control.shade.is_empty() || control.shade.len() == control.columns * control.rows,
        "control lattice shade count invalid"
    );
    ensure!(
        control
            .offsets
            .iter()
            .all(|o| o[0].is_finite() && o[1].is_finite()),
        "control lattice offsets must be finite"
    );
    ensure!(
        control
            .shade
            .iter()
            .all(|&s| s.is_finite() && (-1.0..=1.0).contains(&s)),
        "control lattice shade values must be finite and in -1.0..=1.0"
    );
    ensure!(
        control_frame.x.is_finite()
            && control_frame.y.is_finite()
            && control_frame.width.is_finite()
            && control_frame.height.is_finite()
            && control_frame.width > 0.0
            && control_frame.height > 0.0,
        "control lattice frame must be finite and non-empty"
    );
    ensure!(
        unbent_surface.x.is_finite()
            && unbent_surface.y.is_finite()
            && unbent_surface.width.is_finite()
            && unbent_surface.height.is_finite()
            && unbent_surface.width > 0.0
            && unbent_surface.height > 0.0,
        "unbent surface bounds must be finite and non-empty"
    );
    ensure!(
        scale.iter().all(|&v| v.is_finite() && v > 0.0)
            && pivot.iter().all(|v| v.is_finite())
            && translation.iter().all(|v| v.is_finite()),
        "post-bend transform parameters must be finite with positive scale"
    );
    ensure!(
        spec.uniforms.iter().all(|u| u.is_finite()),
        "window effect uniforms must be finite"
    );

    let place = |axis: usize, value: f64| -> f64 {
        f64::from(pivot[axis])
            + (value - f64::from(pivot[axis])) * f64::from(scale[axis])
            + f64::from(translation[axis])
    };
    let flat_window = RectF::new(
        place(0, f64::from(unbent_surface.x)) as f32,
        place(1, f64::from(unbent_surface.y)) as f32,
        unbent_surface.width * scale[0],
        unbent_surface.height * scale[1],
    );
    let clamped_margin = spec.margin.map(|side| {
        if side.is_finite() {
            side.clamp(0.0, WINDOW_MARGIN_MAX)
        } else {
            0.0
        }
    });
    let unscaled_size = match spec.unscaled_size {
        Some([uw, uh])
            if uw.is_finite()
                && uh.is_finite()
                && uw > 0.0
                && uh > 0.0
                && ((uw - flat_window.width).abs() > 1e-3
                    || (uh - flat_window.height).abs() > 1e-3) =>
        {
            [uw, uh]
        }
        _ => [flat_window.width, flat_window.height],
    };
    let effect_pass = SurfaceEffectPass {
        shader_id: spec.shader_id,
        uniforms: spec.uniforms,
        margin: clamped_margin,
        window_bounds: flat_window,
        unscaled_size,
        reads_backdrop: spec.reads_backdrop,
        quality_cost: spec.quality_cost,
    };
    let flat_pass = effect_pass.pass_bounds();
    let flat_sx = flat_window.width / unscaled_size[0];
    let flat_sy = flat_window.height / unscaled_size[1];
    let fm = [
        clamped_margin[0] * flat_sx,
        clamped_margin[1] * flat_sy,
        clamped_margin[2] * flat_sx,
        clamped_margin[3] * flat_sy,
    ];
    let um = [
        f64::from(fm[0]) / f64::from(scale[0]),
        f64::from(fm[1]) / f64::from(scale[1]),
        f64::from(fm[2]) / f64::from(scale[0]),
        f64::from(fm[3]) / f64::from(scale[1]),
    ];

    let build_axis = |start: f64,
                      span: f64,
                      lead_u: f64,
                      lead_f: f32,
                      trail_u: f64,
                      trail_f: f32,
                      inner_cells: u32|
     -> Vec<f64> {
        let lead_cells = if lead_u > 0.0 {
            ((lead_f / BEND_CELL).ceil() as u32).clamp(1, MARGIN_MOST_CELLS)
        } else {
            0
        };
        let trail_cells = if trail_u > 0.0 {
            ((trail_f / BEND_CELL).ceil() as u32).clamp(1, MARGIN_MOST_CELLS)
        } else {
            0
        };
        let mut coords = Vec::with_capacity((lead_cells + inner_cells + trail_cells + 1) as usize);
        if lead_cells > 0 {
            let lead_start = start - lead_u;
            for k in 0..lead_cells {
                coords.push(lead_start + lead_u * f64::from(k) / f64::from(lead_cells));
            }
        }
        for k in 0..=inner_cells {
            coords.push(start + span * f64::from(k) / f64::from(inner_cells));
        }
        if trail_cells > 0 {
            let end = start + span;
            for k in 1..=trail_cells {
                coords.push(end + trail_u * f64::from(k) / f64::from(trail_cells));
            }
        }
        coords
    };

    let inner_cols = mesh_cells_for_span(
        flat_window.width,
        (control.columns - 1) as u32,
        control.smooth,
    );
    let inner_rows = mesh_cells_for_span(
        flat_window.height,
        (control.rows - 1) as u32,
        control.smooth,
    );
    let xs = build_axis(
        f64::from(unbent_surface.x),
        f64::from(unbent_surface.width),
        um[0],
        fm[0],
        um[2],
        fm[2],
        inner_cols,
    );
    let ys = build_axis(
        f64::from(unbent_surface.y),
        f64::from(unbent_surface.height),
        um[1],
        fm[1],
        um[3],
        fm[3],
        inner_rows,
    );

    let pass_x0 = f64::from(unbent_surface.x) - um[0];
    let pass_y0 = f64::from(unbent_surface.y) - um[1];
    let pass_w = (f64::from(unbent_surface.width) + um[0] + um[2]).max(1e-6);
    let pass_h = (f64::from(unbent_surface.height) + um[1] + um[3]).max(1e-6);
    let min_x = flat_pass.x - MAX_DEFORM_EXTENT;
    let max_x = flat_pass.right() + MAX_DEFORM_EXTENT;
    let min_y = flat_pass.y - MAX_DEFORM_EXTENT;
    let max_y = flat_pass.bottom() + MAX_DEFORM_EXTENT;

    let mut vertices = Vec::with_capacity(xs.len() * ys.len());
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    for &uy in &ys {
        let v_pass = (((uy - pass_y0) / pass_h) as f32).clamp(0.0, 1.0);
        let unbent_flat_y = place(1, uy) as f32;
        for &ux in &xs {
            let u_pass = (((ux - pass_x0) / pass_w) as f32).clamp(0.0, 1.0);
            let unbent_flat_x = place(0, ux) as f32;
            let (moved, s) = displacement_control(control, control_frame, [ux, uy]);
            let bent_x = place(0, ux + moved[0]) as f32;
            let bent_y = place(1, uy + moved[1]) as f32;
            ensure!(
                bent_x.is_finite()
                    && bent_y.is_finite()
                    && (min_x..=max_x).contains(&bent_x)
                    && (min_y..=max_y).contains(&bent_y),
                "deform lattice vertex ({bent_x}, {bent_y}) exceeds bounded extent around pass"
            );
            low[0] = low[0].min(bent_x);
            high[0] = high[0].max(bent_x);
            low[1] = low[1].min(bent_y);
            high[1] = high[1].max(bent_y);
            vertices.push(Vertex3D {
                pos: [bent_x, bent_y, s],
                normal: [unbent_flat_x, unbent_flat_y, 0.0],
                uv: [u_pass, v_pass],
            });
        }
    }

    let across = (xs.len() - 1) as u32;
    let down = (ys.len() - 1) as u32;
    let stride = xs.len() as u32;
    let mut indices = Vec::with_capacity((across * down * 6) as usize);
    for row in 0..down {
        for col in 0..across {
            let tl = row * stride + col;
            let bl = tl + stride;
            indices.extend_from_slice(&[tl, tl + 1, bl, bl, tl + 1, bl + 1]);
        }
    }
    let bounds = RectF::new(
        low[0].floor() - 1.0,
        low[1].floor() - 1.0,
        high[0].ceil() - low[0].floor() + 2.0,
        high[1].ceil() - low[1].floor() + 2.0,
    );
    let mesh = NodeKind::Mesh3D {
        bounds,
        vertices,
        indices,
        material: MaterialRef {
            shader_id: Some(BuiltinEffect::Deform.shader_id()),
            base_color: ColorRgba::WHITE,
            roughness: 0.5,
            metallic: 0.0,
            albedo_texture: Some(ResourceId(surface.0)),
            normal_texture: None,
        },
        lights: Vec::new(),
    };
    Ok((mesh, effect_pass))
}

/// Convenience helper building a combined `Deform` + `WindowEffect` node pair from a [`Lattice`].
pub fn deform_mesh_with_effect(
    lattice: &Lattice,
    frame: RectF,
    surface: SurfaceId,
    spec: WindowEffectSpec,
) -> anyhow::Result<(NodeKind, SurfaceEffectPass)> {
    build_deformed_effect_mesh(
        ControlLattice {
            columns: usize::from(lattice.columns),
            rows: usize::from(lattice.rows),
            smooth: lattice.smooth,
            offsets: &lattice.offsets,
            shade: &lattice.shade,
        },
        frame,
        frame,
        [1.0, 1.0],
        [frame.x, frame.y],
        [0.0, 0.0],
        surface,
        spec,
    )
}

/// Degrades a combined `Deform` + `WindowEffect` mesh to `Deform` alone on the raw client surface:
/// strips any margin triangles outside `effect.window_uv_rect()` and remaps interior vertex UVs
/// back to `0..=1` so the raw window surface is never stretched into the effect's margin halo.
#[must_use]
pub fn deform_only_stand_in(kind: &NodeKind, effect: &SurfaceEffectPass) -> Option<NodeKind> {
    let NodeKind::Mesh3D {
        vertices,
        indices,
        material,
        ..
    } = kind
    else {
        return None;
    };
    if effect.margin.iter().all(|&m| m <= 0.0) {
        return Some(kind.clone());
    }
    let [u0, v0, u1, v1] = effect.window_uv_rect();
    let du = u1 - u0;
    let dv = v1 - v0;
    if du <= 1e-6 || dv <= 1e-6 {
        return None;
    }
    const EPS: f32 = 1e-4;
    let in_window = |v: &Vertex3D| {
        v.uv[0] >= u0 - EPS && v.uv[0] <= u1 + EPS && v.uv[1] >= v0 - EPS && v.uv[1] <= v1 + EPS
    };
    let mut remap: Vec<Option<u32>> = vec![None; vertices.len()];
    let mut kept_vertices: Vec<Vertex3D> = Vec::new();
    let mut kept_indices: Vec<u32> = Vec::new();
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    for tri in indices.as_chunks::<3>().0 {
        let [Some(a), Some(b), Some(c)] = tri.map(|idx| vertices.get(idx as usize)) else {
            continue;
        };
        if !(in_window(a) && in_window(b) && in_window(c)) {
            continue;
        }
        for &idx in tri {
            let new_idx = *remap[idx as usize].get_or_insert_with(|| {
                let v = vertices[idx as usize];
                low[0] = low[0].min(v.pos[0]);
                high[0] = high[0].max(v.pos[0]);
                low[1] = low[1].min(v.pos[1]);
                high[1] = high[1].max(v.pos[1]);
                let remapped = Vertex3D {
                    pos: v.pos,
                    normal: v.normal,
                    uv: [
                        ((v.uv[0] - u0) / du).clamp(0.0, 1.0),
                        ((v.uv[1] - v0) / dv).clamp(0.0, 1.0),
                    ],
                };
                kept_vertices.push(remapped);
                (kept_vertices.len() - 1) as u32
            });
            kept_indices.push(new_idx);
        }
    }
    if kept_indices.is_empty() || !(low[0].is_finite() && high[0].is_finite()) {
        return None;
    }
    let bounds = RectF::new(
        low[0].floor() - 1.0,
        low[1].floor() - 1.0,
        high[0].ceil() - low[0].floor() + 2.0,
        high[1].ceil() - low[1].floor() + 2.0,
    );
    Some(NodeKind::Mesh3D {
        bounds,
        vertices: kept_vertices,
        indices: kept_indices,
        material: *material,
        lights: Vec::new(),
    })
}

pub fn surface_of(material: &MaterialRef) -> Option<SurfaceId> {
    material.albedo_texture.map(|id| SurfaceId(id.0))
}

/// One vertex of a bend as the rasterizer takes it: its place in target
/// pixels, its place on the surface and its shade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MeshPoint {
    pub at: [f32; 2],
    pub uv: [f32; 2],
    pub shade: f32,
}

/// Rasterizes pixel centres inside region [left, top, right, bottom] covered by triangles (points,
/// indices) using the top-left rule for shared edges.
/// Each covered pixel is visited once with barycentrically interpolated surface UV and shade.
pub(crate) fn rasterize(
    points: &[MeshPoint],
    indices: &[u32],
    region: [u32; 4],
    mut emit: impl FnMut(u32, u32, [f32; 2], f32),
) {
    let [rx0, ry0, rx1, ry1] = region;
    for triangle in indices.as_chunks::<3>().0 {
        let Some(mut v) = triangle
            .iter()
            .map(|index| points.get(*index as usize).copied())
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let edge = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| {
            (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
        };
        let mut area = edge(v[0].at, v[1].at, v[2].at);
        if area == 0.0 || !area.is_finite() {
            continue;
        }
        if area < 0.0 {
            v.swap(1, 2);
            area = -area;
        }
        // Y-down clockwise screen space: top edges go right (dy==0, dx>0), left edges go up (dy<0).
        let owns = |a: [f32; 2], b: [f32; 2]| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            (dy == 0.0 && dx > 0.0) || dy < 0.0
        };
        let edges = [(1, 2), (2, 0), (0, 1)];
        let low_x = v.iter().map(|p| p.at[0]).fold(f32::INFINITY, f32::min);
        let high_x = v.iter().map(|p| p.at[0]).fold(f32::NEG_INFINITY, f32::max);
        let low_y = v.iter().map(|p| p.at[1]).fold(f32::INFINITY, f32::min);
        let high_y = v.iter().map(|p| p.at[1]).fold(f32::NEG_INFINITY, f32::max);
        let x0 = (low_x - 0.5).floor().max(rx0 as f32) as u32;
        let x1 = ((high_x + 0.5).ceil().max(0.0) as u32).min(rx1);
        let y0 = (low_y - 0.5).floor().max(ry0 as f32) as u32;
        let y1 = ((high_y + 0.5).ceil().max(0.0) as u32).min(ry1);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let mut weights = [0.0_f32; 3];
                let mut inside = true;
                for (slot, (a, b)) in edges.iter().enumerate() {
                    let e = edge(v[*a].at, v[*b].at, p);
                    if e < 0.0 || (e == 0.0 && !owns(v[*a].at, v[*b].at)) {
                        inside = false;
                        break;
                    }
                    weights[slot] = e / area;
                }
                if !inside {
                    continue;
                }
                let uv = [0, 1].map(|axis| {
                    v[0].uv[axis] * weights[0]
                        + v[1].uv[axis] * weights[1]
                        + v[2].uv[axis] * weights[2]
                });
                let shade =
                    v[0].shade * weights[0] + v[1].shade * weights[1] + v[2].shade * weights[2];
                emit(x, y, uv, shade);
            }
        }
    }
}

/// What a bend draws at a pixel whose place on the surface is `uv`, its
/// shade `shade`, premultiplied: the WGSL fragment stage before opacity.
pub(crate) fn shade_pixel(surface: &super::Texels<'_>, uv: [f32; 2], shade: f32) -> [f32; 4] {
    let at = uv.map(|c| c.clamp(0.0, 1.0));
    let mut c = surface.bilinear(
        [at[0] * surface.width as f32, at[1] * surface.height as f32],
        true,
    );
    let s = shade.clamp(-1.0, 1.0);
    if s != 0.0 {
        let toward = if s < 0.0 { c[3] } else { 0.0 };
        for channel in c.iter_mut().take(3) {
            *channel = *channel * (1.0 - s.abs()) + toward * s.abs();
        }
    }
    c
}
