//! Shared `#[cfg(test)]` fixtures, tier helpers, pixel/readback assertions,
//! scene builders, and zero-dependency WebAssembly v1 binary builder for
//! `seeddesk-render` tests.

use std::sync::{mpsc, Arc};
use std::time::Duration;

use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF,
    SceneId, SceneNode, SceneTree, ShaderId, SurfaceId, TileCacheHint, Transform3D,
};

use crate::engine::{GpuRenderedFrame, RenderedFrame, SceneRenderer, SceneRendererConfig};
use crate::pipeline_builder::PipelinePreparation;
use crate::quality::QualityLevel;
use crate::tier2_vulkan::block_on;
use crate::{adapters_for_tier, RenderTier};

/// Every render tier, with the reference CPU tier first.
pub(crate) const TIERS: [RenderTier; 3] = [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan];

#[track_caller]
pub(crate) fn renderer_on(tier: RenderTier, config: SceneRendererConfig) -> SceneRenderer {
    SceneRenderer::with_tier(
        tier,
        SceneRendererConfig {
            allow_software_vulkan: true,
            ..config
        },
    )
    .unwrap_or_else(|error| {
        panic!("the test environment provides the {tier:?} tier, but it failed: {error:#}")
    })
}

pub(crate) fn on_first_use_config(quality: QualityLevel) -> SceneRendererConfig {
    SceneRendererConfig {
        allow_software_vulkan: true,
        background: ColorRgba::BLACK,
        initial_quality: quality,
        pipeline_preparation: PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    }
}

#[track_caller]
pub(crate) fn cpu() -> SceneRenderer {
    renderer_on(RenderTier::Cpu, on_first_use_config(QualityLevel::High))
}

#[track_caller]
pub(crate) fn vulkan() -> SceneRenderer {
    renderer_on(RenderTier::Vulkan, on_first_use_config(QualityLevel::High))
}

#[track_caller]
pub(crate) fn gles() -> SceneRenderer {
    renderer_on(RenderTier::Gles3, on_first_use_config(QualityLevel::High))
}

#[track_caller]
pub(crate) fn cpu_default() -> SceneRenderer {
    renderer_on(RenderTier::Cpu, SceneRendererConfig::default())
}

#[track_caller]
pub(crate) fn gles_default() -> SceneRenderer {
    renderer_on(RenderTier::Gles3, SceneRendererConfig::default())
}

#[track_caller]
pub(crate) fn held_background_renderer(
    tier: RenderTier,
    base: SceneRendererConfig,
) -> (SceneRenderer, mpsc::Sender<()>) {
    let (release, held) = mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let hook: crate::ThreadStartHook = Arc::new(move || {
        let _ = held.lock().unwrap().recv();
    });
    let renderer = renderer_on(
        tier,
        SceneRendererConfig {
            pipeline_preparation: PipelinePreparation::BackgroundWithHook(hook),
            ..base
        },
    );
    (renderer, release)
}

#[track_caller]
pub(crate) fn px(bytes: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [bytes[idx], bytes[idx + 1], bytes[idx + 2], bytes[idx + 3]]
}

#[track_caller]
pub(crate) fn frame_px(frame: &RenderedFrame, x: u32, y: u32) -> [u8; 4] {
    px(&frame.pixels, frame.width, x, y)
}

#[track_caller]
pub(crate) fn max_lsb_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(&x, &y)| x.abs_diff(y))
        .max()
        .unwrap_or(0)
}

#[track_caller]
pub(crate) fn assert_pixel_close(actual: [u8; 4], expected: [u8; 4], tolerance: u8, what: &str) {
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(a, e)| a.abs_diff(e) <= tolerance),
        "{what}: {actual:?} != {expected:?} (tolerance {tolerance})"
    );
}

