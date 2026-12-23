//! Indexed triangle meshes, built into buffers the caller owns.
//!
//! A mesh is a list of [`MeshVertex`] and a list of indices, three to a
//! triangle. Seen from outside, a triangle's corners run anticlockwise in a
//! right-handed space, so the cross product of its first two sides points
//! outwards, as its normals do. Every body is closed unless it says otherwise.
//!
//! Flat faces have corners of their own, as each corner carries its face's
//! normal; round ones share theirs.
//!
//! Every body is added whole or not at all: when one does not fit or cannot be
//! drawn, the mesh is as it was. [`MeshBuilder::emit`] hands a finished mesh to
//! the host, whose vertices these are.

use core::ops::RangeInclusive;

use seeddesk_theme_sdk::{emit_mesh3d_buffers, HostError, Mesh3dDesc, Mesh3dLight, NodeId, Place};

use crate::math::{sin_cos, sqrt, TAU};

/// One corner, laid out as the host reads it. Its normal has length 1.
pub use seeddesk_theme_sdk::Mesh3dVertex as MeshVertex;

/// A number a mesh's triangles name their corners by.
pub trait MeshIndex: Copy + Default {
    /// How many corners it can tell apart.
    const VERTICES: usize;

    /// The index of a corner below [`Self::VERTICES`].
    fn from_vertex(vertex: usize) -> Self;

    fn vertex(self) -> usize;
}

impl MeshIndex for u16 {
    const VERTICES: usize = 1 << 16;

    fn from_vertex(vertex: usize) -> Self {
        vertex as Self
    }

    fn vertex(self) -> usize {
        usize::from(self)
    }
}

impl MeshIndex for u32 {
    const VERTICES: usize = u32::MAX as usize;

    fn from_vertex(vertex: usize) -> Self {
        vertex as Self
    }

    fn vertex(self) -> usize {
        self as usize
    }
}

/// Why a body was not added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MeshError {
    /// No room for its corners, or no index for them.
    VerticesFull,
    IndicesFull,
    /// A size that is not above 0 or a number out of range, which makes no
    /// body.
    Invalid,
}

impl core::fmt::Display for MeshError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::VerticesFull => "the mesh has no room for more corners",
            Self::IndicesFull => "the mesh has no room for more triangles",
            Self::Invalid => "these measurements make no body",
        })
    }
}

impl core::error::Error for MeshError {}

type Point = [f32; 3];
type Added = Result<(), MeshError>;

/// Bodies are measured in pixels: larger ones are never drawn, and smaller
/// ones have no faces an `f32` could tell from an edge.
const LARGEST: f32 = 1.0e5;
const SMALLEST: f32 = 1.0e-2;
const SIZES: RangeInclusive<f32> = SMALLEST..=LARGEST;
/// Where a corner may lie: a body's own sizes add up to less.
const PLACES: RangeInclusive<f32> = -4.0 * LARGEST..=4.0 * LARGEST;

/// Buffers of fixed size for one mesh, on the stack or in a `static`.
#[derive(Clone, Debug)]
pub struct MeshBuffers<const VERTICES: usize, const INDICES: usize, I = u16> {
    vertices: [MeshVertex; VERTICES],
    indices: [I; INDICES],
}

impl<const VERTICES: usize, const INDICES: usize, I: MeshIndex> Default
    for MeshBuffers<VERTICES, INDICES, I>
{
    fn default() -> Self {
        Self {
            vertices: [MeshVertex::default(); VERTICES],
            indices: [I::default(); INDICES],
        }
    }
}

impl<const VERTICES: usize, const INDICES: usize, I: MeshIndex> MeshBuffers<VERTICES, INDICES, I> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts an empty mesh in the buffers.
    pub fn builder(&mut self) -> MeshBuilder<'_, I> {
        MeshBuilder::new(&mut self.vertices, &mut self.indices)
    }
}

/// Where a mesh ended at some moment, to move what came after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshMark {
    vertices: usize,
    indices: usize,
}

impl MeshMark {
    /// Before everything.
    pub const START: Self = Self {
        vertices: 0,
        indices: 0,
    };
}

