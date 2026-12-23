//! Triangle meshes a theme module draws with `emit_mesh3d_buffers`, from
//! `tick` and from `world_render_output` alike.
//!
//! A mesh lies in the module's exported memory as four runs of little-endian
//! records:
//!
//! ```text
//! descriptor  [f32; 4] bounds (x, y, width, height)
//!  56 bytes   [f32; 3] centre, [f32; 3] rotation in radians
//!             f32 roughness, f32 metallic, f32 opacity, u32 flags
//! vertex      [f32; 3] position, [f32; 3] normal, [f32; 2] uv,
//!  36 bytes   u32 colour
//! index       u16, three to a triangle
//! light       u32 kind (0 directional, 1 point),
//!  28 bytes   [f32; 3] the way a directional light shines or where a point
//!             light stands, u32 colour, f32 intensity, f32 radius
//! ```
//!
//! Colours are straight sRGB packed as `0xRRGGBBAA`. Positions are turned
//! around x, then y, then z, and then moved to the centre: `x` right and `y`
//! down in the output's logical pixels (or its group's), `z` toward the
//! viewer. The cross product of a triangle's first two sides points out of its
//! front. Lights stand in the output's pixels whatever group the mesh is in,
//! and a radius of 0 reaches everywhere.
//!
//! The host turns an accepted mesh into ordinary [`NodeKind::Mesh3D`]
//! decorations, so every check any decoration passes
//! ([`super::sanitize_decorations`]) applies to it. Three things a scene mesh
//! cannot do itself are done here:
//!
//! - The renderer clips a mesh to its group, not to its own bounds. Triangles
//!   are therefore cut at the bounds, as the checks against protected surfaces
//!   look only at bounds.
//! - A scene mesh has one colour. The corners of a triangle must share theirs,
//!   and each colour becomes a node of its own, in the order the colours first
//!   appear. Depth is tested within a colour; between colours the later one
//!   covers the earlier.
//! - Back faces are left out when [`MESH3D_CULL_BACK_FACES`] asks for it.
//!
//! No light follows the pointer by itself: the renderer's pointer is not
//! subject to what the person lets themes see, as `host_pointer_x` is.

use seeddesk_scene::{ColorRgba, LightSource, MaterialRef, NodeKind, RectF, Transform3D, Vertex3D};

use super::host_api::{HOST_ERR_BUDGET_EXCEEDED, HOST_ERR_INVALID_INPUT};
use super::text_decor::unpack_rgba_u32;

/// Wire size of a mesh's descriptor.
pub const SANDBOX_MESH3D_DESCRIPTOR_BYTES: usize = 56;
/// Wire size of one vertex.
pub const SANDBOX_MESH3D_VERTEX_BYTES: usize = 36;
/// Wire size of one index.
pub const SANDBOX_MESH3D_INDEX_BYTES: usize = 2;
/// Wire size of one light.
pub const SANDBOX_MESH3D_LIGHT_BYTES: usize = 28;

/// The most vertices one mesh may have.
pub const MAX_SANDBOX_MESH3D_VERTICES_PER_NODE: usize = 2048;
/// The most indices one mesh may have, three to a triangle.
pub const MAX_SANDBOX_MESH3D_INDICES_PER_NODE: usize = 6144;
/// The most vertices all meshes of one frame may have together.
pub const MAX_SANDBOX_MESH3D_VERTICES_PER_FRAME: usize = 4096;
/// The most indices all meshes of one frame may have together.
pub const MAX_SANDBOX_MESH3D_INDICES_PER_FRAME: usize = 12_288;
/// The most lights one mesh may have.
pub const MAX_SANDBOX_MESH3D_LIGHTS: usize = 4;
/// The most colours one mesh may have, each drawn as a node of its own.
pub const MAX_SANDBOX_MESH3D_COLORS: usize = 16;
/// The largest position, size, radius or texture coordinate, either way.
pub const MAX_SANDBOX_MESH3D_COORDINATE: f32 = 1.0e6;
/// The brightest light.
pub const MAX_SANDBOX_MESH3D_LIGHT_INTENSITY: f32 = 64.0;