pub(crate) fn quadrant_rgba(size: u32) -> Vec<u8> {
    let half = size / 2;
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let color = match (x < half, y < half) {
                (true, true) => [255, 0, 0, 255],     // theme-ratchet: content
                (false, true) => [0, 255, 0, 255],    // theme-ratchet: content
                (true, false) => [0, 0, 255, 255],    // theme-ratchet: content
                (false, false) => [255, 255, 0, 255], // theme-ratchet: content
            };
            let idx = ((y * size + x) * 4) as usize;
            pixels[idx..idx + 4].copy_from_slice(&color);
        }
    }
    pixels
}

pub(crate) fn solid_box(id: u64, bounds: RectF, color: [f32; 4]) -> SceneNode {
    SceneNode::new(
        NodeId(id),
        NodeKind::SdfBox {
            bounds,
            corners: [CornerSpec::Square; 4],
            fill: BoxFill::Solid(ColorRgba(color)),
            border_width: 0.0,
            border_color: ColorRgba::TRANSPARENT,
            shadow: None,
        },
    )
}

pub(crate) fn group_node(id: u64, opacity: f32, children: Vec<NodeId>) -> SceneNode {
    SceneNode::new(
        NodeId(id),
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity,
            tile_cache: TileCacheHint::Dynamic,
            children,
        },
    )
}

#[track_caller]
pub(crate) fn scene_of(scene_id: u64, root_id: u64, children: Vec<SceneNode>) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(scene_id));
    let ids: Vec<NodeId> = children.iter().map(|c| c.id).collect();
    for child in children {
        tree.upsert_node(child).unwrap();
    }
    tree.upsert_node(group_node(root_id, 1.0, ids)).unwrap();
    tree.set_root(Some(NodeId(root_id))).unwrap();
    tree
}

#[track_caller]
pub(crate) fn single_node_scene(scene_id: u64, kind: NodeKind) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(scene_id));
    tree.upsert_node(SceneNode::new(NodeId(1), kind)).unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();
    tree
}

#[track_caller]
pub(crate) fn single_leaf_scene(
    scene_id: u64,
    transform: Transform3D,
    leaf: NodeKind,
) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(scene_id));
    tree.upsert_node(SceneNode::new(NodeId(2), leaf)).unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Group {
            transform,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children: vec![NodeId(2)],
        },
    ))
    .unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();
    tree
}

pub(crate) fn external_surface_node(
    id: u64,
    surface_id: SurfaceId,
    bounds: RectF,
    source_rect: RectF,
    opacity: f32,
) -> SceneNode {
    SceneNode::new(
        NodeId(id),
        NodeKind::ExternalSurface {
            surface_id,
            buffer_id: surface_id.0,
            bounds,
            source_rect,
            opacity,
            color_description_id: None,
        },
    )
}

pub(crate) fn material_pass_node(
    id: u64,
    bounds: RectF,
    shader_id: ShaderId,
    inputs: Vec<MaterialInput>,
    quality_cost: u16,
) -> SceneNode {
    SceneNode::new(
        NodeId(id),
        NodeKind::MaterialPass {
            bounds,
            shader_id,
            uniforms: [0.0; 16],
            inputs,
            ping_pong_id: None,
            quality_cost,
        },
    )
}

#[track_caller]
pub(crate) fn open_shared_software_vulkan(label: &str) -> (Arc<wgpu::Device>, Arc<wgpu::Queue>) {
    let adapter = adapters_for_tier(RenderTier::Vulkan, true)
        .into_iter()
        .next()
        .expect("Vulkan adapter (hardware or software lavapipe) must be available");
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some(label),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
    }))
    .expect("request_device on Vulkan adapter must succeed");
    (Arc::new(device), Arc::new(queue))
}

#[track_caller]
pub(crate) fn create_wgpu_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    label: &str,
) -> (Arc<wgpu::Texture>, Arc<wgpu::TextureView>) {
    let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    }));
    let view = Arc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
    (texture, view)
}