/// Adds bodies to a mesh, all in the colour set last. Bodies are centred on
/// the origin; [`place`](Self::place) turns and moves them from there.
///
/// ```
/// use seeddesk_theme_kit::mesh3d::MeshBuffers;
///
/// let mut buffers = MeshBuffers::<64, 128>::new();
/// let mut mesh = buffers.builder();
/// mesh.set_color(0xC0A0_60FF);
/// let mark = mesh.mark();
/// mesh.octahedron([20.0, 30.0, 20.0])?;
/// mesh.place(mark, [0.0, 0.4, 0.0], [100.0, 80.0, 0.0])?;
/// assert_eq!(mesh.indices().len(), 8 * 3);
/// # Ok::<(), seeddesk_theme_kit::mesh3d::MeshError>(())
/// ```
#[derive(Debug)]
pub struct MeshBuilder<'a, I = u16> {
    vertices: &'a mut [MeshVertex],
    indices: &'a mut [I],
    used: MeshMark,
    color: u32,
}

impl<'a, I: MeshIndex> MeshBuilder<'a, I> {
    /// Starts an empty white mesh in buffers of any size.
    #[must_use]
    pub fn new(vertices: &'a mut [MeshVertex], indices: &'a mut [I]) -> Self {
        Self {
            vertices,
            indices,
            used: MeshMark::START,
            color: u32::MAX,
        }
    }

    /// The colour, packed as `0xRRGGBBAA`, of what is added from now on.
    pub fn set_color(&mut self, rgba: u32) {
        self.color = rgba;
    }

    #[must_use]
    pub fn vertices(&self) -> &[MeshVertex] {
        &self.vertices[..self.used.vertices]
    }

    #[must_use]
    pub fn indices(&self) -> &[I] {
        &self.indices[..self.used.indices]
    }

    /// The end of the mesh now.
    #[must_use]
    pub const fn mark(&self) -> MeshMark {
        self.used
    }

    /// The smallest box around the mesh, as its lowest and highest corner, or
    /// none while it is empty.
    #[must_use]
    pub fn bounds(&self) -> Option<[Point; 2]> {
        let (first, rest) = self.vertices().split_first()?;
        let start = [first.pos; 2];
        Some(rest.iter().fold(start, |[low, high], vertex| {
            [
                [0, 1, 2].map(|axis| low[axis].min(vertex.pos[axis])),
                [0, 1, 2].map(|axis| high[axis].max(vertex.pos[axis])),
            ]
        }))
    }

    /// Turns everything added since `mark` by `rotation` radians, first around
    /// x, then y, then z, and then moves it.
    pub fn place(&mut self, mark: MeshMark, rotation: Point, translation: Point) -> Added {
        let numbers = [rotation, translation];
        within(numbers.as_flattened(), -LARGEST..=LARGEST)?;
        let [x, y, z] = rotation.map(sin_cos);
        let turn = |[px, py, pz]: Point| {
            let (py, pz) = (py * x.1 - pz * x.0, py * x.0 + pz * x.1);
            let (px, pz) = (px * y.1 + pz * y.0, pz * y.1 - px * y.0);
            [px * z.1 - py * z.0, px * z.0 + py * z.1, pz]
        };
        let start = mark.vertices.min(self.used.vertices);
        for vertex in &mut self.vertices[start..self.used.vertices] {
            vertex.pos = plus(turn(vertex.pos), translation);
            // Many turns in a row must not wear the length away.
            vertex.normal = unit(turn(vertex.normal)).unwrap_or(vertex.normal);
        }
        Ok(())
    }

    /// Adds one corner and answers its number for [`triangle`](Self::triangle).
    pub fn vertex(&mut self, pos: Point, normal: Point, uv: [f32; 2]) -> Result<usize, MeshError> {
        within(&pos, PLACES)?;
        within(&uv, -LARGEST..=LARGEST)?;
        let normal = unit(normal).ok_or(MeshError::Invalid)?;
        let index = self.used.vertices;
        if index >= I::VERTICES {
            return Err(MeshError::VerticesFull);
        }
        let place = self.vertices.get_mut(index);
        *place.ok_or(MeshError::VerticesFull)? = MeshVertex {
            pos,
            normal,
            uv,
            color: self.color,
        };
        self.used.vertices += 1;
        Ok(index)
    }

    /// Adds a triangle between corners added before.
    pub fn triangle(&mut self, corners: [usize; 3]) -> Added {
        if corners.iter().any(|corner| *corner >= self.used.vertices) {
            return Err(MeshError::Invalid);
        }
        let start = self.used.indices;
        let place = self.indices.get_mut(start..start + 3);
        place
            .ok_or(MeshError::IndicesFull)?
            .copy_from_slice(&corners.map(I::from_vertex));
        self.used.indices += 3;
        Ok(())
    }