/// Flag: leave out triangles whose back faces the viewer. Without it both
/// sides are drawn and lit.
pub const MESH3D_CULL_BACK_FACES: u32 = 1;

/// Light kind: shines the same way everywhere.
pub const MESH3D_LIGHT_DIRECTIONAL: u32 = 0;
/// Light kind: shines from a place, up to its radius.
pub const MESH3D_LIGHT_POINT: u32 = 1;

/// Fuel each vertex, triangle and light costs, on top of the call's base cost.
const HOST_FUEL_MESH3D_VERTEX: u64 = 12;
const HOST_FUEL_MESH3D_TRIANGLE: u64 = 32;
const HOST_FUEL_MESH3D_LIGHT: u64 = 16;

/// A normal or direction shorter than this points nowhere.
const SHORTEST_DIRECTION: f32 = 1.0e-6;

/// How many records a call names, within every limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mesh3dCounts {
    pub vertices: usize,
    pub indices: usize,
    pub lights: usize,
}

impl Mesh3dCounts {
    /// Checks a call's counts against the limits of one mesh and, given what
    /// the frame's meshes already used, of one frame.
    pub fn check(
        vertices: u32,
        indices: u32,
        lights: u32,
        vertices_so_far: usize,
        indices_so_far: usize,
    ) -> Result<Self, i32> {
        let counts = Self {
            vertices: vertices as usize,
            indices: indices as usize,
            lights: lights as usize,
        };
        if vertices == 0 || indices == 0 || !indices.is_multiple_of(3) {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        if counts.vertices > MAX_SANDBOX_MESH3D_VERTICES_PER_NODE
            || counts.indices > MAX_SANDBOX_MESH3D_INDICES_PER_NODE
            || counts.lights > MAX_SANDBOX_MESH3D_LIGHTS
            || vertices_so_far.saturating_add(counts.vertices)
                > MAX_SANDBOX_MESH3D_VERTICES_PER_FRAME
            || indices_so_far.saturating_add(counts.indices) > MAX_SANDBOX_MESH3D_INDICES_PER_FRAME
        {
            return Err(HOST_ERR_BUDGET_EXCEEDED);
        }
        Ok(counts)
    }

    pub fn fuel(self) -> u64 {
        self.vertices as u64 * HOST_FUEL_MESH3D_VERTEX
            + (self.indices / 3) as u64 * HOST_FUEL_MESH3D_TRIANGLE
            + self.lights as u64 * HOST_FUEL_MESH3D_LIGHT
    }
}

/// The bytes of one call's four runs of records.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mesh3dBytes<'a> {
    pub descriptor: &'a [u8],
    pub vertices: &'a [u8],
    pub indices: &'a [u8],
    pub lights: &'a [u8],
}

