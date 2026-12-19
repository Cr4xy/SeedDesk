//! Zero-I/O `"seeddesk_theme_v1"` WebAssembly host interface for Theme Bundles 2.0.
//!
//! Theme modules may read bounded frame inputs and emit visual-only scene
//! decorations (`Group`, `SdfBox`, `Image`, `MaterialPass`, `Mesh3D`).
//! Deliberately no host imports exist for `GlyphRun`, `ShownLine`,
//! `ControlAnchorNode`, `ExternalSurface`, `BackdropBlur`, filesystem,
//! network, clocks, or OS syscalls.

use anyhow::Context;
use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, ImageSampling, LightSource, MaterialInput, MaterialRef, NodeId,
    NodeKind, RectF, ResourceId, SceneNode, ShaderId, TileCacheHint, Transform3D, Vertex3D,
};

use crate::sandbox::anti_spoof::SandboxPlanePolicy;
use crate::wgsl::ShaderCostReport;

/// The only WebAssembly import module namespace exposed to theme modules.
pub const HOST_MODULE_NAME: &str = "seeddesk_theme_v1";

pub const DEFAULT_FRAME_FUEL: u64 =
    seeddesk_appearance::appearance::theme::bundle::DEFAULT_WASM_FUEL_PER_FRAME;

pub const MAX_FRAME_FUEL: u64 =
    seeddesk_appearance::appearance::theme::bundle::MAX_WASM_FUEL_PER_FRAME;

/// Maximum number of decoration nodes a theme module may emit in a single frame.
pub const MAX_SANDBOX_NODES: usize = 1024;

/// The most material passes a theme module may draw in one frame.
pub const MAX_SANDBOX_MATERIAL_PASSES: usize = 8;

/// Per-frame overdraw cap in output-pixel multiples: summed on-screen area
/// (each material pass weighted by [`SandboxMaterial::fill_weight`]) cannot exceed this many
/// outputs.
pub const SANDBOX_FRAME_FILL_OUTPUTS: u64 = 6;

/// Dedicated high [`NodeId`] range reserved exclusively for sandbox decorations,
/// strictly disjoint from host and application client node IDs.
pub const SANDBOX_NODE_ID_BASE: u64 = 0x7000_0000_0000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecorationLayer {
    /// Drawn strictly behind host and application surfaces.
    Background = 0,
    WindowChromeDecoration = 1,
    AmbientForeground = 2,
}

impl DecorationLayer {
    /// Every decoration layer in ascending paint order.
    pub const ALL: [Self; 3] = [
        Self::Background,
        Self::WindowChromeDecoration,
        Self::AmbientForeground,
    ];

