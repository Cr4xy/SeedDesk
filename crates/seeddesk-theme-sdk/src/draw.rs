//! What `world_render_output` draws.
//!
//! An emitter answers the new node, or none when the host refused it: a
//! number that is not finite, a negative size, a layer the bundle may not draw
//! on, a full frame, or a call outside `world_render_output`.

use core::num::NonZeroI64;

use crate::{
    ffi, HostError, MAX_TEXT_ASSET_READ_BYTES, MESH3D_CULL_BACK_FACES, MESH3D_LIGHT_DIRECTIONAL,
    MESH3D_LIGHT_POINT, SANDBOX_MESH3D_DESCRIPTOR_BYTES, SANDBOX_MESH3D_LIGHT_BYTES,
    SANDBOX_MESH3D_VERTEX_BYTES,
};

/// Packs a straight-alpha sRGB colour as `0xRRGGBBAA`, as text and vector
/// paths take it.
#[must_use]
pub const fn rgba_u32(r: u8, g: u8, b: u8, a: u8) -> u32 {
    u32::from_be_bytes([r, g, b, a])
}

/// Packs `[r, g, b, a]` channels from 0 to 1, rounded to the nearest step.
/// Channels outside the range are clamped, and one that is not a number is 0.
#[must_use]
pub const fn pack_rgba_u32(color: [f32; 4]) -> u32 {
    const fn channel(value: f32) -> u8 {
        // The cast clamps, and turns NaN into 0.
        (value * 255.0 + 0.5) as u8
    }
    let [r, g, b, a] = color;
    rgba_u32(channel(r), channel(g), channel(b), channel(a))
}

/// The `[r, g, b, a]` channels, from 0 to 1, of a colour packed as
/// `0xRRGGBBAA`: exactly what the host reads from it.
#[must_use]
pub fn unpack_rgba_u32(rgba: u32) -> [f32; 4] {
    rgba.to_be_bytes().map(|channel| f32::from(channel) / 255.0)
}

/// Where a decoration is drawn. A bundle may draw above windows only with its
/// overlay permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum DecorationLayer {
    /// Behind every host and application surface.
    Background = 0,
    WindowChromeDecoration = 1,
    AmbientForeground = 2,
}

impl DecorationLayer {
    #[must_use]
    pub const fn from_i32(raw: i32) -> Option<Self> {
        Some(match raw {
            0 => Self::Background,
            1 => Self::WindowChromeDecoration,
            2 => Self::AmbientForeground,
            _ => return None,
        })
    }
}

/// A rectangle in the output's logical pixels.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// A node drawn in this frame. Its number means nothing in the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(NonZeroI64);

impl NodeId {
    fn from_answer(answer: i64) -> Option<Self> {
        NonZeroI64::new(answer).map(Self)
    }

    #[must_use]
    pub const fn get(self) -> i64 {
        self.0.get()
    }
}

/// A group drawn in this frame, which moves and fades what is drawn in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Group {
    node: NodeId,
    layer: DecorationLayer,
}

impl Group {
    #[must_use]
    pub const fn node(self) -> NodeId {
        self.node
    }

    #[must_use]
    pub const fn layer(self) -> DecorationLayer {
        self.layer
    }
}

/// Where a node goes: directly onto a layer, or into a [`Group`], whose layer
/// it then shares. Emitters take either.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    parent: i64,
    layer: i32,
}

impl Place {
    /// The parent node (0 for none) and layer an emitter is called with.
    pub(crate) const fn parts(self) -> (i64, i32) {
        (self.parent, self.layer)
    }
}

impl Group {
    /// The group the host opened in a chrome slot, drawn on the chrome layer.
    pub(crate) fn in_chrome_slot(answer: i64) -> Option<Self> {
        NodeId::from_answer(answer)
            .filter(|node| node.get() > 0)
            .map(|node| Self {
                node,
                layer: DecorationLayer::WindowChromeDecoration,
            })
    }
}

impl From<DecorationLayer> for Place {
    fn from(layer: DecorationLayer) -> Self {
        Self {
            parent: 0,
            layer: layer as i32,
        }
    }
}

impl From<Group> for Place {
    fn from(group: Group) -> Self {
        Self {
            parent: group.node.get(),
            layer: group.layer as i32,
        }
    }
}

/// Starts a group moved by `translation` and faded by `opacity`. Groups do not
/// nest.
pub fn emit_group(layer: DecorationLayer, translation: [f32; 3], opacity: f32) -> Option<Group> {
    let [x, y, z] = translation;
    // SAFETY: takes no pointer.
    let answer = unsafe { ffi::emit_group(x, y, z, opacity, layer as i32) };
    NodeId::from_answer(answer).map(|node| Group { node, layer })
}