    /// Adds a flat face with corners of its own, three or more running
    /// anticlockwise around a convex outline.
    pub fn face(&mut self, corners: &[Point]) -> Added {
        if corners.len() < 3 {
            return Err(MeshError::Invalid);
        }
        self.flat(corners.len(), |index| corners[index])
    }

    /// [`face`](Self::face) with its corners from a function.
    fn flat(&mut self, count: usize, corner: impl Fn(usize) -> Point) -> Added {
        let sides = [minus(corner(1), corner(0)), minus(corner(2), corner(0))];
        let normal = cross(sides[0], sides[1]);
        self.whole(|mesh| {
            let start = mesh.used.vertices;
            for index in 0..count {
                // The texture's middle lies in the middle of the face.
                let (sin, cos) = sin_cos(TAU * index as f32 / count as f32);
                let uv = [0.5 + 0.5 * cos, 0.5 + 0.5 * sin];
                mesh.vertex(corner(index), normal, uv)?;
            }
            for index in 1..count - 1 {
                mesh.triangle([start, start + index, start + index + 1])?;
            }
            Ok(())
        })
    }

    /// Runs `add`, and takes back what it added if it fails.
    fn whole(&mut self, add: impl FnOnce(&mut Self) -> Added) -> Added {
        let before = self.used;
        let added = add(self);
        if added.is_err() {
            self.used = before;
        }
        added
    }

    /// Joins two rings of corners with flat faces: the one at `far` lies above
    /// the one at `near`, seen from a side both run anticlockwise around.
    fn wall(
        &mut self,
        sides: u32,
        near: impl Fn(u32) -> Point,
        far: impl Fn(u32) -> Point,
    ) -> Added {
        for side in 0..sides {
            let next = (side + 1) % sides;
            self.face(&[near(side), near(next), far(next), far(side)])?;
        }
        Ok(())
    }

    /// Closes a ring of corners with one flat face.
    fn cap(&mut self, sides: u32, corner: impl Fn(u32) -> Point) -> Added {
        self.flat(sides as usize, |side| corner(side as u32))
    }

    /// A prism around z, `height` tall. Its two ends have `radii[0]` below and
    /// `radii[1]` above, so it may taper.
    pub fn prism(&mut self, sides: u32, radii: [f32; 2], height: f32) -> Added {
        ring_of(sides)?;
        within(&[radii[0], radii[1], height], SIZES)?;
        let half = height * 0.5;
        let low = |side| on_circle(sides, side, radii[0], -half);
        let high = |side| on_circle(sides, side, radii[1], half);
        self.whole(|mesh| {
            mesh.wall(sides, low, high)?;
            mesh.cap(sides, high)?;
            mesh.cap(sides, |side| low(sides - 1 - side))
        })
    }

    /// A crystal around z: a prism `body` tall between two points, each
    /// `point` tall.
    pub fn crystal(&mut self, sides: u32, radius: f32, body: f32, point: f32) -> Added {
        ring_of(sides)?;
        within(&[radius, body, point], SIZES)?;
        let half = body * 0.5;
        let low = |side| on_circle(sides, side, radius, -half);
        let high = |side| on_circle(sides, side, radius, half);
        let tip = half + point;
        self.whole(|mesh| {
            mesh.wall(sides, low, high)?;
            for side in 0..sides {
                let next = (side + 1) % sides;
                mesh.face(&[high(side), high(next), [0.0, 0.0, tip]])?;
                mesh.face(&[low(next), low(side), [0.0, 0.0, -tip]])?;
            }
            Ok(())
        })
    }

    /// A plate facing z whose front edges are cut off at an angle, `bevel` wide
    /// and deep.
    pub fn beveled_plate(&mut self, size: [f32; 3], bevel: f32) -> Added {
        within(&[size[0], size[1], size[2], bevel], SIZES)?;
        let [x, y, z] = size.map(|side| side * 0.5);
        // Something of the front and of the sides has to remain.
        if x - bevel < SMALLEST || y - bevel < SMALLEST || size[2] - bevel < SMALLEST {
            return Err(MeshError::Invalid);
        }
        let ring = |inset: f32, z: f32| {
            let (x, y) = (x - inset, y - inset);
            move |side: u32| match side {
                0 => [-x, -y, z],
                1 => [x, -y, z],
                2 => [x, y, z],
                _ => [-x, y, z],
            }
        };
        let (back, edge, front) = (ring(0.0, -z), ring(0.0, z - bevel), ring(bevel, z));
        self.whole(|mesh| {
            mesh.wall(4, back, edge)?;
            mesh.wall(4, edge, front)?;
            mesh.cap(4, front)?;
            mesh.cap(4, |side| back(3 - side))
        })
    }

