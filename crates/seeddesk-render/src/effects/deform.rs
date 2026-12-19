//! Mesh3D vertex packing: pos=(bent_xy, shade), normal.xy=unbent_xy, albedo_texture=SurfaceId.

use seeddesk_appearance::appearance::window_deform::Lattice;
use seeddesk_scene::{ColorRgba, MaterialRef, NodeKind, RectF, ResourceId, SurfaceId, Vertex3D};

use super::BuiltinEffect;

/// The longest side of one cell of a bent window's mesh, in logical pixels.
pub const BEND_CELL: f32 = 12.0;

pub const BEND_MOST_CELLS: u32 = 64;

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

/// Returns the (offset, shade) at logical point (from top-left) on a window of size bent by
/// lattice, where shade ranges from -1 (white) to 1 (black).
/// Points outside the window clamp to the nearest edge point.
pub fn displacement(lattice: &Lattice, size: [f32; 2], point: [f64; 2]) -> ([f64; 2], f32) {
    let (columns, rows) = (usize::from(lattice.columns), usize::from(lattice.rows));
    if columns < 2 || rows < 2 || lattice.offsets.len() != columns * rows {
        return ([0.0, 0.0], 0.0);
    }
    let [width, height] = size.map(f64::from);
    let across = if width > 0.0 {
        (point[0] / width).clamp(0.0, 1.0) * (columns - 1) as f64
    } else {
        0.0
    };
    let down = if height > 0.0 {
        (point[1] / height).clamp(0.0, 1.0) * (rows - 1) as f64
    } else {
        0.0
    };
    let offset = |column: isize, row: isize, axis: usize| {
        let column = column.clamp(0, columns as isize - 1) as usize;
        let row = row.clamp(0, rows as isize - 1) as usize;
        f64::from(lattice.offsets[row * columns + column][axis])
    };
    let (column, along) = cell(across, columns);
    let (row, below) = cell(down, rows);
    let moved = [0, 1].map(|axis| {
        if lattice.smooth {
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
    let shade = if lattice.shade.len() == columns * rows {
        let shade = |column: isize, row: isize| {
            let column = column.clamp(0, columns as isize - 1) as usize;
            let row = row.clamp(0, rows as isize - 1) as usize;
            f64::from(lattice.shade[row * columns + column])
        };
        let line = |row: isize| shade(column, row) * (1.0 - along) + shade(column + 1, row) * along;
        (line(row) * (1.0 - below) + line(row + 1) * below) as f32
    } else {
        0.0
    };
    (moved, shade.clamp(-1.0, 1.0))
}

pub fn deform_mesh(lattice: &Lattice, frame: RectF, surface: SurfaceId) -> NodeKind {
    let count = |length: f32| ((length / BEND_CELL).ceil() as u32).clamp(1, BEND_MOST_CELLS);
    let (across, down) = (count(frame.width), count(frame.height));
    let size = [frame.width, frame.height];
    let mut vertices = Vec::with_capacity(((across + 1) * (down + 1)) as usize);
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    for row in 0..=down {
        for column in 0..=across {
            let unbent = [
                f64::from(frame.width) * f64::from(column) / f64::from(across),
                f64::from(frame.height) * f64::from(row) / f64::from(down),
            ];
            let (moved, shade) = displacement(lattice, size, unbent);
            let pos = [
                frame.x + (unbent[0] + moved[0]) as f32,
                frame.y + (unbent[1] + moved[1]) as f32,
            ];
            for axis in 0..2 {
                low[axis] = low[axis].min(pos[axis]);
                high[axis] = high[axis].max(pos[axis]);
            }
            vertices.push(Vertex3D {
                pos: [pos[0], pos[1], shade],
                normal: [frame.x + unbent[0] as f32, frame.y + unbent[1] as f32, 0.0],
                uv: [column as f32 / across as f32, row as f32 / down as f32],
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
    let bounds = if low[0].is_finite() && high[0].is_finite() {
        RectF::new(
            low[0].floor() - 1.0,
            low[1].floor() - 1.0,
            high[0].ceil() - low[0].floor() + 2.0,
            high[1].ceil() - low[1].floor() + 2.0,
        )
    } else {
        frame
    };
    NodeKind::Mesh3D {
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
    }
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