#[track_caller]
pub(crate) fn create_wgpu_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    label: &str,
) -> (Arc<wgpu::Texture>, Arc<wgpu::TextureView>) {
    create_wgpu_texture(
        device,
        width,
        height,
        format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        label,
    )
}

#[track_caller]
pub(crate) fn upload_wgpu_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    size: [u32; 2],
    format: wgpu::TextureFormat,
    bytes_per_pixel: u32,
    data: &[u8],
    label: &str,
) -> (Arc<wgpu::Texture>, Arc<wgpu::TextureView>) {
    let [width, height] = size;
    let (texture, view) = create_wgpu_texture(
        device,
        width,
        height,
        format,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        label,
    );
    queue.write_texture(
        texture.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * bytes_per_pixel),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    (texture, view)
}

#[track_caller]
pub(crate) fn read_wgpu_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
) -> Vec<u8> {
    let width = texture.width();
    let height = texture.height();
    let unpadded = width * 4;
    let stride = unpadded.div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("seeddesk test readback"),
        size: u64::from(stride) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let submission = queue.submit([encoder.finish()]);
    let (tx, rx) = mpsc::sync_channel(1);
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(60)),
        })
        .unwrap();
    rx.recv().unwrap().unwrap();
    let mapped = buffer.slice(..).get_mapped_range().unwrap();
    let mut out = Vec::with_capacity((unpadded * height) as usize);
    for row in mapped.chunks_exact(stride as usize) {
        out.extend_from_slice(&row[..unpadded as usize]);
    }
    drop(mapped);
    buffer.unmap();
    out
}

/// Evaluates `tree` at `ctx`, records all GPU rendering passes onto `encoder`,
/// and presents directly into `target_view` (`target_format`) without CPU readback.
pub(crate) fn render_scene_to_gpu_target(
    renderer: &mut SceneRenderer,
    tree: &SceneTree,
    ctx: &FrameEvalContext,
    viewport: [u32; 2],
    target_view: &wgpu::TextureView,
    target_format: wgpu::TextureFormat,
    encoder: &mut wgpu::CommandEncoder,
) -> anyhow::Result<GpuRenderedFrame> {
    let plan = renderer.plan_gpu_frame(tree, ctx, viewport);
    renderer.render_planned_to_gpu_target(plan, target_view, target_format, encoder)
}

/// Renders `tree` via [`render_scene_to_gpu_target`] into a fresh texture on the
/// renderer's Vulkan device and reads back its raw bytes.
#[track_caller]
pub(crate) fn render_to_gpu_target(
    renderer: &mut SceneRenderer,
    tree: &SceneTree,
    viewport: [u32; 2],
    format: wgpu::TextureFormat,
) -> (GpuRenderedFrame, Vec<u8>) {
    let device = Arc::clone(renderer.shared_vulkan_device().unwrap());
    let queue = Arc::clone(renderer.shared_vulkan_queue().unwrap());
    let (texture, view) =
        create_wgpu_target(&device, viewport[0], viewport[1], format, "test gpu target");
    let mut encoder = device.create_command_encoder(&Default::default());
    let frame = render_scene_to_gpu_target(
        renderer,
        tree,
        &FrameEvalContext::default(),
        viewport,
        &view,
        format,
        &mut encoder,
    )
    .unwrap();
    queue.submit([encoder.finish()]);
    let bytes = read_wgpu_texture(&device, &queue, &texture);
    (frame, bytes)
}

pub(crate) mod wasm {
    use crate::sandbox::{DecorationLayer, HOST_MODULE_NAME};

    #[derive(Clone, Copy)]
    #[repr(u8)]
    pub(crate) enum ValType {
        I32 = 0x7F,
        I64 = 0x7E,
        F32 = 0x7D,
        F64 = 0x7C,
    }

    struct FuncSig {
        params: Vec<ValType>,
        results: Vec<ValType>,
    }