    /// A flat ring around z with square edges, such as a washer.
    pub fn ring(&mut self, inner: f32, outer: f32, height: f32, segments: u32) -> Added {
        ring_of(segments)?;
        within(&[inner, outer, height, outer - inner], SIZES)?;
        let half = height * 0.5;
        let on = |radius: f32, z: f32| move |side| on_circle(segments, side, radius, z);
        self.whole(|mesh| {
            mesh.wall(segments, on(outer, -half), on(outer, half))?;
            mesh.wall(segments, on(outer, half), on(inner, half))?;
            mesh.wall(segments, on(inner, half), on(inner, -half))?;
            mesh.wall(segments, on(inner, -half), on(outer, -half))
        })
    }

    /// A round ring around z: a tube of radius `minor` whose middle runs at
    /// `major`. Its faces are smooth.
    pub fn torus(&mut self, major: f32, minor: f32, segments: u32, sides: u32) -> Added {
        ring_of(segments)?;
        ring_of(sides)?;
        within(&[major, minor, major - minor], SIZES)?;
        self.whole(|mesh| {
            let start = mesh.used.vertices;
            // The seams are doubled, as the texture begins and ends there.
            for segment in 0..=segments {
                let around = segment as f32 / segments as f32;
                let (sin, cos) = turn(segment, segments);
                for side in 0..=sides {
                    let (up, out) = turn(side, sides);
                    let reach = major + minor * out;
                    mesh.vertex(
                        [reach * cos, reach * sin, minor * up],
                        [out * cos, out * sin, up],
                        [around, side as f32 / sides as f32],
                    )?;
                }
            }
            let at = |segment: u32, side: u32| {
                start + segment as usize * (sides as usize + 1) + side as usize
            };
            for segment in 0..segments {
                for side in 0..sides {
                    let (a, b) = (at(segment, side), at(segment + 1, side));
                    let (c, d) = (at(segment + 1, side + 1), at(segment, side + 1));
                    mesh.triangle([a, b, c])?;
                    mesh.triangle([a, c, d])?;
                }
            }
            Ok(())
        })
    }

    /// `count` straight bars of a square `width`, from `inner` to `outer` out
    /// around z like the spokes of a wheel.
    pub fn spokes(&mut self, count: u32, inner: f32, outer: f32, width: f32) -> Added {
        within(&[inner, outer, width, outer - inner], SIZES)?;
        if count == 0 || count > MOST_SIDES {
            return Err(MeshError::Invalid);
        }
        let half = width * 0.5;
        self.whole(|mesh| {
            for spoke in 0..count {
                let (sin, cos) = turn(spoke, count);
                let end = |out: f32| {
                    // Seen from outside along the spoke, anticlockwise.
                    move |side: u32| {
                        let (aside, up) = match side {
                            0 => (-half, -half),
                            1 => (half, -half),
                            2 => (half, half),
                            _ => (-half, half),
                        };
                        [out * cos - aside * sin, out * sin + aside * cos, up]
                    }
                };
                let (near, far) = (end(inner), end(outer));
                mesh.wall(4, near, far)?;
                mesh.cap(4, far)?;
                mesh.cap(4, |side| near(3 - side))?;
            }
            Ok(())
        })
    }

    /// A wheel around z: a round hub, `spokes` bars and a flat rim from
    /// `rim[0]` to `rim[1]`, all closed bodies that overlap a little.
    pub fn wheel(
        &mut self,
        spokes: u32,
        hub: f32,
        rim: [f32; 2],
        height: f32,
        segments: u32,
    ) -> Added {
        within(&[hub, rim[0] - hub, rim[1] - rim[0], height], SIZES)?;
        // The spokes end within the hub and within the rim, and lie a little
        // below their faces, so no two faces share a plane.
        let (from, to) = (hub * 0.5, (rim[0] + rim[1]) * 0.5);
        self.whole(|mesh| {
            mesh.prism(segments, [hub, hub], height)?;
            mesh.spokes(spokes, from, to, height * 0.6)?;
            mesh.ring(rim[0], rim[1], height, segments)
        })
    }