/// Decodes a mesh into the nodes that draw it, one per colour with a visible
/// triangle, or the host error the call answers. Whether a mesh is refused
/// never depends on where it stands or how it is turned.
///
/// `depth_scale` is how much the renderer will enlarge the picture. It
/// enlarges `x` and `y` alone and leaves lights where they are, so depths,
/// normals and lights are adjusted here: a mesh looks the same at every scale.
pub(crate) fn decode_mesh3d(
    bytes: Mesh3dBytes<'_>,
    depth_scale: f32,
) -> Result<Vec<NodeKind>, i32> {
    let descriptor = Descriptor::decode(bytes.descriptor)?;
    let lights = records::<SANDBOX_MESH3D_LIGHT_BYTES>(bytes.lights)?
        .iter()
        .map(|record| decode_light(record, depth_scale))
        .collect::<Result<Vec<_>, _>>()?;
    let vertices = records::<SANDBOX_MESH3D_VERTEX_BYTES>(bytes.vertices)?
        .iter()
        .map(|record| decode_vertex(record, &descriptor, depth_scale))
        .collect::<Result<Vec<_>, _>>()?;
    let (triangles, rest) = records::<SANDBOX_MESH3D_INDEX_BYTES>(bytes.indices)?.as_chunks::<3>();
    if triangles.is_empty() || !rest.is_empty() {
        return Err(HOST_ERR_INVALID_INPUT);
    }

    let mut draws: Vec<Draw> = Vec::new();
    // Corners of a triangle share their colour, so a vertex belongs to one
    // draw only.
    let mut placed_as: Vec<Option<u32>> = vec![None; vertices.len()];
    for triangle in triangles {
        let named = triangle.map(|index| usize::from(u16::from_le_bytes(index)));
        let [Some(a), Some(b), Some(c)] = named.map(|index| vertices.get(index)) else {
            return Err(HOST_ERR_INVALID_INPUT);
        };
        if a.color != b.color || a.color != c.color {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        let known = draws.iter().position(|draw| draw.color == a.color);
        let slot = match known {
            Some(slot) => slot,
            None if draws.len() < MAX_SANDBOX_MESH3D_COLORS => {
                draws.push(Draw::new(a.color));
                draws.len() - 1
            }
            None => return Err(HOST_ERR_BUDGET_EXCEEDED),
        };
        let corners = [a.placed, b.placed, c.placed];
        let seen = area(&corners);
        if seen == 0.0 || (descriptor.cull_back_faces && seen < 0.0) {
            continue;
        }
        let draw = &mut draws[slot];
        if corners.iter().all(|corner| descriptor.contains(corner.pos)) {
            for (index, corner) in named.into_iter().zip(corners) {
                let at = *placed_as[index].get_or_insert_with(|| draw.vertex(corner));
                draw.indices.push(at);
            }
        } else {
            draw.outline(&descriptor.cut(&corners));
        }
    }
    Ok(draws
        .into_iter()
        .filter(|draw| !draw.indices.is_empty())
        .map(|draw| draw.into_node(&descriptor, &lights))
        .collect())
}

/// The triangles of one colour.
struct Draw {
    color: u32,
    vertices: Vec<Vertex3D>,
    indices: Vec<u32>,
}

impl Draw {
    const fn new(color: u32) -> Self {
        Self {
            color,
            vertices: Vec::new(),
            indices: Vec::new(),
        }
    }

    fn vertex(&mut self, vertex: Vertex3D) -> u32 {
        self.vertices.push(vertex);
        self.vertices.len() as u32 - 1
    }

    /// Fills a convex outline, or nothing when no part of it can be seen.
    fn outline(&mut self, corners: &[Vertex3D]) {
        let first = self.vertices.len() as u32;
        let before = self.indices.len();
        for at in 2..corners.len() {
            if area(&[corners[0], corners[at - 1], corners[at]]) != 0.0 {
                let at = first + at as u32;
                self.indices.extend([first, at - 1, at]);
            }
        }
        if self.indices.len() > before {
            self.vertices.extend_from_slice(corners);
        }
    }

    fn into_node(self, descriptor: &Descriptor, lights: &[LightSource]) -> NodeKind {
        let mut low = [f32::INFINITY; 2];
        let mut high = [f32::NEG_INFINITY; 2];
        for vertex in &self.vertices {
            for axis in 0..2 {
                low[axis] = low[axis].min(vertex.pos[axis]);
                high[axis] = high[axis].max(vertex.pos[axis]);
            }
        }
        // Rounded down where the far edge would otherwise come to lie past the
        // last corner, and so perhaps over a protected surface beside it.
        let size = |axis: usize| {
            let size = high[axis] - low[axis];
            if low[axis] + size > high[axis] {
                size.next_down()
            } else {
                size
            }
        };
        let ColorRgba([r, g, b, a]) = unpack_rgba_u32(self.color);
        NodeKind::Mesh3D {
            bounds: RectF::new(low[0], low[1], size(0), size(1)),
            vertices: self.vertices,
            indices: self.indices,
            material: MaterialRef {
                base_color: ColorRgba([r, g, b, a * descriptor.opacity]),
                roughness: descriptor.roughness,
                metallic: descriptor.metallic,
                ..MaterialRef::default()
            },
            lights: lights.to_vec(),
        }
    }
}

struct Descriptor {
    /// Left, top, right and bottom of what may be drawn.
    edges: [f32; 4],
    center: [f32; 3],
    rotation: Transform3D,
    roughness: f32,
    metallic: f32,
    opacity: f32,
    cull_back_faces: bool,
}

impl Descriptor {
    fn decode(bytes: &[u8]) -> Result<Self, i32> {
        let [record] = records::<SANDBOX_MESH3D_DESCRIPTOR_BYTES>(bytes)? else {
            return Err(HOST_ERR_INVALID_INPUT);
        };
        let [x, y, width, height] = coordinates(floats(record, 0))?;
        if width <= 0.0 || height <= 0.0 {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        let center = coordinates(floats(record, 16))?;
        let [turn_x, turn_y, turn_z] = finite(floats(record, 28))?;
        let [roughness, metallic, opacity] =
            finite(floats(record, 40))?.map(|value: f32| value.clamp(0.0, 1.0));
        let flags = word(record, 52);
        if flags & !MESH3D_CULL_BACK_FACES != 0 {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        Ok(Self {
            edges: [x, y, x + width, y + height],
            center,
            rotation: Transform3D::rotation_z(turn_z)
                .then(Transform3D::rotation_y(turn_y))
                .then(Transform3D::rotation_x(turn_x)),
            roughness,
            metallic,
            opacity,
            cull_back_faces: flags & MESH3D_CULL_BACK_FACES != 0,
        })
    }

    fn contains(&self, [x, y, _]: [f32; 3]) -> bool {
        let [left, top, right, bottom] = self.edges;
        x >= left && x <= right && y >= top && y <= bottom
    }

    /// The part of a triangle within the bounds, as a convex outline of at
    /// most seven corners, or empty when nothing is left.
    fn cut(&self, triangle: &[Vertex3D; 3]) -> Vec<Vertex3D> {
        let [left, top, right, bottom] = self.edges;
        let mut outline = triangle.to_vec();
        for (axis, edge, inwards) in [
            (0, left, 1.0),
            (1, top, 1.0),
            (0, right, -1.0),
            (1, bottom, -1.0),
        ] {
            let depth = |corner: &Vertex3D| (corner.pos[axis] - edge) * inwards;
            let mut kept = Vec::with_capacity(outline.len() + 1);
            for (index, from) in outline.iter().enumerate() {
                let to = &outline[(index + 1) % outline.len()];
                if depth(from) >= 0.0 {
                    kept.push(*from);
                }
                // Always measured from the inner end, so two triangles sharing
                // a side are cut at the very same point.
                let (inner, outer) = match (depth(from) >= 0.0, depth(to) >= 0.0) {
                    (true, false) => (from, to),
                    (false, true) => (to, from),
                    _ => continue,
                };
                // An inner end on the edge is where the side is cut, and kept.
                if depth(inner) == 0.0 {
                    continue;
                }
                let along = depth(inner) / (depth(inner) - depth(outer));
                let mut corner = between(inner, outer, along);
                corner.pos[axis] = edge;
                kept.push(corner);
            }
            outline = kept;
        }
        if outline.len() < 3 {
            return Vec::new();
        }
        // Cutting at one edge can round a corner back over another.
        for corner in &mut outline {
            corner.pos[0] = corner.pos[0].clamp(left, right);
            corner.pos[1] = corner.pos[1].clamp(top, bottom);
        }
        outline
    }
}

fn between(from: &Vertex3D, to: &Vertex3D, along: f32) -> Vertex3D {
    fn mix<const N: usize>(from: [f32; N], to: [f32; N], along: f32) -> [f32; N] {
        std::array::from_fn(|i| from[i] + (to[i] - from[i]) * along)
    }
    Vertex3D {
        pos: mix(from.pos, to.pos, along),
        normal: mix(from.normal, to.normal, along),
        uv: mix(from.uv, to.uv, along),
    }
}

/// Twice the area a triangle covers on the output: above 0 when its front is
/// seen, below 0 when its back is, and 0 when it is seen edge on.
fn area([a, b, c]: &[Vertex3D; 3]) -> f32 {
    let side = |to: &Vertex3D| [to.pos[0] - a.pos[0], to.pos[1] - a.pos[1]];
    let (first, second) = (side(b), side(c));
    first[0] * second[1] - first[1] * second[0]
}

struct ColoredVertex {
    placed: Vertex3D,
    color: u32,
}

fn decode_vertex(
    record: &[u8; SANDBOX_MESH3D_VERTEX_BYTES],
    descriptor: &Descriptor,
    depth_scale: f32,
) -> Result<ColoredVertex, i32> {
    let turn = |[x, y, z]: [f32; 3]| descriptor.rotation.transform_point(x, y, z);
    let pos = turn(coordinates(floats(record, 0))?);
    let normal = turn(direction(floats(record, 12))?);
    let uv = coordinates(floats(record, 24))?;
    let [x, y, z] = std::array::from_fn(|axis| descriptor.center[axis] + pos[axis]);
    Ok(ColoredVertex {
        placed: Vertex3D {
            pos: [x, y, z * depth_scale],
            normal: [normal[0], normal[1], normal[2] / depth_scale],
            uv,
        },
        color: word(record, 32),
    })
}

fn decode_light(
    record: &[u8; SANDBOX_MESH3D_LIGHT_BYTES],
    depth_scale: f32,
) -> Result<LightSource, i32> {
    let vector = floats(record, 4);
    let color = unpack_rgba_u32(word(record, 16));
    let [intensity, radius] = coordinates(floats(record, 20))?;
    if !(0.0..=MAX_SANDBOX_MESH3D_LIGHT_INTENSITY).contains(&intensity) || radius < 0.0 {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    match word(record, 0) {
        MESH3D_LIGHT_DIRECTIONAL => Ok(LightSource::Directional {
            direction: direction(vector)?,
            color,
            intensity,
        }),
        MESH3D_LIGHT_POINT => Ok(LightSource::Point {
            position: coordinates(vector)?.map(|along| along * depth_scale),
            color,
            intensity,
            radius: radius * depth_scale,
        }),
        _ => Err(HOST_ERR_INVALID_INPUT),
    }
}

/// Splits `bytes` into whole records.
fn records<const SIZE: usize>(bytes: &[u8]) -> Result<&[[u8; SIZE]], i32> {
    match bytes.as_chunks::<SIZE>() {
        (records, []) => Ok(records),
        _ => Err(HOST_ERR_INVALID_INPUT),
    }
}

fn word(record: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|byte| record[at + byte]))
}

fn floats<const N: usize>(record: &[u8], at: usize) -> [f32; N] {
    std::array::from_fn(|index| f32::from_bits(word(record, at + 4 * index)))
}

fn finite<const N: usize>(values: [f32; N]) -> Result<[f32; N], i32> {
    if values.iter().all(|value| value.is_finite()) {
        Ok(values)
    } else {
        Err(HOST_ERR_INVALID_INPUT)
    }
}

/// Numbers small enough that nothing computed from them overflows.
fn coordinates<const N: usize>(values: [f32; N]) -> Result<[f32; N], i32> {
    if values
        .iter()
        .all(|value| value.abs() <= MAX_SANDBOX_MESH3D_COORDINATE)
    {
        Ok(values)
    } else {
        Err(HOST_ERR_INVALID_INPUT)
    }
}

/// `vector` with length 1.
fn direction(vector: [f32; 3]) -> Result<[f32; 3], i32> {
    let [x, y, z] = coordinates(vector)?;
    let length = (x * x + y * y + z * z).sqrt();
    if length < SHORTEST_DIRECTION {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    Ok([x / length, y / length, z / length])
}