/// Fills a box with rounded corners in a straight-alpha sRGB colour.
pub fn emit_sdf_box(
    place: impl Into<Place>,
    rect: Rect,
    corner_radius: f32,
    color: [f32; 4],
) -> Option<NodeId> {
    let Place { parent, layer } = place.into();
    let [r, g, b, a] = color;
    // SAFETY: takes no pointer.
    NodeId::from_answer(unsafe {
        ffi::emit_sdf_box(
            parent,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            corner_radius,
            r,
            g,
            b,
            a,
            layer,
        )
    })
}

/// Fills a box with square corners.
pub fn emit_rect(place: impl Into<Place>, rect: Rect, color: [f32; 4]) -> Option<NodeId> {
    emit_sdf_box(place, rect, 0.0, color)
}

/// Draws one of the bundle's own pictures, multiplied by `tint`.
pub fn emit_image(
    place: impl Into<Place>,
    resource_id: u64,
    rect: Rect,
    tint: [f32; 4],
) -> Option<NodeId> {
    let Place { parent, layer } = place.into();
    let resource_id = i64::try_from(resource_id).ok()?;
    let [r, g, b, a] = tint;
    // SAFETY: takes no pointer.
    NodeId::from_answer(unsafe {
        ffi::emit_image_asset(
            parent,
            resource_id,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            r,
            g,
            b,
            a,
            layer,
        )
    })
}

/// The resource id of the bundle's asset at `index`, counting in the order the bundle lists its
/// assets, for [`emit_image`]. A module finds its pictures this way whatever its theme is called;
/// `None` past the last.
pub fn asset_id(index: usize) -> Option<u64> {
    let index = i32::try_from(index).ok()?;
    // SAFETY: takes no pointer.
    let answer = unsafe { ffi::host_asset_id(index) };
    u64::try_from(answer).ok().filter(|id| *id != 0)
}

/// The shader id of the bundle's material at `index`, counting in the order the bundle lists its
/// materials, for [`emit_material_pass`]. A module finds its materials this way whatever its theme
/// is called; `None` past the last.
pub fn material_id(index: usize) -> Option<u64> {
    let index = i32::try_from(index).ok()?;
    // SAFETY: takes no pointer.
    let answer = unsafe { ffi::host_material_id(index) };
    u64::try_from(answer).ok().filter(|id| *id != 0)
}

/// Draws one of the bundle's own materials. `simulation` steps the material's
/// own ping-pong simulation, whose number is never 0.
pub fn emit_material_pass(
    place: impl Into<Place>,
    shader_id: u64,
    rect: Rect,
    uniforms: [f32; 4],
    simulation: Option<core::num::NonZeroU64>,
) -> Option<NodeId> {
    let Place { parent, layer } = place.into();
    let shader_id = i64::try_from(shader_id).ok()?;
    let ping_pong_id = match simulation {
        Some(id) => i64::try_from(id.get()).ok()?,
        None => 0,
    };
    let [u0, u1, u2, u3] = uniforms;
    // SAFETY: takes no pointer.
    NodeId::from_answer(unsafe {
        ffi::emit_material_pass(
            parent,
            shader_id,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            u0,
            u1,
            u2,
            u3,
            ping_pong_id,
            layer,
        )
    })
}

/// Draws a flat rectangle at depth `z`, turned about its centre by `tilt`
/// radians around x and y.
pub fn emit_mesh3d_quad(
    place: impl Into<Place>,
    rect: Rect,
    z: f32,
    tilt: [f32; 2],
    color: [f32; 4],
) -> Option<NodeId> {
    let Place { parent, layer } = place.into();
    let [r, g, b, a] = color;
    // SAFETY: takes no pointer.
    NodeId::from_answer(unsafe {
        ffi::emit_mesh3d_quad(
            parent,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            z,
            tilt[0],
            tilt[1],
            r,
            g,
            b,
            a,
            layer,
        )
    })
}

/// Where a body stands and how it is turned.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeshPose {
    /// The centre, in logical pixels.
    pub center: [f32; 3],
    /// Radians around x, then y, then z.
    pub rotation: [f32; 3],
}

/// One corner of a mesh, laid out as the host reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mesh3dVertex {
    /// `x` right, `y` down, `z` toward the viewer, in logical pixels around
    /// the centre of the mesh's [`MeshPose`].
    pub pos: [f32; 3],
    /// Of any length but 0.
    pub normal: [f32; 3],
    /// From 0 to 1.
    pub uv: [f32; 2],
    /// Packed as `0xRRGGBBAA`. The three corners of a triangle share theirs.
    pub color: u32,
}