    struct WasmImport {
        module: String,
        name: String,
        type_idx: u32,
    }

    struct WasmFunc {
        type_idx: u32,
        locals: Vec<(u32, ValType)>,
        body: Vec<u8>,
    }

    struct WasmExport {
        name: String,
        kind: u8,
        idx: u32,
    }

    #[derive(Default)]
    pub(crate) struct WasmBuilder {
        types: Vec<FuncSig>,
        imports: Vec<WasmImport>,
        funcs: Vec<WasmFunc>,
        memories: Vec<(u32, Option<u32>)>,
        exports: Vec<WasmExport>,
        data_segments: Vec<(i32, Vec<u8>)>,
    }

    impl WasmBuilder {
        pub(crate) fn add_type(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
            let idx = self.types.len() as u32;
            self.types.push(FuncSig {
                params: params.to_vec(),
                results: results.to_vec(),
            });
            idx
        }

        pub(crate) fn import_func(
            &mut self,
            module: &str,
            name: &str,
            params: &[ValType],
            results: &[ValType],
        ) -> u32 {
            let type_idx = self.add_type(params, results);
            let func_idx = self.imports.len() as u32;
            self.imports.push(WasmImport {
                module: module.to_string(),
                name: name.to_string(),
                type_idx,
            });
            func_idx
        }

        pub(crate) fn add_memory(&mut self, min_pages: u32, max_pages: Option<u32>) {
            self.memories.push((min_pages, max_pages));
        }

        pub(crate) fn add_exported_memory(&mut self, min_pages: u32, max_pages: Option<u32>) {
            let idx = self.memories.len() as u32;
            self.memories.push((min_pages, max_pages));
            self.exports.push(WasmExport {
                name: "memory".to_owned(),
                kind: 0x02,
                idx,
            });
        }

        pub(crate) fn add_data_segment(&mut self, offset: i32, bytes: Vec<u8>) {
            self.data_segments.push((offset, bytes));
        }

        pub(crate) fn add_func(
            &mut self,
            params: &[ValType],
            results: &[ValType],
            locals: &[(u32, ValType)],
            body: Vec<u8>,
            export_name: Option<&str>,
        ) -> u32 {
            let type_idx = self.add_type(params, results);
            let func_idx = (self.imports.len() + self.funcs.len()) as u32;
            self.funcs.push(WasmFunc {
                type_idx,
                locals: locals.to_vec(),
                body,
            });
            if let Some(name) = export_name {
                self.exports.push(WasmExport {
                    name: name.to_string(),
                    kind: 0x00,
                    idx: func_idx,
                });
            }
            func_idx
        }