    pub fn from_i32(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Background),
            1 => Some(Self::WindowChromeDecoration),
            2 => Some(Self::AmbientForeground),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SandboxFrameInput {
    pub time_ms: f64,
    pub dt_ms: f32,
    pub frame_seq: u64,
    pub pointer_pos: [f32; 2],
    pub pointer_vel: [f32; 2],
    pub viewport_size: [f32; 2],
    pub scale_factor: f32,
    pub accessibility: crate::AccessibilityOverrides,
    pub plane_policy: SandboxPlanePolicy,
}

impl Default for SandboxFrameInput {
    fn default() -> Self {
        Self {
            time_ms: 0.0,
            dt_ms: 0.0,
            frame_seq: 0,
            pointer_pos: [0.0, 0.0],
            pointer_vel: [0.0, 0.0],
            viewport_size: [1920.0, 1080.0],
            scale_factor: 1.0,
            accessibility: crate::AccessibilityOverrides::default(),
            plane_policy: SandboxPlanePolicy::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxMaterial {
    pub shader_id: ShaderId,
    /// The one simulation this material may step; a pass naming any other
    /// is refused.
    pub ping_pong_id: Option<u64>,
    /// What the bundle declares the material costs per pixel. The bundle's
    /// author writes it, so it only ever raises [`Self::fill_weight`].
    pub quality_cost: u16,
    pub measured_cost: ShaderCostReport,
}

impl SandboxMaterial {
    /// Plain-fill weight per pixel counted against [`SANDBOX_FRAME_FILL_OUTPUTS`] (at least 1).
    pub fn fill_weight(&self) -> u16 {
        self.quality_cost
            .max(measured_quality_cost(&self.measured_cost))
            .max(1)
    }
}

/// Static [`ShaderCostReport::cost_score`] points per plain fill; equals the max score
/// of a [`crate::wgsl::ShaderQualityClass::Low`] shader (solid fill or simple gradient).
pub const COST_SCORE_PER_FILL: u32 = 128;

/// Measured per-pixel fill weight (`cost_score` / [`COST_SCORE_PER_FILL`] rounded up, min 1).
/// `ShaderPolicy::theme_material` caps `cost_score` at 2,864 (2,048 ALU, 32 texture samples,
/// depth-3 loops) = 23 fills.
pub fn measured_quality_cost(cost: &ShaderCostReport) -> u16 {
    let fills = cost.cost_score.div_ceil(COST_SCORE_PER_FILL).max(1);
    u16::try_from(fills).unwrap_or(u16::MAX)
}

#[derive(Clone, Debug)]
pub struct EmittedDecoration {
    pub layer: DecorationLayer,
    pub parent_id: Option<NodeId>,
    pub node: SceneNode,
}

pub(crate) struct SandboxHostState {
    limits: wasmi::StoreLimits,
    allowed_layers: Vec<DecorationLayer>,
    allowed_materials: Vec<SandboxMaterial>,
    allowed_resource_ids: Vec<ResourceId>,
    input: SandboxFrameInput,
    emitted: Vec<EmittedDecoration>,
    next_node_seq: u64,
    in_frame: bool,
}

impl SandboxHostState {
    pub(crate) fn new(
        limits: wasmi::StoreLimits,
        allowed_layers: Vec<DecorationLayer>,
        allowed_materials: Vec<SandboxMaterial>,
        allowed_resource_ids: Vec<ResourceId>,
    ) -> Self {
        Self {
            limits,
            allowed_layers,
            allowed_materials,
            allowed_resource_ids,
            input: SandboxFrameInput::default(),
            emitted: Vec::new(),
            next_node_seq: 0,
            in_frame: false,
        }
    }

    pub(crate) fn limits_mut(&mut self) -> &mut wasmi::StoreLimits {
        &mut self.limits
    }

    pub(crate) fn begin_frame(&mut self, input: SandboxFrameInput) {
        self.input = input;
        self.emitted.clear();
        self.next_node_seq = 0;
        self.in_frame = true;
    }

    pub(crate) fn finish_frame(&mut self) -> Vec<EmittedDecoration> {
        self.in_frame = false;
        std::mem::take(&mut self.emitted)
    }

    fn parse_allowed_layer(&self, raw: i32) -> Option<DecorationLayer> {
        let layer = DecorationLayer::from_i32(raw)?;
        if self.allowed_layers.contains(&layer) {
            Some(layer)
        } else {
            None
        }
    }

    fn resolve_parent(&self, parent_id: i64, layer: DecorationLayer) -> Option<Option<NodeId>> {
        if parent_id == 0 {
            return Some(None);
        }
        if parent_id < 0 {
            return None;
        }
        let target = NodeId(parent_id as u64);
        if target.0 < SANDBOX_NODE_ID_BASE {
            return None;
        }
        let parent = self.emitted.iter().find(|dec| dec.node.id == target)?;
        if parent.layer != layer || !matches!(parent.node.kind, NodeKind::Group { .. }) {
            return None;
        }
        Some(Some(target))
    }

    fn alloc_id(&mut self) -> Option<NodeId> {
        if !self.in_frame || self.emitted.len() >= MAX_SANDBOX_NODES {
            return None;
        }
        let seq = self.next_node_seq;
        self.next_node_seq = self.next_node_seq.checked_add(1)?;
        let raw = SANDBOX_NODE_ID_BASE.checked_add(seq)?;
        if raw > i64::MAX as u64 {
            return None;
        }
        Some(NodeId(raw))
    }

    fn push_decoration(
        &mut self,
        layer: DecorationLayer,
        parent_id: Option<NodeId>,
        node: SceneNode,
    ) -> i64 {
        let id = node.id;
        if let Some(pid) = parent_id {
            if let Some(parent) = self.emitted.iter_mut().find(|dec| dec.node.id == pid) {
                if let NodeKind::Group { children, .. } = &mut parent.node.kind {
                    children.push(id);
                }
            }
        }
        self.emitted.push(EmittedDecoration {
            layer,
            parent_id,
            node,
        });
        id.0 as i64
    }

    fn emit_group(&mut self, tx: f32, ty: f32, tz: f32, opacity: f32, layer_raw: i32) -> i64 {
        if !all_finite(&[tx, ty, tz, opacity]) {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        let node = SceneNode::new(
            id,
            NodeKind::Group {
                transform: Transform3D::translation(tx, ty, tz),
                clip: None,
                opacity: opacity.clamp(0.0, 1.0),
                tile_cache: TileCacheHint::Dynamic,
                children: Vec::new(),
            },
        );
        self.push_decoration(layer, None, node)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_sdf_box(
        &mut self,
        parent_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if !all_finite(&[x, y, w, h, radius, r, g, b, a]) || w < 0.0 || h < 0.0 || radius < 0.0 {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        let corner = if radius == 0.0 {
            CornerSpec::Square
        } else {
            CornerSpec::Radius(radius)
        };
        let node = SceneNode::new(
            id,
            NodeKind::SdfBox {
                bounds: RectF::new(x, y, w, h),
                corners: [corner; 4],
                fill: BoxFill::Solid(clamped_color(r, g, b, a)),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        self.push_decoration(layer, parent, node)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_image_asset(
        &mut self,
        parent_id: i64,
        resource_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if resource_id < 0 || !all_finite(&[x, y, w, h, r, g, b, a]) || w < 0.0 || h < 0.0 {
            return 0;
        }
        // Only the bundle's own pictures: a bundle with none may name none.
        let res_id = ResourceId(resource_id as u64);
        if !self.allowed_resource_ids.contains(&res_id) {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        let node = SceneNode::new(
            id,
            NodeKind::Image {
                bounds: RectF::new(x, y, w, h),
                // Empty source_rect selects the full image region on every tier.
                source_rect: RectF::EMPTY,
                resource_id: res_id,
                tint: clamped_color(r, g, b, a),
                sampling: ImageSampling::default(),
            },
        );
        self.push_decoration(layer, parent, node)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_material_pass(
        &mut self,
        parent_id: i64,
        shader_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        u0: f32,
        u1: f32,
        u2: f32,
        u3: f32,
        ping_pong_id: i64,
        layer_raw: i32,
    ) -> i64 {
        if shader_id < 0 || !all_finite(&[x, y, w, h, u0, u1, u2, u3]) || w < 0.0 || h < 0.0 {
            return 0;
        }
        // Only the bundle's own materials, each stepping only its own
        // simulation: a bundle with none may draw none.
        let sid = ShaderId(shader_id as u64);
        let Some(material) = self
            .allowed_materials
            .iter()
            .find(|material| material.shader_id == sid)
            .copied()
        else {
            return 0;
        };
        let ping_pong = match ping_pong_id {
            0 => None,
            id if id > 0 && material.ping_pong_id == Some(id as u64) => Some(id as u64),
            _ => return 0,
        };
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };
        let inputs = ping_pong.map_or_else(Vec::new, |pid| vec![MaterialInput::PingPong(pid)]);
        let mut uniforms = [0.0f32; 16];
        uniforms[0] = u0;
        uniforms[1] = u1;
        uniforms[2] = u2;
        uniforms[3] = u3;
        let node = SceneNode::new(
            id,
            NodeKind::MaterialPass {
                bounds: RectF::new(x, y, w, h),
                shader_id: sid,
                uniforms,
                inputs,
                ping_pong_id: ping_pong,
                quality_cost: material.fill_weight(),
            },
        );
        self.push_decoration(layer, parent, node)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_mesh3d_quad(
        &mut self,
        parent_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        z: f32,
        tilt_x: f32,
        tilt_y: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if !all_finite(&[x, y, w, h, z, tilt_x, tilt_y, r, g, b, a]) || w < 0.0 || h < 0.0 {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };

        let hw = w * 0.5;
        let hh = h * 0.5;
        let cx = x + hw;
        let cy = y + hh;
        let rot = Transform3D::rotation_y(tilt_y).then(Transform3D::rotation_x(tilt_x));
        let raw_normal = rot.transform_point(0.0, 0.0, 1.0);
        let n_len = (raw_normal[0] * raw_normal[0]
            + raw_normal[1] * raw_normal[1]
            + raw_normal[2] * raw_normal[2])
            .sqrt();
        let normal = if n_len.is_finite() && n_len > 1e-6 {
            [
                raw_normal[0] / n_len,
                raw_normal[1] / n_len,
                raw_normal[2] / n_len,
            ]
        } else {
            [0.0, 0.0, 1.0]
        };

        let local_corners = [
            ([-hw, -hh, 0.0], [0.0, 0.0]),
            ([hw, -hh, 0.0], [1.0, 0.0]),
            ([hw, hh, 0.0], [1.0, 1.0]),
            ([-hw, hh, 0.0], [0.0, 1.0]),
        ];

        let mut vertices = Vec::with_capacity(4);
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for (offset, uv) in local_corners {
            let rotated = rot.transform_point(offset[0], offset[1], offset[2]);
            let pos = [cx + rotated[0], cy + rotated[1], z + rotated[2]];
            if !all_finite(&pos) {
                return 0;
            }
            min_x = min_x.min(pos[0]);
            max_x = max_x.max(pos[0]);
            min_y = min_y.min(pos[1]);
            max_y = max_y.max(pos[1]);
            vertices.push(Vertex3D { pos, normal, uv });
        }

        let bounds = RectF::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
        if !bounds.is_valid() {
            return 0;
        }

        let node = SceneNode::new(
            id,
            NodeKind::Mesh3D {
                bounds,
                vertices,
                indices: vec![0, 1, 2, 0, 2, 3],
                material: MaterialRef::solid(clamped_color(r, g, b, a)),
                lights: Vec::new(),
            },
        );
        self.push_decoration(layer, parent, node)
    }

    /// Emits a 3D faceted cathedral crystal octahedron centered at `(cx, cy, z)`
    /// with half-extents `(rx, ry)` and full 3D rotation `(rot_x, rot_y, rot_z)`.
    /// Only front-facing facets are emitted so translucent glass crystals draw
    /// cleanly without self-overdraw, shaded by a cathedral zenith directional
    /// light and a pointer-tracking specular point light using the sandbox's own
    /// (privacy-filtered) pointer input.
    #[allow(clippy::too_many_arguments)]
    fn emit_mesh3d_crystal(
        &mut self,
        parent_id: i64,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        z: f32,
        rot_x: f32,
        rot_y: f32,
        rot_z: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if !all_finite(&[cx, cy, rx, ry, z, rot_x, rot_y, rot_z, r, g, b, a])
            || rx <= 0.0
            || ry <= 0.0
        {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };

        let rz = rx.min(ry) * 0.78;
        let local_pts = [
            [0.0, -ry, 0.0], // 0: top spire
            [0.0, ry, 0.0],  // 1: bottom spire
            [rx, 0.0, 0.0],  // 2: right belt
            [-rx, 0.0, 0.0], // 3: left belt
            [0.0, 0.0, rz],  // 4: front belt
            [0.0, 0.0, -rz], // 5: back belt
        ];
        let rot = Transform3D::rotation_z(rot_z)
            .then(Transform3D::rotation_y(rot_y))
            .then(Transform3D::rotation_x(rot_x));
        let mut rotated = [[0.0f32; 3]; 6];
        for (dst, src) in rotated.iter_mut().zip(local_pts) {
            let p = rot.transform_point(src[0], src[1], src[2]);
            if !all_finite(&p) {
                return 0;
            }
            *dst = p;
        }

        const FACES: [[usize; 3]; 8] = [
            [0, 4, 2],
            [0, 2, 5],
            [0, 5, 3],
            [0, 3, 4],
            [1, 2, 4],
            [1, 5, 2],
            [1, 3, 5],
            [1, 4, 3],
        ];
        const FACE_UVS: [[f32; 2]; 3] = [[0.5, 0.0], [0.0, 1.0], [1.0, 1.0]];

        let mut vertices = Vec::with_capacity(18);
        let mut indices = Vec::with_capacity(18);
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for [i0, i1, i2] in FACES {
            let p0 = rotated[i0];
            let p1 = rotated[i1];
            let p2 = rotated[i2];
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let mut n = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let centroid = [
                (p0[0] + p1[0] + p2[0]) / 3.0,
                (p0[1] + p1[1] + p2[1]) / 3.0,
                (p0[2] + p1[2] + p2[2]) / 3.0,
            ];
            if n[0] * centroid[0] + n[1] * centroid[1] + n[2] * centroid[2] < 0.0 {
                n = [-n[0], -n[1], -n[2]];
            }
            let n_len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if !n_len.is_finite() || n_len <= 1e-6 {
                continue;
            }
            let normal = [n[0] / n_len, n[1] / n_len, n[2] / n_len];
            // Emit only front-facing facets (camera looks from +z toward 0).
            if normal[2] <= 0.01 {
                continue;
            }
            let base = vertices.len() as u32;
            for (pt, uv) in [p0, p1, p2].into_iter().zip(FACE_UVS) {
                let pos = [cx + pt[0], cy + pt[1], z + pt[2]];
                if !all_finite(&pos) {
                    return 0;
                }
                min_x = min_x.min(pos[0]);
                max_x = max_x.max(pos[0]);
                min_y = min_y.min(pos[1]);
                max_y = max_y.max(pos[1]);
                vertices.push(Vertex3D { pos, normal, uv });
            }
            indices.extend_from_slice(&[base, base + 1, base + 2]);
        }

        if vertices.is_empty() {
            return 0;
        }
        let bounds = RectF::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
        if !bounds.is_valid() {
            return 0;
        }

        let px = finite_or_zero(self.input.pointer_pos[0]);
        let py = finite_or_zero(self.input.pointer_pos[1]);
        let node = SceneNode::new(
            id,
            NodeKind::Mesh3D {
                bounds,
                vertices,
                indices,
                material: MaterialRef {
                    shader_id: None,
                    base_color: clamped_color(r, g, b, a),
                    roughness: 0.16,
                    metallic: 0.36,
                    albedo_texture: None,
                    normal_texture: None,
                },
                lights: vec![
                    LightSource::Directional {
                        direction: [0.32, 0.52, -0.79],
                        color: ColorRgba([1.0, 0.94, 0.80, 1.0]),
                        intensity: 1.15,
                    },
                    LightSource::Point {
                        position: [px, py, 220.0],
                        color: ColorRgba([0.92, 0.97, 1.0, 1.0]),
                        intensity: 1.55,
                        radius: 680.0, // theme-ratchet: content; 3D point-light reach, not a corner radius.
                    },
                ],
            },
        );
        self.push_decoration(layer, parent, node)
    }

    /// Emits a 3D interlocking Gothic cathedral astrolabe (bevelled 12-segment
    /// ecliptic ring with four cardinal finial diamonds plus a tilted inner
    /// meridian ring) as a single depth-buffered metallic-gold `Mesh3D` node.
    #[allow(clippy::too_many_arguments)]
    fn emit_mesh3d_astrolabe(
        &mut self,
        parent_id: i64,
        cx: f32,
        cy: f32,
        outer_r: f32,
        band: f32,
        z: f32,
        rot_x: f32,
        rot_y: f32,
        rot_z: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if !all_finite(&[cx, cy, outer_r, band, z, rot_x, rot_y, rot_z, r, g, b, a])
            || outer_r <= 2.0
            || band <= 0.5
            || band >= outer_r * 0.85
        {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };

        let rot = Transform3D::rotation_z(rot_z)
            .then(Transform3D::rotation_y(rot_y))
            .then(Transform3D::rotation_x(rot_x));
        let mut vertices = Vec::with_capacity(288);
        let mut indices = Vec::with_capacity(288);
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        let mut push_facet = |p0: [f32; 3], p1: [f32; 3], p2: [f32; 3], ref_center: [f32; 3]| {
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let mut n = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let centroid = [
                (p0[0] + p1[0] + p2[0]) / 3.0,
                (p0[1] + p1[1] + p2[1]) / 3.0,
                (p0[2] + p1[2] + p2[2]) / 3.0,
            ];
            let out_dir = [
                centroid[0] - ref_center[0],
                centroid[1] - ref_center[1],
                centroid[2] - ref_center[2],
            ];
            if n[0] * out_dir[0] + n[1] * out_dir[1] + n[2] * out_dir[2] < 0.0 {
                n = [-n[0], -n[1], -n[2]];
            }
            let n_len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if !n_len.is_finite() || n_len <= 1e-6 {
                return;
            }
            let normal = [n[0] / n_len, n[1] / n_len, n[2] / n_len];
            // Emit only front-facing facets (camera looks from +z toward 0).
            if normal[2] <= 0.01 {
                return;
            }
            const FACE_UVS: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]];
            let base = vertices.len() as u32;
            for (pt, uv) in [p0, p1, p2].into_iter().zip(FACE_UVS) {
                let pos = [cx + pt[0], cy + pt[1], z + pt[2]];
                if !all_finite(&pos) {
                    return;
                }
                min_x = min_x.min(pos[0]);
                max_x = max_x.max(pos[0]);
                min_y = min_y.min(pos[1]);
                max_y = max_y.max(pos[1]);
                vertices.push(Vertex3D { pos, normal, uv });
            }
            indices.extend_from_slice(&[base, base + 1, base + 2]);
        };

        let mut emit_ring = |r_out: f32, r_band: f32, ring_xform: Transform3D| -> bool {
            const SEGMENTS: usize = 12;
            let r_in = (r_out - r_band).max(r_out * 0.25);
            let r_mid = (r_out + r_in) * 0.5;
            let half_z = (r_band * 0.62).max(1.8);
            // Cross-section profile around each segment: outer, front ridge, inner, back ridge.
            let mut ring_pts = [[[0.0f32; 3]; 4]; SEGMENTS];
            for (i, slot) in ring_pts.iter_mut().enumerate() {
                let theta = (i as f32) * std::f32::consts::TAU / (SEGMENTS as f32);
                let (st, ct) = theta.sin_cos();
                let profile = [
                    [r_out * ct, r_out * st, 0.0],
                    [r_mid * ct, r_mid * st, half_z],
                    [r_in * ct, r_in * st, 0.0],
                    [r_mid * ct, r_mid * st, -half_z],
                ];
                for (dst, src) in slot.iter_mut().zip(profile) {
                    let p = ring_xform.transform_point(src[0], src[1], src[2]);
                    if !all_finite(&p) {
                        return false;
                    }
                    *dst = p;
                }
            }
            for i in 0..SEGMENTS {
                let j = (i + 1) % SEGMENTS;
                let theta_mid = ((i as f32) + 0.5) * std::f32::consts::TAU / (SEGMENTS as f32);
                let (sm, cm) = theta_mid.sin_cos();
                let tube_mid = ring_xform.transform_point(r_mid * cm, r_mid * sm, 0.0);
                if !all_finite(&tube_mid) {
                    return false;
                }
                for s in 0..4 {
                    let sn = (s + 1) % 4;
                    let a0 = ring_pts[i][s];
                    let a1 = ring_pts[j][s];
                    let b1 = ring_pts[j][sn];
                    let b0 = ring_pts[i][sn];
                    push_facet(a0, a1, b1, tube_mid);
                    push_facet(a0, b1, b0, tube_mid);
                }
            }
            true
        };

        // 1. Primary ecliptic ring.
        if !emit_ring(outer_r, band, rot) {
            return 0;
        }
        // 2. Interlocking inner meridian armillary ring tilted 58 deg across the ecliptic.
        let meridian_xform = rot.then(Transform3D::rotation_x(1.012));
        if !emit_ring(outer_r * 0.84, band * 0.76, meridian_xform) {
            return 0;
        }
        // 3. Four Gothic cardinal finial diamonds on the outer ecliptic rim.
        let finial_tip_r = outer_r + band * 1.48;
        let finial_base_r = outer_r - band * 0.20;
        let finial_half_w = band * 0.72;
        let finial_half_z = (band * 0.65).max(1.8);
        for k in 0..4 {
            let theta = (k as f32) * std::f32::consts::FRAC_PI_2;
            let (st, ct) = theta.sin_cos();
            let (tx, ty) = (-st, ct);
            let local = [
                [finial_tip_r * ct, finial_tip_r * st, 0.0], // 0: outer spire
                [
                    finial_base_r * ct + finial_half_w * tx,
                    finial_base_r * st + finial_half_w * ty,
                    0.0,
                ], // 1: +tangent shoulder
                [
                    finial_base_r * ct - finial_half_w * tx,
                    finial_base_r * st - finial_half_w * ty,
                    0.0,
                ], // 2: -tangent shoulder
                [
                    (finial_base_r + band * 0.45) * ct,
                    (finial_base_r + band * 0.45) * st,
                    finial_half_z,
                ], // 3: front crest
                [
                    (finial_base_r + band * 0.45) * ct,
                    (finial_base_r + band * 0.45) * st,
                    -finial_half_z,
                ], // 4: back crest
            ];
            let mut pts = [[0.0f32; 3]; 5];
            for (dst, src) in pts.iter_mut().zip(local) {
                let p = rot.transform_point(src[0], src[1], src[2]);
                if !all_finite(&p) {
                    return 0;
                }
                *dst = p;
            }
            let finial_mid = rot.transform_point(
                (finial_base_r + band * 0.40) * ct,
                (finial_base_r + band * 0.40) * st,
                0.0,
            );
            if !all_finite(&finial_mid) {
                return 0;
            }
            for [i0, i1, i2] in [[0, 3, 1], [0, 2, 3], [0, 1, 4], [0, 4, 2]] {
                push_facet(pts[i0], pts[i1], pts[i2], finial_mid);
            }
        }

        if vertices.is_empty() {
            return 0;
        }
        let bounds = RectF::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
        if !bounds.is_valid() {
            return 0;
        }

        let px = finite_or_zero(self.input.pointer_pos[0]);
        let py = finite_or_zero(self.input.pointer_pos[1]);
        let node = SceneNode::new(
            id,
            NodeKind::Mesh3D {
                bounds,
                vertices,
                indices,
                material: MaterialRef {
                    shader_id: None,
                    base_color: clamped_color(r, g, b, a),
                    roughness: 0.14,
                    metallic: 0.86,
                    albedo_texture: None,
                    normal_texture: None,
                },
                lights: vec![
                    LightSource::Directional {
                        direction: [0.34, 0.48, -0.81],
                        color: ColorRgba([1.0, 0.94, 0.78, 1.0]),
                        intensity: 1.35,
                    },
                    LightSource::Point {
                        position: [px, py, 220.0],
                        color: ColorRgba([1.0, 0.95, 0.84, 1.0]),
                        intensity: 1.75,
                        radius: 680.0, // theme-ratchet: content; 3D point-light reach, not a corner radius.
                    },
                ],
            },
        );
        self.push_decoration(layer, parent, node)
    }

    /// Emits a pierced open-tracery 3D 8-spoke Gothic cathedral rose-window
    /// medallion: bevelled octagonal outer ring, eight radiating mullion
    /// spokes with gothic rim finials, and a raised central diamond oculus boss.
    #[allow(clippy::too_many_arguments)]
    fn emit_mesh3d_rosette(
        &mut self,
        parent_id: i64,
        cx: f32,
        cy: f32,
        outer_r: f32,
        thickness: f32,
        z: f32,
        rot_x: f32,
        rot_y: f32,
        rot_z: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        layer_raw: i32,
    ) -> i64 {
        if !all_finite(&[
            cx, cy, outer_r, thickness, z, rot_x, rot_y, rot_z, r, g, b, a,
        ]) || outer_r <= 4.0
            || thickness <= 0.5
            || thickness > outer_r * 0.75
        {
            return 0;
        }
        let Some(layer) = self.parse_allowed_layer(layer_raw) else {
            return 0;
        };
        let Some(parent) = self.resolve_parent(parent_id, layer) else {
            return 0;
        };
        let Some(id) = self.alloc_id() else {
            return 0;
        };

        const SPOKES: usize = 8;
        let band = (outer_r * 0.16).max(2.4);
        let r_in = outer_r - band;
        let r_mid = (outer_r + r_in) * 0.5;
        let r_boss = outer_r * 0.30;
        let half_z = (thickness * 0.55).max(1.8);
        let boss_z = thickness * 1.15;
        let spoke_w = (outer_r * 0.065).max(1.2);
        let rot = Transform3D::rotation_z(rot_z)
            .then(Transform3D::rotation_y(rot_y))
            .then(Transform3D::rotation_x(rot_x));

        let mut vertices = Vec::with_capacity(240);
        let mut indices = Vec::with_capacity(240);
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        let mut push_facet = |p0: [f32; 3], p1: [f32; 3], p2: [f32; 3], ref_center: [f32; 3]| {
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let mut n = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let centroid = [
                (p0[0] + p1[0] + p2[0]) / 3.0,
                (p0[1] + p1[1] + p2[1]) / 3.0,
                (p0[2] + p1[2] + p2[2]) / 3.0,
            ];
            let out_dir = [
                centroid[0] - ref_center[0],
                centroid[1] - ref_center[1],
                centroid[2] - ref_center[2],
            ];
            if n[0] * out_dir[0] + n[1] * out_dir[1] + n[2] * out_dir[2] < 0.0 {
                n = [-n[0], -n[1], -n[2]];
            }
            let n_len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if !n_len.is_finite() || n_len <= 1e-6 {
                return;
            }
            let normal = [n[0] / n_len, n[1] / n_len, n[2] / n_len];
            if normal[2] <= 0.01 {
                return;
            }
            const FACE_UVS: [[f32; 2]; 3] = [[0.5, 0.5], [0.0, 1.0], [1.0, 1.0]];
            let base = vertices.len() as u32;
            for (pt, uv) in [p0, p1, p2].into_iter().zip(FACE_UVS) {
                let pos = [cx + pt[0], cy + pt[1], z + pt[2]];
                if !all_finite(&pos) {
                    return;
                }
                min_x = min_x.min(pos[0]);
                max_x = max_x.max(pos[0]);
                min_y = min_y.min(pos[1]);
                max_y = max_y.max(pos[1]);
                vertices.push(Vertex3D { pos, normal, uv });
            }
            indices.extend_from_slice(&[base, base + 1, base + 2]);
        };

        let xform = |p: [f32; 3]| -> Option<[f32; 3]> {
            let out = rot.transform_point(p[0], p[1], p[2]);
            all_finite(&out).then_some(out)
        };

        // 1. Bevelled 8-segment outer Gothic rose-window ring (pierced center).
        let mut ring_pts = [[[0.0f32; 3]; 4]; SPOKES];
        for (i, slot) in ring_pts.iter_mut().enumerate() {
            let theta = (i as f32) * std::f32::consts::TAU / (SPOKES as f32);
            let (st, ct) = theta.sin_cos();
            let profile = [
                [outer_r * ct, outer_r * st, 0.0],
                [r_mid * ct, r_mid * st, half_z],
                [r_in * ct, r_in * st, 0.0],
                [r_mid * ct, r_mid * st, -half_z],
            ];
            for (dst, src) in slot.iter_mut().zip(profile) {
                let Some(p) = xform(src) else {
                    return 0;
                };
                *dst = p;
            }
        }
        for i in 0..SPOKES {
            let j = (i + 1) % SPOKES;
            let theta_mid = ((i as f32) + 0.5) * std::f32::consts::TAU / (SPOKES as f32);
            let (sm, cm) = theta_mid.sin_cos();
            let Some(tube_mid) = xform([r_mid * cm, r_mid * sm, 0.0]) else {
                return 0;
            };
            for s in 0..4 {
                let sn = (s + 1) % 4;
                push_facet(ring_pts[i][s], ring_pts[j][s], ring_pts[j][sn], tube_mid);
                push_facet(ring_pts[i][s], ring_pts[j][sn], ring_pts[i][sn], tube_mid);
            }
        }

        // 2. Raised central 8-faceted diamond oculus boss (front & back).
        let Some(boss_f) = xform([0.0, 0.0, boss_z]) else {
            return 0;
        };
        let Some(boss_b) = xform([0.0, 0.0, -boss_z]) else {
            return 0;
        };
        let mut boss_ring = [[0.0f32; 3]; SPOKES];
        for (i, slot) in boss_ring.iter_mut().enumerate() {
            let theta = (i as f32) * std::f32::consts::TAU / (SPOKES as f32);
            let (st, ct) = theta.sin_cos();
            let Some(p) = xform([r_boss * ct, r_boss * st, 0.0]) else {
                return 0;
            };
            *slot = p;
        }
        for i in 0..SPOKES {
            let j = (i + 1) % SPOKES;
            push_facet(boss_f, boss_ring[i], boss_ring[j], [0.0, 0.0, 0.0]);
            push_facet(boss_b, boss_ring[j], boss_ring[i], [0.0, 0.0, 0.0]);
        }

        // 3. Eight open-tracery bevelled mullion spokes + outward Gothic crown finials.
        let spoke_r0 = r_boss * 0.85;
        let spoke_r1 = r_in + band * 0.25;
        let spoke_rm = (spoke_r0 + spoke_r1) * 0.5;
        let finial_tip = outer_r + band * 1.25;
        let finial_base = outer_r - band * 0.15;
        let finial_w = band * 0.65;
        for i in 0..SPOKES {
            let theta = (i as f32) * std::f32::consts::TAU / (SPOKES as f32);
            let (st, ct) = theta.sin_cos();
            let (tx, ty) = (-st, ct);
            // Mullion spoke diamond prism from boss to outer ring.
            let Some(s0) = xform([spoke_r0 * ct, spoke_r0 * st, 0.0]) else {
                return 0;
            };
            let Some(s1) = xform([spoke_r1 * ct, spoke_r1 * st, 0.0]) else {
                return 0;
            };
            let Some(sl) = xform([
                spoke_rm * ct + spoke_w * tx,
                spoke_rm * st + spoke_w * ty,
                0.0,
            ]) else {
                return 0;
            };
            let Some(sr) = xform([
                spoke_rm * ct - spoke_w * tx,
                spoke_rm * st - spoke_w * ty,
                0.0,
            ]) else {
                return 0;
            };
            let Some(sf) = xform([spoke_rm * ct, spoke_rm * st, half_z * 0.85]) else {
                return 0;
            };
            let Some(sb) = xform([spoke_rm * ct, spoke_rm * st, -half_z * 0.85]) else {
                return 0;
            };
            let Some(smid) = xform([spoke_rm * ct, spoke_rm * st, 0.0]) else {
                return 0;
            };
            for (p0, p1, p2) in [
                (sf, s0, sl),
                (sf, sl, s1),
                (sf, s1, sr),
                (sf, sr, s0),
                (sb, sl, s0),
                (sb, s1, sl),
                (sb, sr, s1),
                (sb, s0, sr),
            ] {
                push_facet(p0, p1, p2, smid);
            }
            // Outward Gothic finial spike on each cardinal/intercardinal spoke.
            let Some(ftip) = xform([finial_tip * ct, finial_tip * st, 0.0]) else {
                return 0;
            };
            let Some(fl) = xform([
                finial_base * ct + finial_w * tx,
                finial_base * st + finial_w * ty,
                0.0,
            ]) else {
                return 0;
            };
            let Some(fr) = xform([
                finial_base * ct - finial_w * tx,
                finial_base * st - finial_w * ty,
                0.0,
            ]) else {
                return 0;
            };
            let Some(ff) = xform([
                (finial_base + band * 0.35) * ct,
                (finial_base + band * 0.35) * st,
                half_z,
            ]) else {
                return 0;
            };
            let Some(fb) = xform([
                (finial_base + band * 0.35) * ct,
                (finial_base + band * 0.35) * st,
                -half_z,
            ]) else {
                return 0;
            };
            let Some(fmid) = xform([
                (finial_base + band * 0.30) * ct,
                (finial_base + band * 0.30) * st,
                0.0,
            ]) else {
                return 0;
            };
            for (p0, p1, p2) in [
                (ftip, ff, fl),
                (ftip, fr, ff),
                (ftip, fl, fb),
                (ftip, fb, fr),
            ] {
                push_facet(p0, p1, p2, fmid);
            }
        }

        if vertices.is_empty() {
            return 0;
        }
        let bounds = RectF::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
        if !bounds.is_valid() {
            return 0;
        }

        let px = finite_or_zero(self.input.pointer_pos[0]);
        let py = finite_or_zero(self.input.pointer_pos[1]);
        let node = SceneNode::new(
            id,
            NodeKind::Mesh3D {
                bounds,
                vertices,
                indices,
                material: MaterialRef {
                    shader_id: None,
                    base_color: clamped_color(r, g, b, a),
                    roughness: 0.15,
                    metallic: 0.64,
                    albedo_texture: None,
                    normal_texture: None,
                },
                lights: vec![
                    LightSource::Directional {
                        direction: [0.28, 0.54, -0.79],
                        color: ColorRgba([1.0, 0.95, 0.80, 1.0]),
                        intensity: 1.30,
                    },
                    LightSource::Point {
                        position: [px, py, 220.0],
                        color: ColorRgba([0.96, 0.98, 1.0, 1.0]),
                        intensity: 1.70,
                        radius: 680.0, // theme-ratchet: content; 3D point-light reach, not a corner radius.
                    },
                ],
            },
        );
        self.push_decoration(layer, parent, node)
    }
}

/// Registers every zero-I/O host import in [`HOST_MODULE_NAME`] on `linker`.
pub(crate) fn register_host_functions(
    linker: &mut wasmi::Linker<SandboxHostState>,
) -> anyhow::Result<()> {
    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_time_ms",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f64 {
                let t = caller.data().input.time_ms;
                if t.is_finite() {
                    t
                } else {
                    0.0
                }
            },
        )
        .context("failed to register host_time_ms")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_dt_ms",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                let input = &caller.data().input;
                if input.accessibility.reduce_motion {
                    return 0.0;
                }
                if input.dt_ms.is_finite() && input.dt_ms >= 0.0 {
                    input.dt_ms
                } else {
                    0.0
                }
            },
        )
        .context("failed to register host_dt_ms")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_frame_seq",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i64 {
                caller.data().input.frame_seq as i64
            },
        )
        .context("failed to register host_frame_seq")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_x",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_pos[0])
            },
        )
        .context("failed to register host_pointer_x")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_y",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_pos[1])
            },
        )
        .context("failed to register host_pointer_y")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_vx",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_vel[0])
            },
        )
        .context("failed to register host_pointer_vx")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_pointer_vy",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_or_zero(caller.data().input.pointer_vel[1])
            },
        )
        .context("failed to register host_pointer_vy")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_viewport_w",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_non_neg_or_zero(caller.data().input.viewport_size[0])
            },
        )
        .context("failed to register host_viewport_w")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_viewport_h",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                finite_non_neg_or_zero(caller.data().input.viewport_size[1])
            },
        )
        .context("failed to register host_viewport_h")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_scale_factor",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> f32 {
                let s = caller.data().input.scale_factor;
                if s.is_finite() && s > 0.0 {
                    s
                } else {
                    1.0
                }
            },
        )
        .context("failed to register host_scale_factor")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_reduce_motion",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                i32::from(caller.data().input.accessibility.reduce_motion)
            },
        )
        .context("failed to register host_reduce_motion")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_high_contrast",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                i32::from(caller.data().input.accessibility.high_contrast)
            },
        )
        .context("failed to register host_high_contrast")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "host_screen_effects_off",
            |caller: wasmi::Caller<'_, SandboxHostState>| -> i32 {
                i32::from(caller.data().input.accessibility.screen_effects_off)
            },
        )
        .context("failed to register host_screen_effects_off")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_group",
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             tx: f32,
             ty: f32,
             tz: f32,
             opacity: f32,
             layer: i32|
             -> i64 { caller.data_mut().emit_group(tx, ty, tz, opacity, layer) },
        )
        .context("failed to register emit_group")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_sdf_box",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             radius: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller
                    .data_mut()
                    .emit_sdf_box(parent_id, x, y, w, h, radius, r, g, b, a, layer)
            },
        )
        .context("failed to register emit_sdf_box")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_image_asset",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             resource_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller.data_mut().emit_image_asset(
                    parent_id,
                    resource_id,
                    x,
                    y,
                    w,
                    h,
                    r,
                    g,
                    b,
                    a,
                    layer,
                )
            },
        )
        .context("failed to register emit_image_asset")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_material_pass",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             shader_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             u0: f32,
             u1: f32,
             u2: f32,
             u3: f32,
             ping_pong_id: i64,
             layer: i32|
             -> i64 {
                caller.data_mut().emit_material_pass(
                    parent_id,
                    shader_id,
                    x,
                    y,
                    w,
                    h,
                    u0,
                    u1,
                    u2,
                    u3,
                    ping_pong_id,
                    layer,
                )
            },
        )
        .context("failed to register emit_material_pass")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_mesh3d_quad",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             x: f32,
             y: f32,
             w: f32,
             h: f32,
             z: f32,
             tilt_x: f32,
             tilt_y: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller
                    .data_mut()
                    .emit_mesh3d_quad(parent_id, x, y, w, h, z, tilt_x, tilt_y, r, g, b, a, layer)
            },
        )
        .context("failed to register emit_mesh3d_quad")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_mesh3d_crystal",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             cx: f32,
             cy: f32,
             rx: f32,
             ry: f32,
             z: f32,
             rot_x: f32,
             rot_y: f32,
             rot_z: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller.data_mut().emit_mesh3d_crystal(
                    parent_id, cx, cy, rx, ry, z, rot_x, rot_y, rot_z, r, g, b, a, layer,
                )
            },
        )
        .context("failed to register emit_mesh3d_crystal")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_mesh3d_astrolabe",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             cx: f32,
             cy: f32,
             outer_r: f32,
             band: f32,
             z: f32,
             rot_x: f32,
             rot_y: f32,
             rot_z: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller.data_mut().emit_mesh3d_astrolabe(
                    parent_id, cx, cy, outer_r, band, z, rot_x, rot_y, rot_z, r, g, b, a, layer,
                )
            },
        )
        .context("failed to register emit_mesh3d_astrolabe")?;

    linker
        .func_wrap(
            HOST_MODULE_NAME,
            "emit_mesh3d_rosette",
            #[allow(clippy::too_many_arguments)]
            |mut caller: wasmi::Caller<'_, SandboxHostState>,
             parent_id: i64,
             cx: f32,
             cy: f32,
             outer_r: f32,
             thickness: f32,
             z: f32,
             rot_x: f32,
             rot_y: f32,
             rot_z: f32,
             r: f32,
             g: f32,
             b: f32,
             a: f32,
             layer: i32|
             -> i64 {
                caller.data_mut().emit_mesh3d_rosette(
                    parent_id, cx, cy, outer_r, thickness, z, rot_x, rot_y, rot_z, r, g, b, a,
                    layer,
                )
            },
        )
        .context("failed to register emit_mesh3d_rosette")?;

    Ok(())
}

fn all_finite(values: &[f32]) -> bool {
    values.iter().all(|v| v.is_finite())
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn finite_non_neg_or_zero(value: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

fn clamped_color(r: f32, g: f32, b: f32, a: f32) -> ColorRgba {
    ColorRgba([
        r.clamp(0.0, 1.0),
        g.clamp(0.0, 1.0),
        b.clamp(0.0, 1.0),
        a.clamp(0.0, 1.0),
    ])
}