/// How a mesh is placed and what it is made of, laid out as the host reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mesh3dDesc {
    /// Nothing is drawn outside, so it has to be large enough for the mesh
    /// however it is turned.
    pub bounds: Rect,
    pub pose: MeshPose,
    /// From 0 to 1, as are the next two.
    pub roughness: f32,
    pub metallic: f32,
    /// Scales the alpha of every colour.
    pub opacity: f32,
    /// [`MESH3D_CULL_BACK_FACES`] or 0.
    pub flags: u32,
}

impl Mesh3dDesc {
    /// An opaque, half rough closed body, whose back faces are left out.
    #[must_use]
    pub const fn new(bounds: Rect, pose: MeshPose) -> Self {
        Self {
            bounds,
            pose,
            roughness: 0.5,
            metallic: 0.0,
            opacity: 1.0,
            flags: MESH3D_CULL_BACK_FACES,
        }
    }

    /// The same mesh with this roughness and metallic share.
    #[must_use]
    pub const fn with_material(self, roughness: f32, metallic: f32) -> Self {
        Self {
            roughness,
            metallic,
            ..self
        }
    }

    #[must_use]
    pub const fn with_opacity(self, opacity: f32) -> Self {
        Self { opacity, ..self }
    }

    /// The same mesh with both sides of its triangles drawn, for sheets that
    /// can be seen from behind.
    #[must_use]
    pub const fn double_sided(self) -> Self {
        Self {
            flags: self.flags & !MESH3D_CULL_BACK_FACES,
            ..self
        }
    }
}

/// A light on a mesh, laid out as the host reads it. It stands in the output's
/// logical pixels, whatever group the mesh is drawn in.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mesh3dLight {
    /// [`MESH3D_LIGHT_DIRECTIONAL`] or [`MESH3D_LIGHT_POINT`].
    pub kind: u32,
    /// The way a directional light shines, or where a point light stands.
    pub vector: [f32; 3],
    /// Packed as `0xRRGGBBAA`.
    pub color: u32,
    /// From 0 to
    /// [`MAX_SANDBOX_MESH3D_LIGHT_INTENSITY`](crate::MAX_SANDBOX_MESH3D_LIGHT_INTENSITY).
    pub intensity: f32,
    /// How far a point light reaches; 0 is everywhere.
    pub radius: f32,
}

impl Mesh3dLight {
    #[must_use]
    pub const fn directional(direction: [f32; 3], color: u32, intensity: f32) -> Self {
        Self {
            kind: MESH3D_LIGHT_DIRECTIONAL,
            vector: direction,
            color,
            intensity,
            radius: 0.0, // theme-ratchet: content; a light's reach, not a corner radius.
        }
    }

    #[must_use]
    pub const fn point(position: [f32; 3], color: u32, intensity: f32, radius: f32) -> Self {
        Self {
            kind: MESH3D_LIGHT_POINT,
            vector: position,
            color,
            intensity,
            radius,
        }
    }
}

// The host reads these structs straight from the module's memory.
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<Mesh3dVertex>() == SANDBOX_MESH3D_VERTEX_BYTES);
    assert!(offset_of!(Mesh3dVertex, pos) == 0);
    assert!(offset_of!(Mesh3dVertex, normal) == 12);
    assert!(offset_of!(Mesh3dVertex, uv) == 24);
    assert!(offset_of!(Mesh3dVertex, color) == 32);
    assert!(size_of::<Mesh3dDesc>() == SANDBOX_MESH3D_DESCRIPTOR_BYTES);
    assert!(offset_of!(Mesh3dDesc, bounds) == 0);
    assert!(offset_of!(Mesh3dDesc, pose.center) == 16);
    assert!(offset_of!(Mesh3dDesc, pose.rotation) == 28);
    assert!(offset_of!(Mesh3dDesc, roughness) == 40);
    assert!(offset_of!(Mesh3dDesc, metallic) == 44);
    assert!(offset_of!(Mesh3dDesc, opacity) == 48);
    assert!(offset_of!(Mesh3dDesc, flags) == 52);
    assert!(size_of::<Mesh3dLight>() == SANDBOX_MESH3D_LIGHT_BYTES);
    assert!(offset_of!(Mesh3dLight, kind) == 0);
    assert!(offset_of!(Mesh3dLight, vector) == 4);
    assert!(offset_of!(Mesh3dLight, color) == 16);
    assert!(offset_of!(Mesh3dLight, intensity) == 20);
    assert!(offset_of!(Mesh3dLight, radius) == 24);
};