    /// Eight faces between the points at `radii` on the axes.
    pub fn octahedron(&mut self, radii: [f32; 3]) -> Added {
        within(&radii, SIZES)?;
        let [x, y, z] = radii;
        self.whole(|mesh| {
            for octant in 0..8u32 {
                let signs = [0, 1, 2].map(|axis| if octant >> axis & 1 == 0 { 1.0 } else { -1.0 });
                let a = [x * signs[0], 0.0, 0.0];
                let b = [0.0, y * signs[1], 0.0];
                let c = [0.0, 0.0, z * signs[2]];
                // Every mirrored axis turns the outline around.
                if octant.count_ones() % 2 == 0 {
                    mesh.face(&[a, b, c])?;
                } else {
                    mesh.face(&[b, a, c])?;
                }
            }
            Ok(())
        })
    }

    /// Twenty equal triangles around a sphere of `radius`.
    pub fn icosahedron(&mut self, radius: f32) -> Added {
        within(&[radius], SIZES)?;
        const FACES: [[usize; 3]; 20] = [
            [0, 11, 5],
            [0, 5, 1],
            [0, 1, 7],
            [0, 7, 10],
            [0, 10, 11],
            [1, 5, 9],
            [5, 11, 4],
            [11, 10, 2],
            [10, 7, 6],
            [7, 1, 8],
            [3, 9, 4],
            [3, 4, 2],
            [3, 2, 6],
            [3, 6, 8],
            [3, 8, 9],
            [4, 9, 5],
            [2, 4, 11],
            [6, 2, 10],
            [8, 6, 7],
            [9, 8, 1],
        ];
        // Three golden rectangles, standing in each other.
        let golden = (1.0 + sqrt(5.0)) * 0.5;
        let short = radius / sqrt(1.0 + golden * golden);
        let long = short * golden;
        let corners = [
            [-short, long, 0.0],
            [short, long, 0.0],
            [-short, -long, 0.0],
            [short, -long, 0.0],
            [0.0, -short, long],
            [0.0, short, long],
            [0.0, -short, -long],
            [0.0, short, -long],
            [long, 0.0, -short],
            [long, 0.0, short],
            [-long, 0.0, -short],
            [-long, 0.0, short],
        ];
        self.whole(|mesh| {
            for face in FACES {
                mesh.face(&face.map(|corner| corners[corner]))?;
            }
            Ok(())
        })
    }
}

impl MeshBuilder<'_, u16> {
    /// Draws the whole mesh as `desc` places it, lit by `lights`. An empty mesh
    /// draws nothing.
    ///
    /// Bodies of one colour hide each other by depth; those of a colour first
    /// used later cover the ones before. See [`emit_mesh3d_buffers`].
    pub fn emit(
        &self,
        place: impl Into<Place>,
        desc: &Mesh3dDesc,
        lights: &[Mesh3dLight],
    ) -> Result<Option<NodeId>, HostError> {
        if self.indices().is_empty() {
            return Ok(None);
        }
        emit_mesh3d_buffers(place, desc, self.vertices(), self.indices(), lights)
    }
}

/// More sides than this look no rounder, and their edges get too short.
const MOST_SIDES: u32 = 256;

fn ring_of(sides: u32) -> Added {
    if (3..=MOST_SIDES).contains(&sides) {
        Ok(())
    } else {
        Err(MeshError::Invalid)
    }
}

fn within(numbers: &[f32], range: RangeInclusive<f32>) -> Added {
    if numbers.iter().all(|number| range.contains(number)) {
        Ok(())
    } else {
        Err(MeshError::Invalid)
    }
}

/// Sine and cosine of the angle `step` of `steps` around the circle; the last
/// meets the first exactly.
fn turn(step: u32, steps: u32) -> (f32, f32) {
    sin_cos(TAU * (step % steps) as f32 / steps as f32)
}

fn on_circle(sides: u32, side: u32, radius: f32, z: f32) -> Point {
    let (sin, cos) = turn(side, sides);
    [radius * cos, radius * sin, z]
}

fn plus(a: Point, b: Point) -> Point {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn minus(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: Point, b: Point) -> Point {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// The direction of `v` with length 1, or none when it has none.
fn unit(v: Point) -> Option<Point> {
    // Scaled first, so that squares neither overflow nor vanish.
    let largest = v
        .iter()
        .fold(0.0f32, |largest, along| largest.max(along.abs()));
    if !(largest.is_normal() && v.iter().all(|along| along.is_finite())) {
        return None;
    }
    let v = v.map(|along| along / largest);
    let length = sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    Some(v.map(|along| along / length))
}