        pub(crate) fn finish(&self) -> Vec<u8> {
            let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

            if !self.types.is_empty() {
                let mut sec = Vec::new();
                uleb128(self.types.len() as u32, &mut sec);
                for sig in &self.types {
                    sec.push(0x60);
                    uleb128(sig.params.len() as u32, &mut sec);
                    for &p in &sig.params {
                        sec.push(p as u8);
                    }
                    uleb128(sig.results.len() as u32, &mut sec);
                    for &r in &sig.results {
                        sec.push(r as u8);
                    }
                }
                push_section(1, &sec, &mut out);
            }

            if !self.imports.is_empty() {
                let mut sec = Vec::new();
                uleb128(self.imports.len() as u32, &mut sec);
                for imp in &self.imports {
                    encode_str(&imp.module, &mut sec);
                    encode_str(&imp.name, &mut sec);
                    sec.push(0x00); // func import
                    uleb128(imp.type_idx, &mut sec);
                }
                push_section(2, &sec, &mut out);
            }

            if !self.funcs.is_empty() {
                let mut sec = Vec::new();
                uleb128(self.funcs.len() as u32, &mut sec);
                for func in &self.funcs {
                    uleb128(func.type_idx, &mut sec);
                }
                push_section(3, &sec, &mut out);
            }

            if !self.memories.is_empty() {
                let mut sec = Vec::new();
                uleb128(self.memories.len() as u32, &mut sec);
                for &(min_pages, max_pages) in &self.memories {
                    match max_pages {
                        None => {
                            sec.push(0x00);
                            uleb128(min_pages, &mut sec);
                        }
                        Some(max) => {
                            sec.push(0x01);
                            uleb128(min_pages, &mut sec);
                            uleb128(max, &mut sec);
                        }
                    }
                }
                push_section(5, &sec, &mut out);
            }

            if !self.exports.is_empty() {
                let mut sec = Vec::new();
                uleb128(self.exports.len() as u32, &mut sec);
                for exp in &self.exports {
                    encode_str(&exp.name, &mut sec);
                    sec.push(exp.kind);
                    uleb128(exp.idx, &mut sec);
                }
                push_section(7, &sec, &mut out);
            }

            if !self.funcs.is_empty() {
                let mut sec = Vec::new();
                uleb128(self.funcs.len() as u32, &mut sec);
                for func in &self.funcs {
                    let mut fn_buf = Vec::new();
                    uleb128(func.locals.len() as u32, &mut fn_buf);
                    for &(count, ty) in &func.locals {
                        uleb128(count, &mut fn_buf);
                        fn_buf.push(ty as u8);
                    }
                    fn_buf.extend_from_slice(&func.body);
                    fn_buf.push(0x0B); // end function
                    uleb128(fn_buf.len() as u32, &mut sec);
                    sec.extend_from_slice(&fn_buf);
                }
                push_section(10, &sec, &mut out);
            }

            if !self.data_segments.is_empty() {
                let mut sec = Vec::new();
                uleb128(self.data_segments.len() as u32, &mut sec);
                for (offset, bytes) in &self.data_segments {
                    sec.push(0x00); // active segment, memory 0
                    op_i32_const(*offset, &mut sec);
                    sec.push(0x0B); // end offset expr
                    uleb128(bytes.len() as u32, &mut sec);
                    sec.extend_from_slice(bytes);
                }
                push_section(11, &sec, &mut out);
            }

            out
        }
    }

    fn push_section(id: u8, payload: &[u8], out: &mut Vec<u8>) {
        out.push(id);
        uleb128(payload.len() as u32, out);
        out.extend_from_slice(payload);
    }

    fn encode_str(s: &str, out: &mut Vec<u8>) {
        uleb128(s.len() as u32, out);
        out.extend_from_slice(s.as_bytes());
    }