/// Draws a mesh of the module's own: `indices` names three `vertices` for each
/// triangle, and the cross product of a triangle's first two sides points out
/// of its front.
///
/// Each colour is drawn as a node of its own, in the order the colours first
/// appear in `indices`. Within a colour nearer triangles hide farther ones;
/// between colours the later one covers the earlier. A closed convex body with
/// its back faces left out therefore always looks right.
///
/// Answers the first node, or none when nothing of the mesh can be seen.
pub fn emit_mesh3d_buffers(
    place: impl Into<Place>,
    desc: &Mesh3dDesc,
    vertices: &[Mesh3dVertex],
    indices: &[u16],
    lights: &[Mesh3dLight],
) -> Result<Option<NodeId>, HostError> {
    // The host keeps the limits, after it has looked at the export and layer.
    let count = |length: usize| u32::try_from(length).map_err(|_| HostError::BudgetExceeded);
    let vertex_count = count(vertices.len())?;
    let index_count = count(indices.len())?;
    let light_count = count(lights.len())?;
    let Place { parent, layer } = place.into();
    // SAFETY: every pointer and length is a slice's or struct's own, and the
    // layouts are checked above.
    let answer = unsafe {
        ffi::emit_mesh3d_buffers(
            parent,
            layer,
            desc,
            vertices.as_ptr(),
            vertex_count,
            indices.as_ptr(),
            index_count,
            lights.as_ptr(),
            light_count,
        )
    };
    if answer < 0 {
        let code = i32::try_from(answer).unwrap_or(i32::MIN);
        return Err(HostError::from_code(code).unwrap_or(HostError::Unknown(code)));
    }
    Ok(NodeId::from_answer(answer))
}

/// Draws one line of text behind every window, its box's top left corner at
/// `[x, y]`, in a colour packed by [`rgba_u32`]. World modules only.
pub fn emit_background_text(
    text: &str,
    [x, y]: [f32; 2],
    font_px: f32,
    rgba: u32,
) -> Result<(), HostError> {
    let length = u32::try_from(text.len()).map_err(|_| HostError::InvalidInput)?;
    let layer = DecorationLayer::Background as i32;
    // SAFETY: pointer and length are the string's own.
    HostError::check(unsafe {
        ffi::host_emit_background_text(layer, x, y, font_px, rgba, text.as_ptr(), length)
    })?;
    Ok(())
}

/// The `[width, height]` [`emit_background_text`] would cover.
pub fn measure_background_text(text: &str, font_px: f32) -> Result<[f32; 2], HostError> {
    let length = u32::try_from(text.len()).map_err(|_| HostError::InvalidInput)?;
    let mut out = [0u8; 8];
    // SAFETY: pointer and length are the string's own, and the host writes
    // two `f32`, the array's size.
    HostError::check(unsafe {
        ffi::host_measure_background_text(text.as_ptr(), length, font_px, out.as_mut_ptr())
    })?;
    let [a, b, c, d, e, f, g, h] = out;
    Ok([
        f32::from_le_bytes([a, b, c, d]),
        f32::from_le_bytes([e, f, g, h]),
    ])
}

/// The length in bytes of one of the bundle's text files.
pub fn text_asset_len(asset_index: u32) -> Result<usize, HostError> {
    // SAFETY: takes no pointer.
    HostError::check(unsafe { ffi::host_text_asset_len(asset_index) })
}

/// Copies a text file's bytes from `offset` on into `out` and answers how many:
/// at most [`MAX_TEXT_ASSET_READ_BYTES`] a call, and 0 at the end.
pub fn read_text_asset(
    asset_index: u32,
    offset: usize,
    out: &mut [u8],
) -> Result<usize, HostError> {
    let offset = u32::try_from(offset).map_err(|_| HostError::OutOfRange)?;
    let length = out.len().min(MAX_TEXT_ASSET_READ_BYTES) as u32;
    // SAFETY: the host writes at most `length` bytes, which `out` has.
    HostError::check(unsafe {
        ffi::host_read_text_asset(asset_index, offset, out.as_mut_ptr(), length)
    })
}

/// Reads a whole text file into `out`, or answers
/// [`HostError::BudgetExceeded`] when it does not fit.
pub fn read_whole_text_asset(asset_index: u32, out: &mut [u8]) -> Result<&str, HostError> {
    let length = text_asset_len(asset_index)?;
    let out = out.get_mut(..length).ok_or(HostError::BudgetExceeded)?;
    let mut read = 0;
    while read < length {
        match read_text_asset(asset_index, read, &mut out[read..])? {
            0 => return Err(HostError::OutOfRange),
            more => read += more,
        }
    }
    core::str::from_utf8(out).map_err(|_| HostError::InvalidInput)
}