    pub(crate) fn uleb128(mut v: u32, out: &mut Vec<u8>) {
        loop {
            let mut byte = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }

    fn sleb128_i32(mut v: i32, out: &mut Vec<u8>) {
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            let done = (v == 0 && (byte & 0x40) == 0) || (v == -1 && (byte & 0x40) != 0);
            if done {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }

    fn sleb128_i64(mut v: i64, out: &mut Vec<u8>) {
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            let done = (v == 0 && (byte & 0x40) == 0) || (v == -1 && (byte & 0x40) != 0);
            if done {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }

    pub(crate) fn op_call(idx: u32, body: &mut Vec<u8>) {
        body.push(0x10);
        uleb128(idx, body);
    }

    pub(crate) fn op_drop(body: &mut Vec<u8>) {
        body.push(0x1A);
    }

    pub(crate) fn op_local_get(idx: u32, body: &mut Vec<u8>) {
        body.push(0x20);
        uleb128(idx, body);
    }

    pub(crate) fn op_local_set(idx: u32, body: &mut Vec<u8>) {
        body.push(0x21);
        uleb128(idx, body);
    }

    pub(crate) fn op_i32_const(v: i32, body: &mut Vec<u8>) {
        body.push(0x41);
        sleb128_i32(v, body);
    }

    pub(crate) fn op_i64_const(v: i64, body: &mut Vec<u8>) {
        body.push(0x42);
        sleb128_i64(v, body);
    }

    pub(crate) fn op_f32_const(v: f32, body: &mut Vec<u8>) {
        body.push(0x43);
        body.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn op_f32_demote_f64(body: &mut Vec<u8>) {
        body.push(0xB6);
    }

    pub(crate) fn op_f32_add(body: &mut Vec<u8>) {
        body.push(0x92);
    }

    /// `loop br 0 end` — spins forever until fuel runs out.
    pub(crate) const INFINITE_LOOP: [u8; 5] = [0x03, 0x40, 0x0C, 0x00, 0x0B];

    pub(crate) fn run_module(body: Vec<u8>) -> Vec<u8> {
        let mut b = WasmBuilder::default();
        b.add_func(&[], &[], &[], body, Some("run"));
        b.finish()
    }

    pub(crate) fn import_emit_group(b: &mut WasmBuilder) -> u32 {
        b.import_func(
            HOST_MODULE_NAME,
            "emit_group",
            &[
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::I32,
            ],
            &[ValType::I64],
        )
    }

    pub(crate) fn import_emit_sdf_box(b: &mut WasmBuilder) -> u32 {
        b.import_func(
            HOST_MODULE_NAME,
            "emit_sdf_box",
            &[
                ValType::I64,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::I32,
            ],
            &[ValType::I64],
        )
    }

    pub(crate) fn import_emit_image_asset(b: &mut WasmBuilder) -> u32 {
        b.import_func(
            HOST_MODULE_NAME,
            "emit_image_asset",
            &[
                ValType::I64,
                ValType::I64,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::I32,
            ],
            &[ValType::I64],
        )
    }

    pub(crate) fn import_emit_material_pass(b: &mut WasmBuilder) -> u32 {
        b.import_func(
            HOST_MODULE_NAME,
            "emit_material_pass",
            &[
                ValType::I64,
                ValType::I64,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::I64,
                ValType::I32,
            ],
            &[ValType::I64],
        )
    }

    pub(crate) fn import_emit_mesh3d_quad(b: &mut WasmBuilder) -> u32 {
        b.import_func(
            HOST_MODULE_NAME,
            "emit_mesh3d_quad",
            &[
                ValType::I64,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::F32,
                ValType::I32,
            ],
            &[ValType::I64],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn call_emit_sdf_box_const(
        fn_idx: u32,
        parent_id: i64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        rgba: [f32; 4],
        layer: i32,
        body: &mut Vec<u8>,
    ) {
        op_i64_const(parent_id, body);
        for v in [x, y, w, h, radius, rgba[0], rgba[1], rgba[2], rgba[3]] {
            op_f32_const(v, body);
        }
        op_i32_const(layer, body);
        op_call(fn_idx, body);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn call_emit_material_pass_const(
        fn_idx: u32,
        shader_id: i64,
        rect: [f32; 4],
        uniforms: [f32; 4],
        ping_pong_id: i64,
        layer: DecorationLayer,
        body: &mut Vec<u8>,
    ) {
        op_i64_const(0, body);
        op_i64_const(shader_id, body);
        for v in rect {
            op_f32_const(v, body);
        }
        for v in uniforms {
            op_f32_const(v, body);
        }
        op_i64_const(ping_pong_id, body);
        op_i32_const(layer as i32, body);
        op_call(fn_idx, body);
        op_drop(body);
    }

    pub(crate) fn call_emit_image_const(fn_idx: u32, resource_id: i64, body: &mut Vec<u8>) {
        op_i64_const(0, body);
        op_i64_const(resource_id, body);
        for v in [0.0, 0.0, 32.0, 32.0, 1.0, 1.0, 1.0, 1.0] {
            op_f32_const(v, body);
        }
        op_i32_const(DecorationLayer::Background as i32, body);
        op_call(fn_idx, body);
        op_drop(body);
    }
}
