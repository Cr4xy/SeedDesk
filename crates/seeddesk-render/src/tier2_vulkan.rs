//! Tier 2 wgpu Vulkan 2D pass-graph backend with Rgba8Unorm/Rgba16Float working targets,
//! dirty-region atlas sync, and DiskShaderCache support.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context as _};
use bytemuck::Pod;
use seeddesk_scene::{
    ColorRgba, EvaluatedScene, MaterialInput, NodeKind, ResourceId, ShaderId, SurfaceId,
};

use crate::atlas::TextureAtlas;
use crate::color::{
    decode_rgba16f_pixel, present_lut_texels, verify_fp16_sample, ColorSpaceMode,
    OutputColorTransform, TransferLut, FP16_PROBE_DST, FP16_PROBE_EXPECTED_BLENDED,
    FP16_PROBE_LEFT, FP16_PROBE_OPACITY, FP16_PROBE_RIGHT,
};
use crate::effects::{self, BuiltinEffect, EffectFamily, FrameInputs};
use crate::engine::{ExternalGpuTexture, ExternalSurfaceBuffer, FramePassTimings, SurfaceAlpha};
use crate::gpu_common::{
    cache_scene_vectors, clip_to_viewport, custom_pass_quad, lower_scene, prepare_effect,
    referenced_surfaces, BatchOp, BlurUniform, LoweredScene, PresentUniform, QuadInstance,
    ResolvedSurface, ScreenUniform, SdfBoxInstance, TextureRef,
};
use crate::pass3d::{
    self, CustomPassPlan, Pass3dFrame, PingPongPool, RegisteredMaterialShader,
    ResourceTextureStore, MATERIAL_PASS_FRAGMENT_ENTRY, MATERIAL_PASS_VERTEX_ENTRY,
    MESH_FRAGMENT_ENTRY, MESH_VERTEX_ENTRY,
};
use crate::pipeline_builder::{
    BackgroundBuilder, PipelineCache, PipelinePreparation, PipelineReadiness, PipelineWaker,
};
use crate::quality::{AccessibilityOverrides, QualityBudget};
use crate::shaders::{compile_all_builtins, BuiltinShader};
use crate::wgsl::DiskShaderCache;
use crate::{adapters_for_tier, RenderTier};

/// A pipeline a frame may draw with that is built once per backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PipelineKey {
    /// A built-in effect, into the FP16 target or not.
    Effect(BuiltinEffect, bool),
    /// The PBR-lite mesh pipeline, into the FP16 target or not.
    Mesh(bool),
    /// A custom material shader by id and registration generation.
    Material(ShaderId, u64),
    /// Single-pass Verlet wave-field simulation into an `RGBA32F` target.
    WaveStep,
    /// Native-resolution cubic B-spline wave-field display shader.
    WaveDisplay(bool),
    /// Optical-bench spectral ribbon shader (Screen blend into `RGBA8`).
    OpticsRibbon,
    /// Optical-bench oriented-capsule stroke shader (premultiplied SrcOver into `RGBA8`).
    OpticsStroke,
    /// Native-resolution analytical nautical contour chart shader.
    ContourChart(bool),
    /// Native-resolution magnetic iron filings shader.
    MagneticFilings(bool),
    /// Native-resolution glowing magnetic flux ribbons shader.
    MagneticFlux(bool),
}

/// What building one pipeline needs, owned so it can run on the build thread.
struct PipelineJob {
    device: Arc<wgpu::Device>,
    sdf_layout: wgpu::PipelineLayout,
    effect_layout: wgpu::PipelineLayout,
    dual_layout: wgpu::PipelineLayout,
    mesh_shader: wgpu::ShaderModule,
    /// A custom material's validated WGSL.
    material_wgsl: Option<String>,
}

impl PipelineJob {
    fn build(self, key: PipelineKey) -> anyhow::Result<wgpu::RenderPipeline> {
        match key {
            PipelineKey::Effect(effect, fp16) => {
                build_effect_pipeline(&self.device, &self.effect_layout, effect, fp16)
            }
            PipelineKey::Mesh(fp16) => Ok(build_mesh_pipeline(
                &self.device,
                &self.dual_layout,
                &self.mesh_shader,
                fp16,
            )),
            PipelineKey::Material(..) => build_material_pipeline(
                &self.device,
                &self.dual_layout,
                self.material_wgsl.as_deref().unwrap_or_default(),
            ),
            PipelineKey::WaveStep => build_wave_step_pipeline(&self.device, &self.dual_layout),
            PipelineKey::WaveDisplay(fp16) => {
                build_wave_display_pipeline(&self.device, &self.effect_layout, fp16)
            }
            PipelineKey::OpticsRibbon => {
                build_optics_ribbon_pipeline(&self.device, &self.sdf_layout)
            }
            PipelineKey::OpticsStroke => {
                build_optics_stroke_pipeline(&self.device, &self.sdf_layout)
            }
            PipelineKey::ContourChart(fp16) => {
                build_contour_chart_pipeline(&self.device, &self.sdf_layout, fp16)
            }
            PipelineKey::MagneticFilings(fp16) => {
                build_magnetic_filings_pipeline(&self.device, &self.sdf_layout, fp16)
            }
            PipelineKey::MagneticFlux(fp16) => {
                build_magnetic_flux_pipeline(&self.device, &self.sdf_layout, fp16)
            }
        }
    }
}

type PipelineBuilder = BackgroundBuilder<PipelineKey, (), Result<wgpu::RenderPipeline, String>>;

/// Safe zero-dependency future blocker backed by `std::task::Wake` and
/// `std::thread::Thread::unpark` (zero `unsafe`).
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWaker(Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

struct GpuTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    texture_bind_group: wgpu::BindGroup,
    sampled_bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

struct GpuAtlasPage {
    generation: u64,
    width: u32,
    height: u32,
    gpu: GpuTexture,
}

struct DepthTarget {
    width: u32,
    height: u32,
    view: wgpu::TextureView,
    last_used: u64,
}

type TextureKey = (u32, u32, wgpu::TextureFormat);

/// The target formats present pipelines are built for as the backend starts:
/// the swapchain formats the render daemon imports.
const PRESENT_FORMATS: [wgpu::TextureFormat; 4] = [
    wgpu::TextureFormat::Rgba8Unorm,
    wgpu::TextureFormat::Bgra8Unorm,
    wgpu::TextureFormat::Rgba16Float,
    wgpu::TextureFormat::Rgb10a2Unorm,
];

/// Max transient textures kept in the scratch pool between frames
/// (blur/backdrop/material/flipped/readback);
/// sized for 3 differently-sized outputs plus client surfaces.
const SCRATCH_POOL_CAPACITY: usize = 16;
/// Most working targets kept, one per render target key: more than the
/// [`crate::engine::MAX_RENDER_TARGETS`] whose idle state the renderer keeps,
/// so outputs on both planes never reallocate as frames alternate. A target the
/// renderer forgets (an output's lock screen after unlocking) frees its working
/// target at once.
pub(crate) const WORKING_TARGET_CAPACITY: usize = 24;
const _: () = assert!(WORKING_TARGET_CAPACITY > crate::engine::MAX_RENDER_TARGETS);
const DEPTH_TARGET_CAPACITY: usize = 4;
const READBACK_BUFFER_CAPACITY: usize = 4;

/// Lent as Arc so concurrent requests for the same key never alias within a pass.
#[derive(Default)]
struct ScratchPool {
    entries: Vec<ScratchEntry>,
    tick: u64,
}

struct ScratchEntry {
    key: TextureKey,
    texture: Arc<GpuTexture>,
    last_used: u64,
}

impl ScratchPool {
    fn acquire(&mut self, key: TextureKey, create: impl FnOnce() -> GpuTexture) -> Arc<GpuTexture> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.key == key && Arc::strong_count(&e.texture) == 1)
        {
            entry.last_used = tick;
            return Arc::clone(&entry.texture);
        }
        let texture = Arc::new(create());
        self.entries.push(ScratchEntry {
            key,
            texture: Arc::clone(&texture),
            last_used: tick,
        });
        while self.entries.len() > SCRATCH_POOL_CAPACITY {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| Arc::strong_count(&e.texture) == 1)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.entries.swap_remove(oldest);
        }
        texture
    }
}

/// A working target kept for one render target key (an output's plane or a
/// capture), so an idle frame can present it again without redrawing.
struct WorkingEntry {
    owner: u64,
    key: TextureKey,
    texture: GpuTexture,
    last_used: u64,
}

struct SurfaceUpload {
    generation: u64,
    texture: Arc<GpuTexture>,
    alpha: SurfaceAlpha,
}

struct GpuExternalBinding {
    texture: Arc<wgpu::Texture>,
    view: Arc<wgpu::TextureView>,
    texture_bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    y_inverted: bool,
    alpha: SurfaceAlpha,
}

/// Per-target GPU state for `NodeKind::WaveField`: ping-pong `RGBA32F` state textures
/// (`r = h_curr, g = h_prev, b = dry`), `RGBA8` wall mask, and pre-built bind groups.
struct WaveFieldGpuState {
    sim_size: [u32; 2],
    _state_textures: [wgpu::Texture; 2],
    state_views: [wgpu::TextureView; 2],
    _mask_texture: wgpu::Texture,
    mask_view: wgpu::TextureView,
    step_bind_groups: [wgpu::BindGroup; 2],
    display_bind_groups: [wgpu::BindGroup; 2],
    read: usize,
}

pub struct VulkanBackend {
    adapter: Option<wgpu::Adapter>,
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    adapter_info: Option<wgpu::AdapterInfo>,

    screen_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    sampled_texture_layout: wgpu::BindGroupLayout,
    linear_sampler: wgpu::Sampler,
    present_shader: wgpu::ShaderModule,

    quad_pipeline_rgba8: wgpu::RenderPipeline,
    quad_pipeline_rgba8_replace: wgpu::RenderPipeline,
    quad_pipeline_fp16: Option<wgpu::RenderPipeline>,
    sdf_pipeline_rgba8: wgpu::RenderPipeline,
    sdf_pipeline_fp16: Option<wgpu::RenderPipeline>,
    blur_pipeline_rgba8_replace: wgpu::RenderPipeline,
    blur_pipeline_rgba8_blend: wgpu::RenderPipeline,
    blur_pipeline_fp16_replace: Option<wgpu::RenderPipeline>,
    blur_pipeline_fp16_blend: Option<wgpu::RenderPipeline>,
    present_pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    /// Group 0 the present uniform, group 1 the working target, group 2 the
    /// output's encode LUTs.
    present_layout: wgpu::PipelineLayout,
    /// The encode LUT texture at binding 1 of group 2.
    lut_layout: wgpu::BindGroupLayout,
    identity_lut_group: wgpu::BindGroup,
    /// Group 2 of the encode LUTs last presented with, uploaded again only
    /// when an output's LUTs change.
    encode_lut_group: Option<([TransferLut; 3], wgpu::BindGroup)>,

    /// Group 0 a uniform block alone: SDF boxes and uniform-driven background passes.
    sdf_layout: wgpu::PipelineLayout,
    /// Group 0 a uniform block, group 1 one texture read with exact loads:
    /// the layout of every built-in effect pipeline.
    effect_layout: wgpu::PipelineLayout,
    pipelines: PipelineCache<PipelineKey, (), wgpu::RenderPipeline>,

    fallback_texture: GpuTexture,
    atlas_pages: Vec<Option<GpuAtlasPage>>,
    scale_percent: u16,
    external_gpu_textures: BTreeMap<SurfaceId, GpuExternalBinding>,
    working_targets: Vec<WorkingEntry>,
    working_tick: u64,
    current_working: Option<usize>,
    render_target_key: u64,
    scratch: Mutex<ScratchPool>,
    surface_uploads: BTreeMap<SurfaceId, SurfaceUpload>,
    readback_buffers: Mutex<Vec<(u64, wgpu::Buffer)>>,
    /// Every `create_texture` this backend has made.
    texture_allocations: AtomicU64,
    fp16_supported: bool,

    /// Two textures read with exact loads at group 1: a mesh's albedo and
    /// normal map, or a material pass's first two inputs.
    dual_texture_layout: wgpu::BindGroupLayout,
    /// Group 0 a uniform block, group 1 two exact-load textures.
    dual_layout: wgpu::PipelineLayout,
    mesh_shader: wgpu::ShaderModule,
    /// The `Depth32Float` attachments meshes test against, cleared per mesh,
    /// by size, and the one the frame being encoded uses.
    depth_targets: Vec<DepthTarget>,
    current_depth: Option<usize>,
    depth_tick: u64,
    /// Registered resource textures on the GPU, by id, with the upload
    /// generation they hold.
    resource_textures: BTreeMap<ResourceId, (u64, GpuTexture)>,
    /// Persistent RGBA8 ping-pong simulation targets.
    ping_pong: PingPongPool<GpuTexture>,
    /// Persistent `RGBA32F` GPU wave-field simulation targets by render target key.
    wave_fields: BTreeMap<u64, WaveFieldGpuState>,
    /// Cached ray-traced optical-bench geometry reused across stationary frames.
    optics_cache: Mutex<crate::optics::OpticsCache>,
}

struct CustomPassDraw<'a, 'p> {
    plan: &'a CustomPassPlan<'p>,
    opacity: f32,
    clip: [f32; 4],
    viewport: [u32; 2],
    linear_flag: f32,
    use_fp16: bool,
    screen_group: &'a wgpu::BindGroup,
}

enum InputSource {
    None,
    PingPong(pass3d::PingPongId),
    Resource(ResourceId),
    ExternalGpu(SurfaceId),
    Temporary(usize),
}

struct EffectDraw<'a> {
    node: &'a seeddesk_scene::EvaluatedNode,
    /// The node's opacity within the group layers open where it draws.
    opacity: f32,
    effect: BuiltinEffect,
    still: bool,
    plain: bool,
    viewport: [u32; 2],
    use_fp16: bool,
    clip: [f32; 4],
}

impl VulkanBackend {
    /// Attempts to open the highest-ranked Vulkan adapter and compile all
    /// built-in 2D pipelines. Returns an error when no Vulkan adapter is usable
    /// so [`crate::engine::SceneRenderer`] can fall back cleanly along [`RenderTier::LADDER`].
    pub fn new(
        allow_software: bool,
        shader_cache: Option<&DiskShaderCache>,
    ) -> anyhow::Result<Self> {
        let adapters = adapters_for_tier(RenderTier::Vulkan, allow_software);
        if adapters.is_empty() {
            bail!("no Vulkan adapter available");
        }

        let mut last_err: Option<anyhow::Error> = None;
        for adapter in adapters {
            match Self::from_adapter(adapter, shader_cache) {
                Ok(backend) => return Ok(backend),
                Err(err) => {
                    tracing::debug!(error = %err, "Vulkan adapter candidate rejected");
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no compatible Vulkan adapter opened")))
    }

    /// Constructs a [`VulkanBackend`] sharing an externally opened Vulkan
    /// [`wgpu::Device`] and [`wgpu::Queue`] (such as `VulkanDmaBufContext`'s
    /// single logical device in `seeddesk-renderer`).
    pub fn from_shared_device(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        shader_cache: Option<&DiskShaderCache>,
    ) -> anyhow::Result<Self> {
        // Core Vulkan mandates RGBA16F attachment/blend/sampling; verify_fp16_linear_support probes
        // precision at runtime.
        Self::from_device_parts(None, None, device, queue, true, shader_cache)
    }

    fn from_adapter(
        adapter: wgpu::Adapter,
        shader_cache: Option<&DiskShaderCache>,
    ) -> anyhow::Result<Self> {
        let adapter_info = adapter.get_info();
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("seeddesk-render tier2 vulkan"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .context("failed to request Vulkan device")?;

        let fp16_features = adapter.get_texture_format_features(wgpu::TextureFormat::Rgba16Float);
        let fp16_supported = fp16_features.allowed_usages.contains(
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
        );

        Self::from_device_parts(
            Some(adapter),
            Some(adapter_info),
            Arc::new(device),
            Arc::new(queue),
            fp16_supported,
            shader_cache,
        )
    }

    fn from_device_parts(
        adapter: Option<wgpu::Adapter>,
        adapter_info: Option<wgpu::AdapterInfo>,
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        fp16_supported: bool,
        shader_cache: Option<&DiskShaderCache>,
    ) -> anyhow::Result<Self> {
        let builtins = compile_all_builtins(shader_cache)?;

        let quad_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(BuiltinShader::Quad.label()),
            source: wgpu::ShaderSource::Wgsl(builtins.quad.normalized_wgsl.into()),
        });
        let sdf_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(BuiltinShader::SdfBox.label()),
            source: wgpu::ShaderSource::Wgsl(builtins.sdf_box.normalized_wgsl.into()),
        });
        let blur_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(BuiltinShader::Blur.label()),
            source: wgpu::ShaderSource::Wgsl(builtins.blur.normalized_wgsl.into()),
        });
        let present_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(BuiltinShader::Present.label()),
            source: wgpu::ShaderSource::Wgsl(builtins.present.normalized_wgsl.into()),
        });

        let screen_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("seeddesk uniform group 0"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("seeddesk texture load group 1"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });

        let sampled_texture_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("seeddesk sampled texture group 1"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("seeddesk linear clamp sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let quad_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("seeddesk quad layout"),
            bind_group_layouts: &[Some(&screen_layout), Some(&texture_layout)],
            immediate_size: 0,
        });
        let sdf_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("seeddesk sdf layout"),
            bind_group_layouts: &[Some(&screen_layout)],
            immediate_size: 0,
        });
        let blur_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("seeddesk blur layout"),
            bind_group_layouts: &[Some(&screen_layout), Some(&sampled_texture_layout)],
            immediate_size: 0,
        });

        let quad_buffers =
            vertex_layout::<QuadInstance>(wgpu::VertexStepMode::Instance, &QUAD_ATTRS);
        let sdf_buffers =
            vertex_layout::<SdfBoxInstance>(wgpu::VertexStepMode::Instance, &SDF_ATTRS);
        let quad_pipeline_rgba8 = make_builtin_pipeline(
            &device,
            &quad_layout,
            &quad_shader,
            BuiltinShader::Quad,
            &quad_buffers,
            wgpu::TextureFormat::Rgba8Unorm,
            Some(wgpu::BlendState::ALPHA_BLENDING),
        );
        let quad_pipeline_rgba8_replace = make_builtin_pipeline(
            &device,
            &quad_layout,
            &quad_shader,
            BuiltinShader::Quad,
            &quad_buffers,
            wgpu::TextureFormat::Rgba8Unorm,
            None,
        );
        let quad_pipeline_fp16 = fp16_supported.then(|| {
            make_builtin_pipeline(
                &device,
                &quad_layout,
                &quad_shader,
                BuiltinShader::Quad,
                &quad_buffers,
                wgpu::TextureFormat::Rgba16Float,
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            )
        });

        let sdf_pipeline_rgba8 = make_builtin_pipeline(
            &device,
            &sdf_layout,
            &sdf_shader,
            BuiltinShader::SdfBox,
            &sdf_buffers,
            wgpu::TextureFormat::Rgba8Unorm,
            Some(wgpu::BlendState::ALPHA_BLENDING),
        );
        let sdf_pipeline_fp16 = fp16_supported.then(|| {
            make_builtin_pipeline(
                &device,
                &sdf_layout,
                &sdf_shader,
                BuiltinShader::SdfBox,
                &sdf_buffers,
                wgpu::TextureFormat::Rgba16Float,
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            )
        });

        let blur_pipeline_rgba8_replace = make_builtin_pipeline(
            &device,
            &blur_layout,
            &blur_shader,
            BuiltinShader::Blur,
            &[],
            wgpu::TextureFormat::Rgba8Unorm,
            None,
        );
        let blur_pipeline_rgba8_blend = make_builtin_pipeline(
            &device,
            &blur_layout,
            &blur_shader,
            BuiltinShader::Blur,
            &[],
            wgpu::TextureFormat::Rgba8Unorm,
            Some(wgpu::BlendState::ALPHA_BLENDING),
        );
        let blur_pipeline_fp16_replace = fp16_supported.then(|| {
            make_builtin_pipeline(
                &device,
                &blur_layout,
                &blur_shader,
                BuiltinShader::Blur,
                &[],
                wgpu::TextureFormat::Rgba16Float,
                None,
            )
        });
        let blur_pipeline_fp16_blend = fp16_supported.then(|| {
            make_builtin_pipeline(
                &device,
                &blur_layout,
                &blur_shader,
                BuiltinShader::Blur,
                &[],
                wgpu::TextureFormat::Rgba16Float,
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            )
        });

        let lut_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("seeddesk encode LUT group 2"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let present_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("seeddesk present layout"),
            bind_group_layouts: &[
                Some(&screen_layout),
                Some(&texture_layout),
                Some(&lut_layout),
            ],
            immediate_size: 0,
        });
        let identity_lut_group = create_encode_lut_group(&device, &queue, &lut_layout, None);
        // Every format a display's swapchain or GPU target uses, built here
        // rather than in the first frame presenting to it.
        let present_pipelines: HashMap<_, _> = PRESENT_FORMATS
            .into_iter()
            .map(|format| {
                (
                    format,
                    make_builtin_pipeline(
                        &device,
                        &present_layout,
                        &present_shader,
                        BuiltinShader::Present,
                        &[],
                        format,
                        None,
                    ),
                )
            })
            .collect();

        let effect_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("seeddesk built-in effect layout"),
            bind_group_layouts: &[Some(&screen_layout), Some(&texture_layout)],
            immediate_size: 0,
        });

        let dual_texture_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("seeddesk two texture load group 1"),
                entries: &[0, 1].map(|binding| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                }),
            });
        let dual_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("seeddesk mesh and material layout"),
            bind_group_layouts: &[Some(&screen_layout), Some(&dual_texture_layout)],
            immediate_size: 0,
        });
        let mesh_compiled = pass3d::compile_mesh_shader()?;
        let mesh_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("seeddesk_mesh3d"),
            source: wgpu::ShaderSource::Wgsl(mesh_compiled.normalized_wgsl.into()),
        });

        let fallback_texture = create_gpu_texture(
            &device,
            &texture_layout,
            &sampled_texture_layout,
            &linear_sampler,
            1,
            1,
            wgpu::TextureFormat::Rgba8Unorm,
            "seeddesk fallback 1x1",
        );
        let fallback_texel = [u8::MAX; 4];
        write_texture_2d(
            &queue,
            &fallback_texture.texture,
            [0, 0],
            1,
            1,
            4,
            &fallback_texel,
        );

        Ok(Self {
            adapter,
            device,
            queue,
            adapter_info,
            screen_layout,
            texture_layout,
            sampled_texture_layout,
            linear_sampler,
            present_shader,
            quad_pipeline_rgba8,
            quad_pipeline_rgba8_replace,
            quad_pipeline_fp16,
            sdf_pipeline_rgba8,
            sdf_pipeline_fp16,
            blur_pipeline_rgba8_replace,
            blur_pipeline_rgba8_blend,
            blur_pipeline_fp16_replace,
            blur_pipeline_fp16_blend,
            present_pipelines,
            present_layout,
            lut_layout,
            identity_lut_group,
            encode_lut_group: None,
            sdf_layout,
            effect_layout,
            pipelines: PipelineCache::new("pipeline"),
            fallback_texture,
            atlas_pages: Vec::new(),
            scale_percent: 100,
            external_gpu_textures: BTreeMap::new(),
            working_targets: Vec::new(),
            working_tick: 0,
            current_working: None,
            render_target_key: 0,
            scratch: Mutex::new(ScratchPool::default()),
            surface_uploads: BTreeMap::new(),
            readback_buffers: Mutex::new(Vec::new()),
            texture_allocations: AtomicU64::new(0),
            fp16_supported,
            dual_texture_layout,
            dual_layout,
            mesh_shader,
            depth_targets: Vec::new(),
            current_depth: None,
            depth_tick: 0,
            resource_textures: BTreeMap::new(),
            ping_pong: PingPongPool::new(),
            wave_fields: BTreeMap::new(),
            optics_cache: Mutex::new(crate::optics::OpticsCache::default()),
        })
    }

    pub fn reset_ping_pong(&mut self, id: pass3d::PingPongId) -> bool {
        !self.ping_pong.remove(id).is_empty()
    }

    pub fn clear_ping_pong_targets(&mut self) {
        drop(self.ping_pong.drain());
    }

    pub fn ping_pong_iterations(&self, id: pass3d::PingPongId) -> Option<u64> {
        self.ping_pong.peek(id).map(|e| e.iterations)
    }

    pub fn ping_pong_target_count(&self) -> usize {
        self.ping_pong.len()
    }

    pub fn material_pipeline_count(&self) -> usize {
        self.pipelines
            .count_matching(|k| matches!(k, PipelineKey::Material(..)))
    }

    /// Adapter metadata for diagnostics and driver-scoped cache keying (present
    /// when opened from an adapter, `None` when constructed from a shared device).
    pub fn adapter_info(&self) -> Option<&wgpu::AdapterInfo> {
        self.adapter_info.as_ref()
    }

    /// What wgpu takes from this device when it compiles WGSL (present when
    /// opened from an adapter, `None` when constructed from a shared device).
    pub fn shader_facts(&self) -> Option<crate::theme_bundle::preparation::VulkanShaderFacts> {
        self.adapter.as_ref().map(|adapter| {
            crate::theme_bundle::preparation::VulkanShaderFacts::of(&self.device, adapter)
        })
    }

    pub fn device(&self) -> &Arc<wgpu::Device> {
        &self.device
    }

    pub fn queue(&self) -> &Arc<wgpu::Queue> {
        &self.queue
    }

    /// Registers or replaces an external GPU-resident texture (such as an imported
    /// Wayland client DMA-BUF) for zero-copy sampling on the shared Vulkan device.
    pub fn register_external_gpu_texture(
        &mut self,
        surface_id: SurfaceId,
        external: ExternalGpuTexture,
    ) {
        let texture_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("seeddesk external gpu texture bind group"),
            layout: &self.texture_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&external.view),
            }],
        });
        self.external_gpu_textures.insert(
            surface_id,
            GpuExternalBinding {
                texture: external.texture,
                view: external.view,
                texture_bind_group,
                width: external.width,
                height: external.height,
                y_inverted: external.y_inverted,
                alpha: external.alpha,
            },
        );
    }

    pub fn set_external_gpu_texture_alpha(
        &mut self,
        surface_id: SurfaceId,
        alpha: SurfaceAlpha,
    ) -> bool {
        match self.external_gpu_textures.get_mut(&surface_id) {
            Some(binding) if binding.alpha != alpha => {
                binding.alpha = alpha;
                true
            }
            _ => false,
        }
    }

    pub fn unregister_external_gpu_texture(&mut self, surface_id: SurfaceId) -> bool {
        self.external_gpu_textures.remove(&surface_id).is_some()
    }

    pub fn external_gpu_texture(&self, surface_id: SurfaceId) -> Option<ExternalGpuTexture> {
        self.external_gpu_textures
            .get(&surface_id)
            .map(|b| ExternalGpuTexture {
                texture: Arc::clone(&b.texture),
                view: Arc::clone(&b.view),
                width: b.width,
                height: b.height,
                y_inverted: b.y_inverted,
                alpha: b.alpha,
            })
    }

    pub fn external_gpu_texture_count(&self) -> usize {
        self.external_gpu_textures.len()
    }

    pub fn present_pipeline_count(&self) -> usize {
        self.present_pipelines.len()
    }

    /// How many textures this backend has created with `device.create_texture`
    /// since it opened: a frame that only repeats sizes drawn before adds none.
    pub fn texture_allocations(&self) -> u64 {
        self.texture_allocations.load(Ordering::Relaxed)
    }

    /// Chooses the render target the following frames belong to (an output's
    /// plane or a capture). Each keeps its own working target, so an idle
    /// frame of one target presents its own last drawing whichever target
    /// drew in between.
    pub fn set_render_target_key(&mut self, key: u64) {
        self.render_target_key = key;
        self.ping_pong.set_target(key);
    }

    pub fn render_target_key(&self) -> u64 {
        self.render_target_key
    }

    pub fn forget_render_target(&mut self, key: u64) {
        self.working_targets.retain(|entry| entry.owner != key);
        self.current_working = None;
        drop(self.ping_pong.forget_target(key));
        self.wave_fields.remove(&key);
    }

    /// Drops the persistent wave-field simulation textures for render target `key`.
    pub fn forget_wave_field(&mut self, key: u64) {
        self.wave_fields.remove(&key);
    }

    /// How many working targets are kept for render targets.
    pub fn working_target_count(&self) -> usize {
        self.working_targets.len()
    }

    fn make_texture(
        &self,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        label: &str,
    ) -> GpuTexture {
        self.texture_allocations.fetch_add(1, Ordering::Relaxed);
        create_gpu_texture(
            &self.device,
            &self.texture_layout,
            &self.sampled_texture_layout,
            &self.linear_sampler,
            width,
            height,
            format,
            label,
        )
    }

    fn scratch_texture(
        &self,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        label: &str,
    ) -> Arc<GpuTexture> {
        let mut pool = self.scratch.lock().unwrap_or_else(PoisonError::into_inner);
        pool.acquire((width, height, format), || {
            self.make_texture(width, height, format, label)
        })
    }

    fn ensure_working_target(&mut self, width: u32, height: u32, format: wgpu::TextureFormat) {
        self.working_tick += 1;
        let tick = self.working_tick;
        let owner = self.render_target_key;
        let key = (width, height, format);
        if let Some(index) = self
            .working_targets
            .iter()
            .position(|e| e.owner == owner && e.key == key)
        {
            self.working_targets[index].last_used = tick;
            self.current_working = Some(index);
            return;
        }
        // This target changed size or format: its old working target goes.
        self.working_targets.retain(|e| e.owner != owner);
        let index = if self.working_targets.len() < WORKING_TARGET_CAPACITY {
            let texture = self.make_texture(width, height, format, "seeddesk working target");
            self.working_targets.push(WorkingEntry {
                owner,
                key,
                texture,
                last_used: tick,
            });
            self.working_targets.len() - 1
        } else {
            // Full: the least recently used target gives up its working
            // target, which is reused as it stands when its size matches.
            let index = self
                .working_targets
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
                .expect("working target capacity is positive");
            if self.working_targets[index].key != key {
                self.working_targets[index].texture =
                    self.make_texture(width, height, format, "seeddesk working target");
                self.working_targets[index].key = key;
            }
            self.working_targets[index].owner = owner;
            self.working_targets[index].last_used = tick;
            index
        };
        self.current_working = Some(index);
    }

    fn working(&self) -> &GpuTexture {
        let index = self.current_working.expect("working target selected");
        &self.working_targets[index].texture
    }

    /// Sets the output scale the following frames rasterize vectors and
    /// look up glyphs at, so they stay crisp under a HiDPI viewport camera.
    pub fn set_scale_percent(&mut self, scale_percent: u16) {
        self.scale_percent = scale_percent.max(1);
    }

    pub fn sync_atlas(&mut self, atlas: &mut TextureAtlas) {
        let page_count = atlas.page_count();
        if self.atlas_pages.len() < page_count {
            self.atlas_pages.resize_with(page_count, || None);
        }

        for page_idx in 0..page_count {
            let Some((pw, ph)) = atlas.page_dimensions(page_idx) else {
                continue;
            };
            let Some(gen) = atlas.page_generation(page_idx) else {
                continue;
            };
            let needs_create = match &self.atlas_pages[page_idx] {
                Some(existing) => {
                    existing.generation != gen || existing.width != pw || existing.height != ph
                }
                None => true,
            };
            if needs_create && (pw == 0 || ph == 0) {
                // A page whose memory was freed holds nothing to sample.
                self.atlas_pages[page_idx] = None;
                continue;
            }
            if needs_create {
                let gpu = self.make_texture(
                    pw,
                    ph,
                    wgpu::TextureFormat::Rgba8Unorm,
                    "seeddesk atlas page",
                );
                if let Some((pixels, _, _)) = atlas.page_pixels(page_idx) {
                    write_texture_2d(&self.queue, &gpu.texture, [0, 0], pw, ph, 4, pixels);
                }
                self.atlas_pages[page_idx] = Some(GpuAtlasPage {
                    generation: gen,
                    width: pw,
                    height: ph,
                    gpu,
                });
            }
        }

        for upload in atlas.take_dirty_uploads() {
            let Some(Some(page)) = self.atlas_pages.get(upload.page) else {
                continue;
            };
            if page.generation != upload.page_generation {
                continue;
            }
            write_texture_2d(
                &self.queue,
                &page.gpu.texture,
                [upload.x, upload.y],
                upload.width,
                upload.height,
                4,
                &upload.rgba,
            );
        }
    }

    /// Verifies GPU RGBA16F signed/HDR storage, linear interpolation, and
    /// premultiplied `source_over` blending within [`crate::color::FP16_LINEAR_TOLERANCE`] (`0.004`).
    pub fn verify_fp16_linear_support(&mut self) -> anyhow::Result<bool> {
        if !self.fp16_supported {
            return Ok(false);
        }
        let Some(ref quad_fp16) = self.quad_pipeline_fp16 else {
            return Ok(false);
        };

        let _ = &self.adapter;
        let source = self.make_texture(2, 1, wgpu::TextureFormat::Rgba16Float, "fp16 probe source");
        let target = self.make_texture(1, 1, wgpu::TextureFormat::Rgba16Float, "fp16 probe target");

        // Step 1: Write signed & >1.0 dyadic values into 2x1 RGBA16F source.
        let screen_src = self.create_uniform_bind_group(&ScreenUniform {
            size: [2.0, 1.0, 0.0, 0.0],
        });
        let src_instances = [
            QuadInstance {
                rect: [0.0, 0.0, 1.0, 1.0],
                clip: [0.0, 0.0, 2.0, 1.0],
                color: FP16_PROBE_LEFT,
                source: [0.0; 4],
                options: [0.0, 0.0, 2.0, 0.0],
            },
            QuadInstance {
                rect: [1.0, 0.0, 2.0, 1.0],
                clip: [0.0, 0.0, 2.0, 1.0],
                color: FP16_PROBE_RIGHT,
                source: [0.0; 4],
                options: [0.0, 0.0, 2.0, 0.0],
            },
        ];
        let src_vbuf = self.create_vertex_buffer(bytemuck::cast_slice(&src_instances));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("fp16 probe write"),
            });
        {
            let mut pass = begin_pass(
                &mut encoder,
                &source.view,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            pass.set_pipeline(quad_fp16);
            pass.set_bind_group(0, &screen_src.1, &[]);
            pass.set_bind_group(1, &self.fallback_texture.texture_bind_group, &[]);
            pass.set_vertex_buffer(0, src_vbuf.slice(..));
            pass.draw(0..6, 0..2);
        }
        let sub1 = self.queue.submit([encoder.finish()]);
        let src_bytes = self.read_texture_bytes(&source.texture, 8, Some(sub1))?;
        let left_actual = decode_rgba16f_pixel(src_bytes[0..8].try_into().unwrap());
        let right_actual = decode_rgba16f_pixel(src_bytes[8..16].try_into().unwrap());
        if !verify_fp16_sample(left_actual, FP16_PROBE_LEFT)
            || !verify_fp16_sample(right_actual, FP16_PROBE_RIGHT)
        {
            return Ok(false);
        }

        // Step 2: Populate 1x1 target with signed translucent DST, then blend
        // linearly interpolated midpoint of source at opacity 0.5 via premul over.
        let screen_dst = self.create_uniform_bind_group(&ScreenUniform {
            size: [1.0, 1.0, 0.0, 0.0],
        });
        let dst_seed = QuadInstance {
            rect: [0.0, 0.0, 1.0, 1.0],
            clip: [0.0, 0.0, 1.0, 1.0],
            color: FP16_PROBE_DST,
            source: [0.0; 4],
            options: [0.0, 0.0, 2.0, 0.0],
        };
        let blend_inst = QuadInstance {
            rect: [0.0, 0.0, 1.0, 1.0],
            clip: [0.0, 0.0, 1.0, 1.0],
            color: [FP16_PROBE_OPACITY; 4],
            source: [0.0, 0.0, 2.0, 1.0],
            options: [2.0, 0.0, 2.0, 0.0],
        };
        let seed_vbuf = self.create_vertex_buffer(bytemuck::bytes_of(&dst_seed));
        let blend_vbuf = self.create_vertex_buffer(bytemuck::bytes_of(&blend_inst));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("fp16 probe blend"),
            });
        {
            let mut pass = begin_pass(
                &mut encoder,
                &target.view,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            pass.set_pipeline(quad_fp16);
            pass.set_bind_group(0, &screen_dst.1, &[]);
            pass.set_bind_group(1, &self.fallback_texture.texture_bind_group, &[]);
            pass.set_vertex_buffer(0, seed_vbuf.slice(..));
            pass.draw(0..6, 0..1);

            pass.set_bind_group(1, &source.texture_bind_group, &[]);
            pass.set_vertex_buffer(0, blend_vbuf.slice(..));
            pass.draw(0..6, 0..1);
        }
        let sub2 = self.queue.submit([encoder.finish()]);
        let blended_bytes = self.read_texture_bytes(&target.texture, 8, Some(sub2))?;
        let actual = decode_rgba16f_pixel(blended_bytes[0..8].try_into().unwrap());
        Ok(verify_fp16_sample(actual, FP16_PROBE_EXPECTED_BLENDED))
    }

    /// Renders `evaluated` onto the Vulkan working target (`Rgba8Unorm` or
    /// `Rgba16Float`), runs present/color encode when needed, and reads back
    /// tightly packed RGBA8 pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn render_to_rgba8(
        &mut self,
        evaluated: &EvaluatedScene,
        viewport: [u32; 2],
        color_mode: ColorSpaceMode,
        output_transform: &OutputColorTransform,
        budget: QualityBudget,
        overrides: AccessibilityOverrides,
        background: ColorRgba,
        atlas: &mut TextureAtlas,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
        frame: &FrameInputs,
    ) -> anyhow::Result<(Vec<u8>, FramePassTimings)> {
        self.render_to_rgba8_with_pass3d(
            evaluated,
            viewport,
            color_mode,
            output_transform,
            budget,
            overrides,
            background,
            atlas,
            external_surfaces,
            frame,
            &Pass3dFrame::empty(overrides),
            None,
        )
    }

    /// [`Self::render_to_rgba8`] with the custom material shaders, resource
    /// textures and pointer that meshes and custom material passes use.
    #[allow(clippy::too_many_arguments)]
    pub fn render_to_rgba8_with_pass3d(
        &mut self,
        evaluated: &EvaluatedScene,
        viewport: [u32; 2],
        color_mode: ColorSpaceMode,
        output_transform: &OutputColorTransform,
        budget: QualityBudget,
        overrides: AccessibilityOverrides,
        background: ColorRgba,
        atlas: &mut TextureAtlas,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
        frame: &FrameInputs,
        pass3d_frame: &Pass3dFrame<'_>,
        wave_plan: Option<&crate::wave_field::WaveUpdatePlan>,
    ) -> anyhow::Result<(Vec<u8>, FramePassTimings)> {
        let [width, height] = viewport;
        #[allow(clippy::disallowed_methods)]
        let frame_start = Instant::now();
        let mut timings = FramePassTimings::default();

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("seeddesk tier2 frame"),
            });
        let use_fp16 = self.encode_working_passes(
            evaluated,
            viewport,
            color_mode,
            budget,
            overrides,
            background,
            atlas,
            external_surfaces,
            frame,
            &mut encoder,
            pass3d_frame,
            wave_plan,
        )?;

        // The working target holds premultiplied colour; the present pass
        // hands back the straight-alpha output every tier returns.
        let present = {
            self.ensure_present_pipeline(wgpu::TextureFormat::Rgba8Unorm);
            self.ensure_encode_luts(output_transform);
            let present = self.scratch_texture(
                width,
                height,
                wgpu::TextureFormat::Rgba8Unorm,
                "seeddesk present target",
            );
            self.encode_present_with_cached_pipeline(
                &mut encoder,
                viewport,
                use_fp16,
                output_transform,
                &present.view,
                wgpu::TextureFormat::Rgba8Unorm,
            );
            present
        };

        let sub = self.queue.submit([encoder.finish()]);
        let pixels = self.read_texture_bytes(&present.texture, 4, Some(sub))?;

        #[allow(clippy::disallowed_methods)]
        {
            timings.total_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            timings.shell_us = timings.total_us;
        }
        Ok((pixels, timings))
    }

    /// Encodes all dirty atlas/tile updates, offscreen composition/blur/effect
    /// passes, and the final present pass directly into `target_view`
    /// (`target_format`) on the caller's `encoder` with zero CPU readback,
    /// zero staging readback buffers, and zero `device.poll(Wait)`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_into_target_view(
        &mut self,
        evaluated: &EvaluatedScene,
        viewport: [u32; 2],
        color_mode: ColorSpaceMode,
        output_transform: &OutputColorTransform,
        budget: QualityBudget,
        overrides: AccessibilityOverrides,
        background: ColorRgba,
        atlas: &mut TextureAtlas,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
        frame: &FrameInputs,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        encoder: &mut wgpu::CommandEncoder,
    ) -> anyhow::Result<FramePassTimings> {
        self.encode_into_target_view_with_pass3d(
            evaluated,
            viewport,
            color_mode,
            output_transform,
            budget,
            overrides,
            background,
            atlas,
            external_surfaces,
            frame,
            target_view,
            target_format,
            encoder,
            &Pass3dFrame::empty(overrides),
            None,
        )
    }

    /// [`Self::encode_into_target_view`] with the custom material shaders,
    /// resource textures and pointer that meshes and custom material passes
    /// use: the same zero-readback encode into the caller's target.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_into_target_view_with_pass3d(
        &mut self,
        evaluated: &EvaluatedScene,
        viewport: [u32; 2],
        color_mode: ColorSpaceMode,
        output_transform: &OutputColorTransform,
        budget: QualityBudget,
        overrides: AccessibilityOverrides,
        background: ColorRgba,
        atlas: &mut TextureAtlas,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
        frame: &FrameInputs,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        encoder: &mut wgpu::CommandEncoder,
        pass3d_frame: &Pass3dFrame<'_>,
        wave_plan: Option<&crate::wave_field::WaveUpdatePlan>,
    ) -> anyhow::Result<FramePassTimings> {
        #[allow(clippy::disallowed_methods)]
        let frame_start = Instant::now();
        let mut timings = FramePassTimings::default();

        let use_fp16 = self.encode_working_passes(
            evaluated,
            viewport,
            color_mode,
            budget,
            overrides,
            background,
            atlas,
            external_surfaces,
            frame,
            encoder,
            pass3d_frame,
            wave_plan,
        )?;

        self.ensure_present_pipeline(target_format);
        self.ensure_encode_luts(output_transform);
        self.encode_present_with_cached_pipeline(
            encoder,
            viewport,
            use_fp16,
            output_transform,
            target_view,
            target_format,
        );

        #[allow(clippy::disallowed_methods)]
        {
            timings.total_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            timings.shell_us = timings.total_us;
        }
        Ok(timings)
    }

    /// Presents the already-rendered GPU working target directly into
    /// `target_view` (`target_format`) on an idle frame without re-running scene
    /// passes. Returns `false` if no matching working target exists yet.
    pub fn encode_present_cached_working(
        &mut self,
        viewport: [u32; 2],
        color_mode: ColorSpaceMode,
        output_transform: &OutputColorTransform,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        encoder: &mut wgpu::CommandEncoder,
    ) -> bool {
        let [width, height] = viewport;
        let use_fp16 = color_mode == ColorSpaceMode::LinearFp16 && self.fp16_supported;
        let expected_format = if use_fp16 {
            wgpu::TextureFormat::Rgba16Float
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let owner = self.render_target_key;
        let key = (width, height, expected_format);
        let Some(index) = self
            .working_targets
            .iter()
            .position(|e| e.owner == owner && e.key == key)
        else {
            return false;
        };
        self.working_tick += 1;
        self.working_targets[index].last_used = self.working_tick;
        self.current_working = Some(index);
        self.ensure_present_pipeline(target_format);
        self.ensure_encode_luts(output_transform);
        self.encode_present_with_cached_pipeline(
            encoder,
            viewport,
            use_fp16,
            output_transform,
            target_view,
            target_format,
        );
        true
    }

    fn ensure_present_pipeline(&mut self, format: wgpu::TextureFormat) {
        self.present_pipelines.entry(format).or_insert_with(|| {
            make_builtin_pipeline(
                &self.device,
                &self.present_layout,
                &self.present_shader,
                BuiltinShader::Present,
                &[],
                format,
                None,
            )
        });
    }

    fn ensure_encode_luts(&mut self, transform: &OutputColorTransform) {
        let Some(luts) = &transform.encode_luts else {
            return;
        };
        if self
            .encode_lut_group
            .as_ref()
            .is_some_and(|(cached, _)| cached == luts)
        {
            return;
        }
        self.texture_allocations.fetch_add(1, Ordering::Relaxed);
        let group =
            create_encode_lut_group(&self.device, &self.queue, &self.lut_layout, Some(luts));
        self.encode_lut_group = Some((luts.clone(), group));
    }

    fn encode_present_with_cached_pipeline(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        viewport: [u32; 2],
        use_fp16: bool,
        output_transform: &OutputColorTransform,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
    ) {
        let working = self.working();
        let pipeline = self
            .present_pipelines
            .get(&target_format)
            .expect("present pipeline ensured above");
        let lut_group = match (&output_transform.encode_luts, &self.encode_lut_group) {
            (Some(luts), Some((cached, group))) if cached == luts => group,
            _ => &self.identity_lut_group,
        };
        let present_u = self.create_uniform_bind_group(&PresentUniform::for_output(
            viewport,
            use_fp16,
            output_transform,
        ));
        let mut pass = begin_pass(
            encoder,
            target_view,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        );
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &present_u.1, &[]);
        pass.set_bind_group(1, &working.texture_bind_group, &[]);
        pass.set_bind_group(2, lut_group, &[]);
        pass.draw(0..6, 0..1);
    }

    /// Encodes all scene draw passes (atlas sync, quads, SDF boxes, effects,
    /// and backdrop blurs) into the current render target's working target on `encoder`.
    /// Returns `true` when the working target uses linear FP16.
    #[allow(clippy::too_many_arguments)]
    fn encode_working_passes(
        &mut self,
        evaluated: &EvaluatedScene,
        viewport: [u32; 2],
        color_mode: ColorSpaceMode,
        budget: QualityBudget,
        overrides: AccessibilityOverrides,
        background: ColorRgba,
        atlas: &mut TextureAtlas,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
        frame: &FrameInputs,
        encoder: &mut wgpu::CommandEncoder,
        pass3d_frame: &Pass3dFrame<'_>,
        wave_plan: Option<&crate::wave_field::WaveUpdatePlan>,
    ) -> anyhow::Result<bool> {
        let [width, height] = viewport;
        ensure!(
            width > 0 && height > 0,
            "viewport dimensions must be positive"
        );
        let limit = self.device.limits().max_texture_dimension_2d;
        ensure!(
            width <= limit && height <= limit,
            "viewport {width}x{height} exceeds device texture limit {limit}"
        );

        let use_fp16 = color_mode == ColorSpaceMode::LinearFp16 && self.fp16_supported;
        let working_format = if use_fp16 {
            wgpu::TextureFormat::Rgba16Float
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let linear_flag = if use_fp16 { 1.0 } else { 0.0 };
        self.pipelines.begin_frame(drop);

        let vector_regions = cache_scene_vectors(evaluated, atlas, self.scale_percent);
        self.sync_atlas(atlas);

        self.ensure_working_target(width, height, working_format);
        self.sync_surface_uploads(evaluated, external_surfaces);

        let LoweredScene {
            quads,
            sdfs,
            ops,
            custom_plans,
            has_mesh,
            needed_resources,
        } = {
            let external_gpu = &self.external_gpu_textures;
            let uploaded = &self.surface_uploads;
            lower_scene(
                evaluated,
                viewport,
                use_fp16,
                self.scale_percent,
                budget,
                overrides,
                atlas,
                &vector_regions,
                pass3d_frame,
                |id| {
                    if let Some(gpu_ext) = external_gpu.get(&id) {
                        return Some(ResolvedSurface {
                            width: gpu_ext.width,
                            height: gpu_ext.height,
                            alpha: gpu_ext.alpha,
                            y_inverted: gpu_ext.y_inverted,
                            is_gpu: true,
                        });
                    }
                    let ext = external_surfaces.get(&id)?;
                    uploaded.contains_key(&id).then_some(ResolvedSurface {
                        width: ext.width,
                        height: ext.height,
                        alpha: ext.alpha,
                        y_inverted: false,
                        is_gpu: false,
                    })
                },
            )
        };

        for op in &ops {
            match op {
                BatchOp::Effect { effect, .. } => {
                    self.ensure_pipeline(PipelineKey::Effect(*effect, use_fp16), None)?;
                }
                BatchOp::WaveField { .. } => {
                    self.ensure_pipeline(PipelineKey::WaveStep, None)?;
                    self.ensure_pipeline(PipelineKey::WaveDisplay(use_fp16), None)?;
                }
                BatchOp::Optics { .. } => {
                    self.ensure_pipeline(PipelineKey::OpticsRibbon, None)?;
                    self.ensure_pipeline(PipelineKey::OpticsStroke, None)?;
                }
                BatchOp::ContourChart { .. } => {
                    self.ensure_pipeline(PipelineKey::ContourChart(use_fp16), None)?;
                }
                BatchOp::MagneticField { .. } => {
                    self.ensure_pipeline(PipelineKey::MagneticFilings(use_fp16), None)?;
                    self.ensure_pipeline(PipelineKey::MagneticFlux(use_fp16), None)?;
                }
                _ => {}
            }
        }
        if has_mesh {
            self.ensure_pipeline(PipelineKey::Mesh(use_fp16), None)?;
            self.ensure_depth_target(viewport);
        }
        self.prune_material_pipelines(pass3d_frame);
        for plan in &custom_plans {
            let key = PipelineKey::Material(plan.shader.shader_id, plan.shader.generation);
            if let Err(error) = self.ensure_pipeline(key, Some(plan.shader)) {
                // The pass is skipped; the rest of the frame still draws.
                tracing::warn!(error = %error, "custom material pass skipped");
            }
            if let Some(id) = plan.ping_pong {
                self.ensure_ping_pong(id, plan.target_size);
            }
        }
        self.sync_resource_textures(pass3d_frame.resources, &needed_resources);
        let mut ping_pong = std::mem::take(&mut self.ping_pong);
        let mut wave_fields = std::mem::take(&mut self.wave_fields);
        let mut wave_plan_applied = false;

        let screen_bg = self.create_uniform_bind_group(&ScreenUniform {
            size: [width as f32, height as f32, 0.0, linear_flag],
        });
        let quad_vbuf =
            (!quads.is_empty()).then(|| self.create_vertex_buffer(bytemuck::cast_slice(&quads)));
        let sdf_vbuf =
            (!sdfs.is_empty()).then(|| self.create_vertex_buffer(bytemuck::cast_slice(&sdfs)));

        let clear_color = if use_fp16 {
            let lin = crate::color::encoded_straight_to_linear_premul(background.0.map(f64::from));
            wgpu::Color {
                r: lin[0],
                g: lin[1],
                b: lin[2],
                a: lin[3],
            }
        } else {
            wgpu::Color {
                r: f64::from(background.0[0]),
                g: f64::from(background.0[1]),
                b: f64::from(background.0[2]),
                a: f64::from(background.0[3]),
            }
        };

        let working = self.working();

        drop(begin_pass(
            encoder,
            &working.view,
            wgpu::LoadOp::Clear(clear_color),
        ));

        let quad_pipeline = if use_fp16 {
            self.quad_pipeline_fp16.as_ref().unwrap()
        } else {
            &self.quad_pipeline_rgba8
        };
        let sdf_pipeline = if use_fp16 {
            self.sdf_pipeline_fp16.as_ref().unwrap()
        } else {
            &self.sdf_pipeline_rgba8
        };
        let blur_replace = if use_fp16 {
            self.blur_pipeline_fp16_replace.as_ref().unwrap()
        } else {
            &self.blur_pipeline_rgba8_replace
        };
        let blur_blend = if use_fp16 {
            self.blur_pipeline_fp16_blend.as_ref().unwrap()
        } else {
            &self.blur_pipeline_rgba8_blend
        };

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum ActivePassPipeline {
            Quad,
            Sdf,
        }

        // The open group layers, innermost last; each op draws into the
        // innermost one, or the working target when none is open.
        let mut layers: Vec<Arc<GpuTexture>> = Vec::new();
        let mut cursor = 0;
        while cursor < ops.len() {
            let target: &GpuTexture = layers.last().map_or(working, |layer| layer.as_ref());
            match ops[cursor] {
                BatchOp::LayerBegin(_) => {
                    // Full-attachment load-op clear avoids shading a partial clear draw.
                    let layer =
                        self.scratch_texture(width, height, working_format, "seeddesk group layer");
                    drop(begin_pass(
                        encoder,
                        &layer.view,
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    ));
                    layers.push(layer);
                    cursor += 1;
                }
                BatchOp::LayerEnd { quad } => {
                    let layer = layers.pop().expect("every group layer closes once");
                    let parent: &GpuTexture = layers.last().map_or(working, |layer| layer.as_ref());
                    let mut pass = begin_pass(encoder, &parent.view, wgpu::LoadOp::Load);
                    pass.set_bind_group(0, &screen_bg.1, &[]);
                    pass.set_pipeline(quad_pipeline);
                    pass.set_vertex_buffer(
                        0,
                        quad_vbuf
                            .as_ref()
                            .expect("the layer's quad is in the buffer")
                            .slice(..),
                    );
                    pass.set_bind_group(1, &layer.texture_bind_group, &[]);
                    pass.draw(0..6, quad..quad + 1);
                    drop(pass);
                    cursor += 1;
                }
                BatchOp::Quads { .. } | BatchOp::SdfBoxes { .. } => {
                    let mut pass = begin_pass(encoder, &target.view, wgpu::LoadOp::Load);
                    pass.set_bind_group(0, &screen_bg.1, &[]);
                    let mut active_pipe: Option<ActivePassPipeline> = None;
                    while cursor < ops.len() {
                        match ops[cursor] {
                            BatchOp::Quads {
                                first,
                                end,
                                texture,
                            } => {
                                if active_pipe != Some(ActivePassPipeline::Quad) {
                                    pass.set_pipeline(quad_pipeline);
                                    pass.set_vertex_buffer(
                                        0,
                                        quad_vbuf.as_ref().unwrap().slice(..),
                                    );
                                    active_pipe = Some(ActivePassPipeline::Quad);
                                }
                                let tex_bg = match texture {
                                    TextureRef::AtlasPage(p) => {
                                        self.atlas_pages.get(p).and_then(|o| o.as_ref()).map_or(
                                            &self.fallback_texture.texture_bind_group,
                                            |page| &page.gpu.texture_bind_group,
                                        )
                                    }
                                    TextureRef::External(sid) => {
                                        self.surface_uploads.get(&sid).map_or(
                                            &self.fallback_texture.texture_bind_group,
                                            |u| &u.texture.texture_bind_group,
                                        )
                                    }
                                    TextureRef::ExternalGpu(sid) => {
                                        self.external_gpu_textures.get(&sid).map_or(
                                            &self.fallback_texture.texture_bind_group,
                                            |b| &b.texture_bind_group,
                                        )
                                    }
                                };
                                pass.set_bind_group(1, tex_bg, &[]);
                                pass.draw(0..6, first..end);
                            }
                            BatchOp::SdfBoxes { first, end } => {
                                if active_pipe != Some(ActivePassPipeline::Sdf) {
                                    pass.set_pipeline(sdf_pipeline);
                                    pass.set_vertex_buffer(0, sdf_vbuf.as_ref().unwrap().slice(..));
                                    active_pipe = Some(ActivePassPipeline::Sdf);
                                }
                                pass.draw(0..6, first..end);
                            }
                            BatchOp::BackdropBlur(_)
                            | BatchOp::Effect { .. }
                            | BatchOp::Mesh { .. }
                            | BatchOp::CustomPass { .. }
                            | BatchOp::WaveField { .. }
                            | BatchOp::Optics { .. }
                            | BatchOp::ContourChart { .. }
                            | BatchOp::MagneticField { .. }
                            | BatchOp::LayerBegin(_)
                            | BatchOp::LayerEnd { .. } => break,
                        }
                        cursor += 1;
                    }
                }
                BatchOp::Mesh { node, opacity } => {
                    let node = &evaluated.nodes[node];
                    if let Some(depth) = self.current_depth.and_then(|i| self.depth_targets.get(i))
                    {
                        self.encode_mesh(
                            encoder,
                            target,
                            &depth.view,
                            node,
                            opacity,
                            use_fp16,
                            viewport,
                            clip_to_viewport(node.clip, viewport),
                            budget,
                            pass3d_frame,
                        );
                    }
                    cursor += 1;
                }
                BatchOp::CustomPass {
                    node,
                    plan,
                    opacity,
                } => {
                    let node = &evaluated.nodes[node];
                    self.encode_custom_pass(
                        encoder,
                        target,
                        CustomPassDraw {
                            plan: &custom_plans[plan],
                            opacity: opacity.clamp(0.0, 1.0),
                            clip: clip_to_viewport(node.clip, viewport),
                            viewport,
                            linear_flag,
                            use_fp16,
                            screen_group: &screen_bg.1,
                        },
                        &mut ping_pong,
                        frame,
                        pass3d_frame,
                    );
                    cursor += 1;
                }
                BatchOp::Effect {
                    node,
                    effect,
                    still,
                    plain,
                    opacity,
                } => {
                    let node = &evaluated.nodes[node];
                    self.encode_effect(
                        encoder,
                        target,
                        working_format,
                        EffectDraw {
                            node,
                            opacity,
                            effect,
                            still,
                            plain,
                            viewport,
                            use_fp16,
                            clip: clip_to_viewport(node.clip, viewport),
                        },
                        frame,
                    );
                    cursor += 1;
                }
                BatchOp::WaveField { node, opacity } => {
                    let node = &evaluated.nodes[node];
                    if let Some(plan) = wave_plan {
                        self.encode_wave_field(
                            encoder,
                            target,
                            node,
                            opacity,
                            viewport,
                            use_fp16,
                            plan,
                            &mut wave_fields,
                            &mut wave_plan_applied,
                        );
                    }
                    cursor += 1;
                }
                BatchOp::Optics { node, opacity } => {
                    let node = &evaluated.nodes[node];
                    self.encode_optics(
                        encoder,
                        target,
                        node,
                        opacity,
                        viewport,
                        linear_flag,
                        quad_pipeline,
                        &screen_bg.1,
                    );
                    cursor += 1;
                }
                BatchOp::ContourChart { node, opacity } => {
                    let node = &evaluated.nodes[node];
                    self.encode_contour_chart(encoder, target, node, opacity, viewport, use_fp16);
                    cursor += 1;
                }
                BatchOp::MagneticField { node, opacity } => {
                    let node = &evaluated.nodes[node];
                    self.encode_magnetic_field(encoder, target, node, opacity, viewport, use_fp16);
                    cursor += 1;
                }
                BatchOp::BackdropBlur(blur_op) => {
                    let ds = budget.blur_downsample.max(1);
                    let bw = (width / ds).max(1);
                    let bh = (height / ds).max(1);
                    let scratch_src =
                        self.scratch_texture(width, height, working_format, "blur copy src");
                    encoder.copy_texture_to_texture(
                        target.texture.as_image_copy(),
                        scratch_src.texture.as_image_copy(),
                        wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                    );
                    let scratch_h = self.scratch_texture(bw, bh, working_format, "blur horiz");
                    let horiz_u = self.create_uniform_bind_group(&BlurUniform::horizontal(
                        [bw, bh],
                        viewport,
                        linear_flag,
                        &blur_op,
                    ));
                    {
                        let mut pass = begin_pass(
                            encoder,
                            &scratch_h.view,
                            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        );
                        pass.set_pipeline(blur_replace);
                        pass.set_bind_group(0, &horiz_u.1, &[]);
                        pass.set_bind_group(1, &scratch_src.sampled_bind_group, &[]);
                        pass.draw(0..6, 0..1);
                    }
                    let vert_u = self.create_uniform_bind_group(&BlurUniform::vertical(
                        viewport,
                        [bw, bh],
                        ds,
                        linear_flag,
                        &blur_op,
                    ));
                    {
                        let mut pass = begin_pass(encoder, &target.view, wgpu::LoadOp::Load);
                        pass.set_pipeline(blur_blend);
                        pass.set_bind_group(0, &vert_u.1, &[]);
                        pass.set_bind_group(1, &scratch_h.sampled_bind_group, &[]);
                        pass.draw(0..6, 0..1);
                    }
                    cursor += 1;
                }
            }
        }
        debug_assert!(layers.is_empty(), "every group layer closes");
        self.ping_pong = ping_pong;
        self.wave_fields = wave_fields;

        Ok(use_fp16)
    }

    fn create_wave_field_state(&self, sim_size: [u32; 2]) -> WaveFieldGpuState {
        let [w, h] = sim_size;
        let make_state_tex = |label: &str| {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            (texture, view)
        };
        let (state0, view0) = make_state_tex("seeddesk wave state 0");
        let (state1, view1) = make_state_tex("seeddesk wave state 1");
        let mask_texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("seeddesk wave wall mask"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let mask_view = mask_texture.create_view(&Default::default());
        self.texture_allocations.fetch_add(3, Ordering::Relaxed);

        let make_step_bg = |state_view: &wgpu::TextureView| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("seeddesk wave step textures"),
                layout: &self.dual_texture_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(state_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&mask_view),
                    },
                ],
            })
        };
        let make_display_bg = |state_view: &wgpu::TextureView| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("seeddesk wave display texture"),
                layout: &self.texture_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(state_view),
                }],
            })
        };
        let step_bind_groups = [make_step_bg(&view0), make_step_bg(&view1)];
        let display_bind_groups = [make_display_bg(&view0), make_display_bg(&view1)];
        WaveFieldGpuState {
            sim_size,
            _state_textures: [state0, state1],
            state_views: [view0, view1],
            _mask_texture: mask_texture,
            mask_view,
            step_bind_groups,
            display_bind_groups,
            read: 0,
        }
    }

    fn rasterize_wave_mask(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        wf: &WaveFieldGpuState,
        wall_cells: &[[u32; 4]],
    ) {
        let [sw, sh] = wf.sim_size;
        let sim_w = sw as f32;
        let sim_h = sh as f32;
        if wall_cells.is_empty() {
            drop(begin_pass(
                encoder,
                &wf.mask_view,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            ));
            return;
        }
        let quads: Vec<QuadInstance> = wall_cells
            .iter()
            .map(|&[l, t, r, b]| QuadInstance {
                rect: [l as f32, t as f32, r as f32, b as f32],
                clip: [0.0, 0.0, sim_w, sim_h],
                color: [1.0, 1.0, 1.0, 1.0],
                source: [0.0; 4],
                options: [0.0, 0.0, 0.0, 0.0],
            })
            .collect();
        let screen_bg = self.create_uniform_bind_group(&ScreenUniform {
            size: [sim_w, sim_h, 0.0, 0.0],
        });
        let vbuf = self.create_vertex_buffer(bytemuck::cast_slice(&quads));
        let mut pass = begin_pass(
            encoder,
            &wf.mask_view,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        );
        pass.set_pipeline(&self.quad_pipeline_rgba8_replace);
        pass.set_bind_group(0, &screen_bg.1, &[]);
        pass.set_bind_group(1, &self.fallback_texture.texture_bind_group, &[]);
        pass.set_vertex_buffer(0, vbuf.slice(..));
        pass.draw(0..6, 0..quads.len() as u32);
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_wave_field(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &GpuTexture,
        node: &seeddesk_scene::EvaluatedNode,
        opacity: f32,
        viewport: [u32; 2],
        use_fp16: bool,
        plan: &crate::wave_field::WaveUpdatePlan,
        wave_fields: &mut BTreeMap<u64, WaveFieldGpuState>,
        wave_plan_applied: &mut bool,
    ) {
        if node.id != plan.node_id {
            return;
        }
        let (Some(step_pipeline), Some(display_pipeline)) = (
            self.pipelines.get(&PipelineKey::WaveStep),
            self.pipelines.get(&PipelineKey::WaveDisplay(use_fp16)),
        ) else {
            return;
        };
        let Some(active) = crate::wave_field::active_from_node(node, viewport, opacity) else {
            return;
        };

        let needs_alloc = wave_fields
            .get(&self.render_target_key)
            .is_none_or(|wf| wf.sim_size != plan.sim_size);
        if needs_alloc {
            wave_fields.insert(
                self.render_target_key,
                self.create_wave_field_state(plan.sim_size),
            );
        }
        let wf = wave_fields
            .get_mut(&self.render_target_key)
            .expect("wave field state allocated");

        if !*wave_plan_applied {
            *wave_plan_applied = true;
            if needs_alloc || plan.init {
                self.rasterize_wave_mask(encoder, wf, &plan.wall_cells);
                let init_u = self.create_uniform_bind_group(&crate::wave_field::step_uniform(
                    plan.sim_size,
                    plan.hz,
                    &active,
                    crate::wave_field::STEP_MODE_INIT,
                ));
                let mut pass = begin_pass(
                    encoder,
                    &wf.state_views[0],
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                );
                pass.set_pipeline(step_pipeline);
                pass.set_bind_group(0, &init_u.1, &[]);
                pass.set_bind_group(1, &wf.step_bind_groups[1], &[]);
                pass.draw(0..6, 0..1);
                wf.read = 0;
            } else {
                if plan.reset_before_walls {
                    let write = 1 - wf.read;
                    let clear_u = self.create_uniform_bind_group(&crate::wave_field::step_uniform(
                        plan.sim_size,
                        plan.hz,
                        &active,
                        crate::wave_field::STEP_MODE_CLEAR_WAVES,
                    ));
                    let mut pass = begin_pass(
                        encoder,
                        &wf.state_views[write],
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    );
                    pass.set_pipeline(step_pipeline);
                    pass.set_bind_group(0, &clear_u.1, &[]);
                    pass.set_bind_group(1, &wf.step_bind_groups[wf.read], &[]);
                    pass.draw(0..6, 0..1);
                    wf.read = write;
                } else if plan.steps_before_walls > 0 {
                    let adv_u = self.create_uniform_bind_group(&crate::wave_field::step_uniform(
                        plan.sim_size,
                        plan.hz,
                        &active,
                        crate::wave_field::STEP_MODE_ADVANCE,
                    ));
                    for _ in 0..plan.steps_before_walls {
                        let write = 1 - wf.read;
                        let mut pass = begin_pass(
                            encoder,
                            &wf.state_views[write],
                            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        );
                        pass.set_pipeline(step_pipeline);
                        pass.set_bind_group(0, &adv_u.1, &[]);
                        pass.set_bind_group(1, &wf.step_bind_groups[wf.read], &[]);
                        pass.draw(0..6, 0..1);
                        wf.read = write;
                    }
                }
                if plan.displace {
                    self.rasterize_wave_mask(encoder, wf, &plan.wall_cells);
                    let write = 1 - wf.read;
                    let disp_u = self.create_uniform_bind_group(&crate::wave_field::step_uniform(
                        plan.sim_size,
                        plan.hz,
                        &active,
                        crate::wave_field::STEP_MODE_DISPLACE,
                    ));
                    let mut pass = begin_pass(
                        encoder,
                        &wf.state_views[write],
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    );
                    pass.set_pipeline(step_pipeline);
                    pass.set_bind_group(0, &disp_u.1, &[]);
                    pass.set_bind_group(1, &wf.step_bind_groups[wf.read], &[]);
                    pass.draw(0..6, 0..1);
                    wf.read = write;
                }
            }
        }

        let disp_u = self.create_uniform_bind_group(&crate::wave_field::display_uniform(
            viewport,
            use_fp16,
            &active,
            plan.sim_size,
            plan.fraction,
        ));
        let mut pass = begin_pass(encoder, &target.view, wgpu::LoadOp::Load);
        pass.set_pipeline(display_pipeline);
        pass.set_bind_group(0, &disp_u.1, &[]);
        pass.set_bind_group(1, &wf.display_bind_groups[wf.read], &[]);
        pass.draw(0..6, 0..1);
    }

    fn encode_contour_chart(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &GpuTexture,
        node: &seeddesk_scene::EvaluatedNode,
        opacity: f32,
        viewport: [u32; 2],
        use_fp16: bool,
    ) {
        let Some(pipeline) = self.pipelines.get(&PipelineKey::ContourChart(use_fp16)) else {
            return;
        };
        let Some(active) = crate::contour_chart::active_from_node(node, viewport, opacity) else {
            return;
        };
        let uniform = self.create_uniform_bind_group(&crate::contour_chart::chart_uniform(
            viewport, use_fp16, &active,
        ));
        let mut pass = begin_pass(encoder, &target.view, wgpu::LoadOp::Load);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &uniform.1, &[]);
        pass.draw(0..6, 0..1);
    }

    fn encode_magnetic_field(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &GpuTexture,
        node: &seeddesk_scene::EvaluatedNode,
        opacity: f32,
        viewport: [u32; 2],
        use_fp16: bool,
    ) {
        let Some(filings_pipeline) = self.pipelines.get(&PipelineKey::MagneticFilings(use_fp16))
        else {
            return;
        };
        let Some(active) = crate::magnetic_field::active_from_node(node, viewport, opacity) else {
            return;
        };
        let filings_u = self.create_uniform_bind_group(&crate::magnetic_field::filings_uniform(
            viewport, use_fp16, &active,
        ));
        {
            let mut pass = begin_pass(encoder, &target.view, wgpu::LoadOp::Load);
            pass.set_pipeline(filings_pipeline);
            pass.set_bind_group(0, &filings_u.1, &[]);
            pass.draw(0..6, 0..1);
        }

        let Some(flux_pipeline) = self.pipelines.get(&PipelineKey::MagneticFlux(use_fp16)) else {
            return;
        };
        let vertices = crate::magnetic_field::build_flux_ribbons(&active);
        if vertices.is_empty() {
            return;
        }
        let flux_u = self.create_uniform_bind_group(&crate::magnetic_field::flux_uniform(
            viewport, use_fp16, &active,
        ));
        let vbuf = self.create_vertex_buffer(bytemuck::cast_slice(&vertices));
        let mut pass = begin_pass(encoder, &target.view, wgpu::LoadOp::Load);
        pass.set_pipeline(flux_pipeline);
        pass.set_bind_group(0, &flux_u.1, &[]);
        pass.set_vertex_buffer(0, vbuf.slice(..));
        pass.draw(0..vertices.len() as u32, 0..1);
    }

    pub fn effect_pipeline_count(&self) -> usize {
        self.pipelines
            .count_matching(|k| matches!(k, PipelineKey::Effect(..)))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_optics(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        working: &GpuTexture,
        node: &seeddesk_scene::EvaluatedNode,
        opacity: f32,
        viewport: [u32; 2],
        linear_flag: f32,
        quad_pipeline: &wgpu::RenderPipeline,
        screen_group: &wgpu::BindGroup,
    ) {
        let (Some(ribbon_pipeline), Some(stroke_pipeline)) = (
            self.pipelines.get(&PipelineKey::OpticsRibbon),
            self.pipelines.get(&PipelineKey::OpticsStroke),
        ) else {
            return;
        };
        let Some(active) = crate::optics::active_from_node(node, viewport, opacity) else {
            return;
        };
        let geom = self
            .optics_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_build(&active);
        if geom.is_empty() {
            return;
        }
        let [width, height] = viewport;
        let scratch = self.scratch_texture(
            width,
            height,
            wgpu::TextureFormat::Rgba8Unorm,
            "seeddesk optics beams",
        );
        let uniform = crate::optics::optics_uniform(viewport, &active);
        let uniform_bg = self.create_uniform_bind_group(&uniform);
        let ribbon_vbuf = (!geom.ribbons.is_empty())
            .then(|| self.create_vertex_buffer(bytemuck::cast_slice(&geom.ribbons)));
        let stroke_vbuf = (!geom.strokes.is_empty())
            .then(|| self.create_vertex_buffer(bytemuck::cast_slice(&geom.strokes)));
        {
            let mut pass = begin_pass(
                encoder,
                &scratch.view,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            pass.set_bind_group(0, &uniform_bg.1, &[]);
            for &batch in &geom.batches {
                match batch {
                    crate::optics::OpticsDrawBatch::Ribbons { first, end } => {
                        if let Some(vbuf) = ribbon_vbuf.as_ref() {
                            pass.set_pipeline(ribbon_pipeline);
                            pass.set_vertex_buffer(0, vbuf.slice(..));
                            pass.draw(first..end, 0..1);
                        }
                    }
                    crate::optics::OpticsDrawBatch::Strokes { first, end } => {
                        if let Some(vbuf) = stroke_vbuf.as_ref() {
                            pass.set_pipeline(stroke_pipeline);
                            pass.set_vertex_buffer(0, vbuf.slice(..));
                            pass.draw(0..6, first..end);
                        }
                    }
                }
            }
        }
        let quad = QuadInstance {
            rect: [0.0, 0.0, width as f32, height as f32],
            clip: active.clip,
            color: [1.0, 1.0, 1.0, active.opacity],
            source: [0.0, 0.0, width as f32, height as f32],
            options: [1.0, 0.0, linear_flag, 1.0],
        };
        let quad_vbuf = self.create_vertex_buffer(bytemuck::bytes_of(&quad));
        let mut pass = begin_pass(encoder, &working.view, wgpu::LoadOp::Load);
        pass.set_pipeline(quad_pipeline);
        pass.set_bind_group(0, screen_group, &[]);
        pass.set_bind_group(1, &scratch.texture_bind_group, &[]);
        pass.set_vertex_buffer(0, quad_vbuf.slice(..));
        pass.draw(0..6, 0..1);
    }

    /// Builds pipelines away from the drawing thread from now on, as
    /// `preparation` asks, requesting every built-in one at once.
    pub fn set_pipeline_preparation(&mut self, preparation: &PipelinePreparation) {
        if !preparation.in_background() {
            self.pipelines.stop_background();
            return;
        }
        if self.pipelines.is_background() {
            return;
        }
        match PipelineBuilder::spawn(preparation.thread_start_hook(), || ()) {
            Ok(builder) => self.pipelines.set_builder(Some(builder)),
            Err(error) => {
                tracing::warn!(error = %error, "no pipeline build thread; pipelines build on first use");
                return;
            }
        }
        let formats: &[bool] = if self.fp16_supported {
            &[false, true]
        } else {
            &[false]
        };
        self.request_pipeline(PipelineKey::WaveStep, None);
        self.request_pipeline(PipelineKey::OpticsRibbon, None);
        self.request_pipeline(PipelineKey::OpticsStroke, None);
        for &fp16 in formats {
            for effect in BuiltinEffect::ALL {
                self.request_pipeline(PipelineKey::Effect(effect, fp16), None);
            }
            self.request_pipeline(PipelineKey::Mesh(fp16), None);
            self.request_pipeline(PipelineKey::WaveDisplay(fp16), None);
            self.request_pipeline(PipelineKey::ContourChart(fp16), None);
            self.request_pipeline(PipelineKey::MagneticFilings(fp16), None);
            self.request_pipeline(PipelineKey::MagneticFlux(fp16), None);
        }
    }

    /// Requests a registered custom material's pipeline ahead of the frame
    /// that first draws it; without a build thread it is built then.
    pub fn prepare_material_pipeline(&mut self, shader: &RegisteredMaterialShader) {
        if self.pipelines.is_background() {
            self.request_pipeline(
                PipelineKey::Material(shader.shader_id, shader.generation),
                Some(shader),
            );
        }
    }

    /// Whether the last frame encoded left out a pipeline still building:
    /// it was drawn without that effect, and the next frame draws it again.
    pub fn frame_missed_pipelines(&self) -> bool {
        self.pipelines.frame_missed()
    }

    pub fn set_pipeline_waker(&mut self, waker: Option<PipelineWaker>) {
        self.pipelines.set_waker(waker);
    }

    /// Whether a frame left without a pipeline is woken for when it is
    /// ready, rather than kept animating.
    pub fn wakes_for_pipelines(&self) -> bool {
        self.pipelines.wakes()
    }

    /// Whether a frame in `color_mode` can draw `effect` now, requesting its
    /// pipeline (and a wake once it is built) when it cannot yet.
    pub(crate) fn effect_readiness(
        &mut self,
        effect: BuiltinEffect,
        color_mode: ColorSpaceMode,
    ) -> PipelineReadiness {
        let use_fp16 = color_mode == ColorSpaceMode::LinearFp16 && self.fp16_supported;
        let key = PipelineKey::Effect(effect, use_fp16);
        let (device, sdf_layout, effect_layout, dual_layout, mesh_shader) = (
            &self.device,
            &self.sdf_layout,
            &self.effect_layout,
            &self.dual_layout,
            &self.mesh_shader,
        );
        self.pipelines.readiness(
            key,
            || {
                let job = make_pipeline_job(
                    device,
                    sdf_layout,
                    effect_layout,
                    dual_layout,
                    mesh_shader,
                    None,
                );
                move |()| job.build(key).map_err(|e| format!("{e:#}"))
            },
            drop,
        )
    }

    pub fn pipelines_pending(&self) -> bool {
        self.pipelines.has_pending()
    }

    /// Waits for every pipeline requested so far and installs it. Tests and
    /// offline callers use it; a drawing thread never does.
    pub fn wait_for_pipelines(&mut self) {
        self.pipelines.wait_all(drop);
    }

    fn request_pipeline(&mut self, key: PipelineKey, material: Option<&RegisteredMaterialShader>) {
        let (device, sdf_layout, effect_layout, dual_layout, mesh_shader) = (
            &self.device,
            &self.sdf_layout,
            &self.effect_layout,
            &self.dual_layout,
            &self.mesh_shader,
        );
        self.pipelines.request(key, || {
            let job = make_pipeline_job(
                device,
                sdf_layout,
                effect_layout,
                dual_layout,
                mesh_shader,
                material,
            );
            move |()| job.build(key).map_err(|e| format!("{e:#}"))
        });
    }

    /// In background mode, pending or failed pipelines are skipped (setting frame_missed_pipelines)
    /// instead of failing the frame.
    fn ensure_pipeline(
        &mut self,
        key: PipelineKey,
        material: Option<&RegisteredMaterialShader>,
    ) -> anyhow::Result<()> {
        let (device, sdf_layout, effect_layout, dual_layout, mesh_shader) = (
            &self.device,
            &self.sdf_layout,
            &self.effect_layout,
            &self.dual_layout,
            &self.mesh_shader,
        );
        self.pipelines.ensure(
            key,
            || {
                let job = make_pipeline_job(
                    device,
                    sdf_layout,
                    effect_layout,
                    dual_layout,
                    mesh_shader,
                    material,
                );
                move |()| job.build(key).map_err(|e| format!("{e:#}"))
            },
            || {
                make_pipeline_job(
                    device,
                    sdf_layout,
                    effect_layout,
                    dual_layout,
                    mesh_shader,
                    material,
                )
                .build(key)
            },
            drop,
        )
    }

    /// Maintains GPU copies of CPU external surfaces read by evaluated: re-uploads only on
    /// generation change,
    /// reallocates only on size change, and drops copies of unregistered surfaces.
    fn sync_surface_uploads(
        &mut self,
        evaluated: &EvaluatedScene,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
    ) {
        self.surface_uploads
            .retain(|id, _| external_surfaces.contains_key(id));
        for id in referenced_surfaces(evaluated) {
            if self.external_gpu_textures.contains_key(&id) {
                continue;
            }
            let Some(ext) = external_surfaces.get(&id) else {
                continue;
            };
            if ext.width == 0 || ext.height == 0 {
                continue;
            }
            if let Some(upload) = self.surface_uploads.get_mut(&id) {
                upload.alpha = ext.alpha;
            }
            let reusable = match self.surface_uploads.get(&id) {
                Some(upload) if upload.generation == ext.generation => continue,
                Some(upload) => {
                    upload.texture.width == ext.width && upload.texture.height == ext.height
                }
                None => false,
            };
            if !reusable {
                let texture = Arc::new(self.make_texture(
                    ext.width,
                    ext.height,
                    wgpu::TextureFormat::Rgba8Unorm,
                    "seeddesk external surface",
                ));
                self.surface_uploads.insert(
                    id,
                    SurfaceUpload {
                        generation: ext.generation,
                        texture,
                        alpha: ext.alpha,
                    },
                );
            }
            let upload = self
                .surface_uploads
                .get_mut(&id)
                .expect("upload present above");
            upload.generation = ext.generation;
            write_texture_2d(
                &self.queue,
                &upload.texture.texture,
                [0, 0],
                ext.width,
                ext.height,
                4,
                &ext.rgba,
            );
        }
    }

    fn surface_alpha(&self, id: Option<SurfaceId>) -> SurfaceAlpha {
        let Some(id) = id else {
            return SurfaceAlpha::default();
        };
        if let Some(binding) = self.external_gpu_textures.get(&id) {
            return binding.alpha;
        }
        self.surface_uploads
            .get(&id)
            .map_or(SurfaceAlpha::default(), |upload| upload.alpha)
    }

    fn uploaded_surface(&self, id: Option<SurfaceId>) -> Option<Arc<GpuTexture>> {
        id.and_then(|id| self.surface_uploads.get(&id))
            .map(|upload| Arc::clone(&upload.texture))
    }

    fn encode_effect(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        working: &GpuTexture,
        working_format: wgpu::TextureFormat,
        draw: EffectDraw<'_>,
        frame: &FrameInputs,
    ) {
        let Some(pipeline) = self
            .pipelines
            .get(&PipelineKey::Effect(draw.effect, draw.use_fp16))
        else {
            return;
        };
        let Some(mut prepared) = prepare_effect(
            draw.node,
            draw.opacity,
            draw.effect,
            draw.still,
            draw.plain,
            draw.viewport,
            draw.use_fp16,
            draw.clip,
            frame,
            |sid| {
                sid.and_then(|id| self.external_gpu_textures.get(&id))
                    .is_some_and(|g| g.y_inverted)
            },
        ) else {
            return;
        };
        let [width, height] = draw.viewport;
        let mut surface = None;
        let mut external_gpu_bg: Option<&wgpu::BindGroup> = None;
        let mut backdrop = None;
        match draw.effect.family() {
            EffectFamily::Screen => {
                let copy =
                    self.scratch_texture(width, height, working_format, "seeddesk effect backdrop");
                encoder.copy_texture_to_texture(
                    working.texture.as_image_copy(),
                    copy.texture.as_image_copy(),
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
                backdrop = Some(copy);
            }
            EffectFamily::Window | EffectFamily::Deform => {
                let source = prepared.surface;
                if let Some(gpu_ext) = source.and_then(|id| self.external_gpu_textures.get(&id)) {
                    if gpu_ext.width > 0 && gpu_ext.height > 0 {
                        prepared.uniforms.source =
                            [gpu_ext.width as f32, gpu_ext.height as f32, 0.0, 0.0];
                        if draw.effect.family() == EffectFamily::Window && gpu_ext.y_inverted {
                            surface = Some(self.flip_external_gpu_texture_y(encoder, gpu_ext));
                        } else {
                            external_gpu_bg = Some(&gpu_ext.texture_bind_group);
                        }
                    }
                } else {
                    surface = self.uploaded_surface(source);
                    if let Some(gpu) = &surface {
                        prepared.uniforms.source = [gpu.width as f32, gpu.height as f32, 0.0, 0.0];
                    }
                }
                prepared.uniforms.flags = [1.0, 0.0, self.surface_alpha(source).shader_flag(), 0.0];
            }
            EffectFamily::Background | EffectFamily::Particles => {}
        }
        let mesh = prepared.mesh.map(|(placed, valid)| {
            let index_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("seeddesk bend indices"),
                size: (valid.len() as u64 * 4).max(16),
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue
                .write_buffer(&index_buffer, 0, bytemuck::cast_slice(&valid));
            (
                self.create_vertex_buffer(bytemuck::cast_slice(&placed)),
                index_buffer,
                valid.len() as u32,
            )
        });
        let uniform_group = self.create_uniform_bind_group(&prepared.uniforms);
        let source_group = backdrop
            .as_ref()
            .or(surface.as_ref())
            .map(|gpu| &gpu.texture_bind_group)
            .or(external_gpu_bg)
            .unwrap_or(&self.fallback_texture.texture_bind_group);
        let mut pass = begin_pass(encoder, &working.view, wgpu::LoadOp::Load);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &uniform_group.1, &[]);
        pass.set_bind_group(1, source_group, &[]);
        if let Some((vertices, indices, count)) = &mesh {
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..*count, 0, 0..1);
        } else {
            pass.draw(0..6, 0..1);
        }
    }

    /// Selects a `Depth32Float` attachment the size of the viewport, kept
    /// per size so outputs of different resolutions each keep theirs.
    fn ensure_depth_target(&mut self, viewport: [u32; 2]) {
        let [width, height] = viewport;
        self.depth_tick += 1;
        let tick = self.depth_tick;
        if let Some(index) = self
            .depth_targets
            .iter()
            .position(|d| d.width == width && d.height == height)
        {
            self.depth_targets[index].last_used = tick;
            self.current_depth = Some(index);
            return;
        }
        self.texture_allocations.fetch_add(1, Ordering::Relaxed);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("seeddesk mesh depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = DepthTarget {
            width,
            height,
            view,
            last_used: tick,
        };
        if self.depth_targets.len() < DEPTH_TARGET_CAPACITY {
            self.depth_targets.push(depth);
            self.current_depth = Some(self.depth_targets.len() - 1);
        } else {
            let index = self
                .depth_targets
                .iter()
                .enumerate()
                .min_by_key(|(_, d)| d.last_used)
                .map(|(i, _)| i)
                .expect("depth target capacity is positive");
            self.depth_targets[index] = depth;
            self.current_depth = Some(index);
        }
    }

    fn prune_material_pipelines(&mut self, pass3d_frame: &Pass3dFrame<'_>) {
        self.pipelines.retain(
            |key| match *key {
                PipelineKey::Material(id, generation) => pass3d_frame
                    .registry
                    .get(id)
                    .is_some_and(|s| s.generation == generation),
                PipelineKey::Effect(..)
                | PipelineKey::Mesh(_)
                | PipelineKey::WaveStep
                | PipelineKey::WaveDisplay(_)
                | PipelineKey::OpticsRibbon
                | PipelineKey::OpticsStroke
                | PipelineKey::ContourChart(_)
                | PipelineKey::MagneticFilings(_)
                | PipelineKey::MagneticFlux(_) => true,
            },
            drop,
        );
    }

    /// Allocates simulation `id`'s two RGBA8 targets of `size` when it has
    /// none of that size (wgpu clears new textures to transparent).
    fn ensure_ping_pong(&mut self, id: pass3d::PingPongId, size: [u32; 2]) {
        if self.ping_pong.get_mut(id, size).is_some() {
            return;
        }
        let make =
            |label| self.make_texture(size[0], size[1], wgpu::TextureFormat::Rgba8Unorm, label);
        let pair = [make("seeddesk ping-pong a"), make("seeddesk ping-pong b")];
        drop(self.ping_pong.insert(id, size, pair));
    }

    fn sync_resource_textures(&mut self, store: &ResourceTextureStore, needed: &[ResourceId]) {
        self.resource_textures
            .retain(|id, _| store.get(*id).is_some());
        for id in needed {
            let Some(texture) = store.get(*id) else {
                continue;
            };
            if self
                .resource_textures
                .get(id)
                .is_some_and(|(generation, _)| *generation == texture.generation)
            {
                continue;
            }
            let gpu = self.make_texture(
                texture.width,
                texture.height,
                wgpu::TextureFormat::Rgba8Unorm,
                "seeddesk resource texture",
            );
            write_texture_2d(
                &self.queue,
                &gpu.texture,
                [0, 0],
                texture.width,
                texture.height,
                4,
                &texture.rgba,
            );
            self.resource_textures
                .insert(*id, (texture.generation, gpu));
        }
    }

    fn dual_texture_group(
        &self,
        first: &wgpu::TextureView,
        second: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("seeddesk two texture group"),
            layout: &self.dual_texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(first),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(second),
                },
            ],
        })
    }

    /// Encodes one PBR-lite mesh over `working`, depth-tested against its own
    /// freshly cleared depth attachment.
    #[allow(clippy::too_many_arguments)]
    fn encode_mesh(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        working: &GpuTexture,
        depth: &wgpu::TextureView,
        node: &seeddesk_scene::EvaluatedNode,
        opacity: f32,
        use_fp16: bool,
        viewport: [u32; 2],
        clip: [f32; 4],
        budget: QualityBudget,
        pass3d_frame: &Pass3dFrame<'_>,
    ) {
        let NodeKind::Mesh3D {
            vertices,
            indices,
            material,
            lights,
            ..
        } = &node.kind
        else {
            return;
        };
        let Some(pipeline) = self.pipelines.get(&PipelineKey::Mesh(use_fp16)) else {
            return;
        };
        let triangles = pass3d::valid_triangles(indices, vertices.len());
        if triangles.is_empty() {
            return;
        }
        let albedo = material
            .albedo_texture
            .and_then(|id| self.resource_textures.get(&id))
            .map(|(_, t)| t);
        let normal = material
            .normal_texture
            .and_then(|id| self.resource_textures.get(&id))
            .map(|(_, t)| t);
        let shading = pass3d::shading_for(budget, pass3d_frame, viewport, use_fp16, opacity, clip);
        let uniforms = pass3d::mesh_uniforms(
            node.world_transform,
            material,
            lights,
            albedo.map(|t| [t.width, t.height]),
            normal.map(|t| [t.width, t.height]),
            &shading,
        );
        let uniform_group = self.create_uniform_bind_group(&uniforms);
        let textures = self.dual_texture_group(
            albedo.map_or(&self.fallback_texture.view, |t| &t.view),
            normal.map_or(&self.fallback_texture.view, |t| &t.view),
        );
        let vertex_buffer = self.create_vertex_buffer(bytemuck::cast_slice(vertices));
        let index_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("seeddesk mesh indices"),
            size: (triangles.len() as u64 * 4).max(16),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue
            .write_buffer(&index_buffer, 0, bytemuck::cast_slice(&triangles));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("seeddesk mesh3d pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &working.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &uniform_group.1, &[]);
        pass.set_bind_group(1, &textures, &[]);
        pass.set_vertex_buffer(0, vertex_buffer.slice(..));
        pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..triangles.len() as u32, 0, 0..1);
    }

    /// Runs one custom material pass into its target (advancing its
    /// ping-pong simulation), then shows the target over the node's bounds
    /// on `working`.
    #[allow(clippy::too_many_arguments)]
    fn encode_custom_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        working: &GpuTexture,
        draw: CustomPassDraw<'_, '_>,
        ping_pong: &mut PingPongPool<GpuTexture>,
        frame: &FrameInputs,
        pass3d_frame: &Pass3dFrame<'_>,
    ) {
        let plan = draw.plan;
        let Some(pipeline) = self.pipelines.get(&PipelineKey::Material(
            plan.shader.shader_id,
            plan.shader.generation,
        )) else {
            return;
        };
        let size = plan.target_size;
        let [width, height] = draw.viewport;

        let mut temporaries: Vec<Arc<GpuTexture>> = Vec::new();
        let mut sources: [(InputSource, f32); 2] =
            [(InputSource::None, 0.0), (InputSource::None, 0.0)];
        for (slot, input) in plan.inputs.iter().take(2).enumerate() {
            let source = match *input {
                MaterialInput::PingPong(id) => InputSource::PingPong(id),
                MaterialInput::Resource(id) => InputSource::Resource(id),
                // The working target holds premultiplied colour, linear in
                // FP16: the pass reads it straight and encoded.
                MaterialInput::Backdrop => {
                    temporaries.push(self.straight_encoded_input(
                        encoder,
                        &working.texture_bind_group,
                        [width, height],
                        draw.use_fp16,
                        false,
                    ));
                    InputSource::Temporary(temporaries.len() - 1)
                }
                MaterialInput::Surface(id) => {
                    let alpha = self.surface_alpha(Some(id));
                    if let Some(gpu_ext) = self.external_gpu_textures.get(&id) {
                        let flipped = gpu_ext
                            .y_inverted
                            .then(|| self.flip_external_gpu_texture_y(encoder, gpu_ext));
                        match alpha {
                            SurfaceAlpha::Premultiplied => {
                                let group = flipped
                                    .as_ref()
                                    .map_or(&gpu_ext.texture_bind_group, |f| &f.texture_bind_group);
                                temporaries.push(self.straight_encoded_input(
                                    encoder,
                                    group,
                                    [gpu_ext.width, gpu_ext.height],
                                    false,
                                    false,
                                ));
                                InputSource::Temporary(temporaries.len() - 1)
                            }
                            SurfaceAlpha::Opaque => {
                                if let Some(flipped) = flipped {
                                    // `flip_external_gpu_texture_y` already forced alpha to 1.0.
                                    temporaries.push(flipped);
                                } else {
                                    temporaries.push(self.straight_encoded_input(
                                        encoder,
                                        &gpu_ext.texture_bind_group,
                                        [gpu_ext.width, gpu_ext.height],
                                        false,
                                        true,
                                    ));
                                }
                                InputSource::Temporary(temporaries.len() - 1)
                            }
                            SurfaceAlpha::Straight => {
                                if let Some(flipped) = flipped {
                                    temporaries.push(flipped);
                                    InputSource::Temporary(temporaries.len() - 1)
                                } else {
                                    InputSource::ExternalGpu(id)
                                }
                            }
                        }
                    } else if let Some(gpu) = self.uploaded_surface(Some(id)) {
                        let gpu = match alpha {
                            SurfaceAlpha::Straight => gpu,
                            SurfaceAlpha::Premultiplied => self.straight_encoded_input(
                                encoder,
                                &gpu.texture_bind_group,
                                [gpu.width, gpu.height],
                                false,
                                false,
                            ),
                            SurfaceAlpha::Opaque => self.straight_encoded_input(
                                encoder,
                                &gpu.texture_bind_group,
                                [gpu.width, gpu.height],
                                false,
                                true,
                            ),
                        };
                        temporaries.push(gpu);
                        InputSource::Temporary(temporaries.len() - 1)
                    } else {
                        InputSource::None
                    }
                }
            };
            sources[slot] = (source, pass3d::input_kind(*input));
        }
        let view_of = |source: &InputSource| -> Option<(&wgpu::TextureView, [u32; 2])> {
            match source {
                InputSource::None => None,
                InputSource::PingPong(id) => {
                    ping_pong.peek(*id).map(|e| (&e.read_prev().view, e.size))
                }
                InputSource::Resource(id) => self
                    .resource_textures
                    .get(id)
                    .map(|(_, t)| (&t.view, [t.width, t.height])),
                InputSource::ExternalGpu(id) => self
                    .external_gpu_textures
                    .get(id)
                    .map(|b| (b.view.as_ref(), [b.width, b.height])),
                InputSource::Temporary(i) => {
                    temporaries.get(*i).map(|t| (&t.view, [t.width, t.height]))
                }
            }
        };

        let iterations = plan
            .ping_pong
            .and_then(|id| ping_pong.peek(id))
            .map_or(0, |e| e.iterations);
        let advance = plan.advances(pass3d_frame.overrides, iterations);
        let scratch = (plan.ping_pong.is_none()).then(|| {
            self.scratch_texture(
                size[0],
                size[1],
                wgpu::TextureFormat::Rgba8Unorm,
                "seeddesk material target",
            )
        });
        if advance {
            let bound: [Option<(&wgpu::TextureView, [u32; 2])>; 2] =
                [view_of(&sources[0].0), view_of(&sources[1].0)];
            let sizes = [0, 1]
                .map(|slot| bound[slot].map(|(_, [w, h])| [w as f32, h as f32, sources[slot].1]));
            let uniforms =
                plan.uniforms(frame.seconds, iterations, draw.opacity, pass3d_frame, sizes);
            let uniform_group = self.create_uniform_bind_group(&uniforms);
            let textures = self.dual_texture_group(
                bound[0].map_or(&self.fallback_texture.view, |(v, _)| v),
                bound[1].map_or(&self.fallback_texture.view, |(v, _)| v),
            );
            let target = match (plan.ping_pong, &scratch) {
                (Some(id), _) => ping_pong.peek(id).map(|e| &e.write_next().view),
                (None, Some(t)) => Some(&t.view),
                (None, None) => None,
            };
            let Some(target) = target else {
                return;
            };
            {
                let mut pass = begin_pass(
                    encoder,
                    target,
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                );
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &uniform_group.1, &[]);
                pass.set_bind_group(1, &textures, &[]);
                pass.draw(0..6, 0..1);
            }
            if let Some(id) = plan.ping_pong {
                if let Some(entry) = ping_pong.get_mut(id, size) {
                    entry.swap();
                }
            }
        }

        let shown = match (plan.ping_pong, &scratch) {
            (Some(id), _) => ping_pong.peek(id).map(|e| e.read_prev()),
            (None, Some(t)) => Some(t.as_ref()),
            (None, None) => None,
        };
        let Some(shown) = shown else {
            return;
        };
        let Some(quad) = custom_pass_quad(plan, draw.opacity, draw.clip, draw.linear_flag) else {
            return;
        };
        let vbuf = self.create_vertex_buffer(bytemuck::bytes_of(&quad));
        let quad_pipeline = if draw.use_fp16 {
            self.quad_pipeline_fp16
                .as_ref()
                .unwrap_or(&self.quad_pipeline_rgba8)
        } else {
            &self.quad_pipeline_rgba8
        };
        let mut pass = begin_pass(encoder, &working.view, wgpu::LoadOp::Load);
        pass.set_pipeline(quad_pipeline);
        pass.set_bind_group(0, draw.screen_group, &[]);
        pass.set_bind_group(1, &shown.texture_bind_group, &[]);
        pass.set_vertex_buffer(0, vbuf.slice(..));
        pass.draw(0..6, 0..1);
    }

    /// Converts a premultiplied/opaque texture (linear light when linear is set) into an RGBA8
    /// straight-alpha
    /// encoded sRGB temporary for custom material inputs (MATERIAL_PASS_PRELUDE_WGSL), matching
    /// present with no transform.
    fn straight_encoded_input(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::BindGroup,
        size: [u32; 2],
        linear: bool,
        opaque: bool,
    ) -> Arc<GpuTexture> {
        let [width, height] = size;
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let converted = self.scratch_texture(width, height, format, "seeddesk material input");
        let pipeline = self
            .present_pipelines
            .get(&format)
            .expect("RGBA8 present pipeline built as the backend starts");
        let params = self.create_uniform_bind_group(&PresentUniform::straight_encoded_input(
            size, linear, opaque,
        ));
        {
            let mut pass = begin_pass(
                encoder,
                &converted.view,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &params.1, &[]);
            pass.set_bind_group(1, source, &[]);
            pass.set_bind_group(2, &self.identity_lut_group, &[]);
            pass.draw(0..6, 0..1);
        }
        converted
    }

    fn flip_external_gpu_texture_y(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        gpu_ext: &GpuExternalBinding,
    ) -> Arc<GpuTexture> {
        let w = gpu_ext.width;
        let h = gpu_ext.height;
        let flipped = self.scratch_texture(
            w,
            h,
            wgpu::TextureFormat::Rgba8Unorm,
            "seeddesk y-inverted effect surface",
        );
        let screen_bg = self.create_uniform_bind_group(&ScreenUniform {
            size: [w as f32, h as f32, 0.0, 0.0],
        });
        let alpha_mode = if gpu_ext.alpha.is_opaque() {
            SurfaceAlpha::Opaque.shader_flag()
        } else {
            // Preserve the source texture's raw alpha representation so
            // downstream effect/material passes apply `surface_alpha` once.
            0.0
        };
        let quad = QuadInstance {
            rect: [0.0, 0.0, w as f32, h as f32],
            clip: [0.0, 0.0, w as f32, h as f32],
            color: [1.0, 1.0, 1.0, 1.0],
            source: [0.0, 0.0, w as f32, h as f32],
            options: [2.0, 1.0, 0.0, alpha_mode],
        };
        let vbuf = self.create_vertex_buffer(bytemuck::bytes_of(&quad));
        {
            let mut pass = begin_pass(
                encoder,
                &flipped.view,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            pass.set_pipeline(&self.quad_pipeline_rgba8_replace);
            pass.set_bind_group(0, &screen_bg.1, &[]);
            pass.set_bind_group(1, &gpu_ext.texture_bind_group, &[]);
            pass.set_vertex_buffer(0, vbuf.slice(..));
            pass.draw(0..6, 0..1);
        }
        flipped
    }

    fn create_uniform_bind_group<T: Pod>(&self, value: &T) -> (wgpu::Buffer, wgpu::BindGroup) {
        let bytes = bytemuck::bytes_of(value);
        let size = (bytes.len() as u64).max(16);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("seeddesk uniform"),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&buffer, 0, bytes);
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("seeddesk uniform bind group"),
            layout: &self.screen_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        (buffer, group)
    }

    fn create_vertex_buffer(&self, bytes: &[u8]) -> wgpu::Buffer {
        let size = (bytes.len() as u64).max(16);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("seeddesk instances"),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&buffer, 0, bytes);
        buffer
    }

    fn read_texture_bytes(
        &self,
        texture: &wgpu::Texture,
        bytes_per_pixel: u32,
        previous_submission: Option<wgpu::SubmissionIndex>,
    ) -> anyhow::Result<Vec<u8>> {
        let width = texture.width();
        let height = texture.height();
        let unpadded_row = width
            .checked_mul(bytes_per_pixel)
            .context("texture row byte count overflow")?;
        let stride = unpadded_row.div_ceil(256) * 256;
        let total = u64::from(stride)
            .checked_mul(u64::from(height))
            .context("readback buffer size overflow")?;
        let kept = {
            let mut buffers = self
                .readback_buffers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            buffers
                .iter()
                .position(|(size, _)| *size == total)
                .map(|i| buffers.swap_remove(i).1)
        };
        let readback = kept.unwrap_or_else(|| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("seeddesk readback"),
                size: total,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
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
        let _ = previous_submission;
        let submission = self.queue.submit([encoder.finish()]);
        let (tx, rx) = mpsc::sync_channel(1);
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(60)),
            })
            .context("Vulkan readback poll failed")?;
        rx.recv()
            .context("Vulkan readback callback dropped")?
            .context("Vulkan readback mapping failed")?;
        let mapped = readback
            .slice(..)
            .get_mapped_range()
            .context("failed to access mapped Vulkan readback range")?;
        let mut out = Vec::with_capacity(unpadded_row as usize * height as usize);
        for row in mapped.chunks_exact(stride as usize) {
            out.extend_from_slice(&row[..unpadded_row as usize]);
        }
        drop(mapped);
        readback.unmap();
        let mut buffers = self
            .readback_buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if buffers.len() >= READBACK_BUFFER_CAPACITY {
            buffers.remove(0);
        }
        buffers.push((total, readback));
        Ok(out)
    }
}

#[allow(clippy::too_many_arguments)]
fn create_gpu_texture(
    device: &wgpu::Device,
    texture_layout: &wgpu::BindGroupLayout,
    sampled_texture_layout: &wgpu::BindGroupLayout,
    linear_sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    label: &str,
) -> GpuTexture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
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
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let texture_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: texture_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    });
    let sampled_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: sampled_texture_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(linear_sampler),
            },
        ],
    });
    GpuTexture {
        texture,
        view,
        texture_bind_group,
        sampled_bind_group,
        width,
        height,
    }
}

fn begin_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &'a wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("seeddesk pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn write_texture_2d(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    origin: [u32; 2],
    width: u32,
    height: u32,
    bytes_per_pixel: u32,
    data: &[u8],
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: origin[0],
                y: origin[1],
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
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
}

const QUAD_ATTRS: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4
];
const SDF_ATTRS: [wgpu::VertexAttribute; 11] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
    4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4,
    8 => Float32x4, 9 => Float32x4, 10 => Float32x4
];
const MESH_ATTRS: [wgpu::VertexAttribute; 3] =
    wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2];
const OPTICS_RIBBON_ATTRS: [wgpu::VertexAttribute; 2] =
    wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4];
const OPTICS_STROKE_ATTRS: [wgpu::VertexAttribute; 3] =
    wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4];

struct RenderPipelineSpec<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    shader: &'a wgpu::ShaderModule,
    vertex_entry: &'a str,
    fragment_entry: &'a str,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    depth_stencil: Option<wgpu::DepthStencilState>,
}

fn create_pipeline(device: &wgpu::Device, spec: RenderPipelineSpec<'_>) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(spec.label),
        layout: Some(spec.layout),
        vertex: wgpu::VertexState {
            module: spec.shader,
            entry_point: Some(spec.vertex_entry),
            compilation_options: Default::default(),
            buffers: spec.buffers,
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: spec.depth_stencil,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: spec.shader,
            entry_point: Some(spec.fragment_entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: spec.format,
                blend: spec.blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn vertex_layout<T>(
    step_mode: wgpu::VertexStepMode,
    attributes: &'static [wgpu::VertexAttribute],
) -> [Option<wgpu::VertexBufferLayout<'static>>; 1] {
    [Some(wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<T>() as u64,
        step_mode,
        attributes,
    })]
}

fn make_pipeline_job(
    device: &Arc<wgpu::Device>,
    sdf_layout: &wgpu::PipelineLayout,
    effect_layout: &wgpu::PipelineLayout,
    dual_layout: &wgpu::PipelineLayout,
    mesh_shader: &wgpu::ShaderModule,
    material: Option<&RegisteredMaterialShader>,
) -> PipelineJob {
    PipelineJob {
        device: Arc::clone(device),
        sdf_layout: sdf_layout.clone(),
        effect_layout: effect_layout.clone(),
        dual_layout: dual_layout.clone(),
        mesh_shader: mesh_shader.clone(),
        material_wgsl: material.map(|m| m.compiled.normalized_wgsl.clone()),
    }
}

fn make_builtin_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    kind: BuiltinShader,
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    create_pipeline(
        device,
        RenderPipelineSpec {
            label: kind.label(),
            layout,
            shader,
            vertex_entry: kind.vertex_entry(),
            fragment_entry: kind.fragment_entry(),
            buffers,
            format,
            blend,
            depth_stencil: None,
        },
    )
}

fn build_wave_step_pipeline(
    device: &wgpu::Device,
    dual_layout: &wgpu::PipelineLayout,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = crate::wave_field::compile_wave_step(None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk wave step"),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk wave step pipeline",
            layout: dual_layout,
            shader: &module,
            vertex_entry: crate::wave_field::WAVE_STEP_VERTEX_ENTRY,
            fragment_entry: crate::wave_field::WAVE_STEP_FRAGMENT_ENTRY,
            buffers: &[],
            format: wgpu::TextureFormat::Rgba32Float,
            blend: None,
            depth_stencil: None,
        },
    ))
}

fn build_wave_display_pipeline(
    device: &wgpu::Device,
    effect_layout: &wgpu::PipelineLayout,
    fp16: bool,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = crate::wave_field::compile_wave_display(None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk wave display"),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    let format = if fp16 {
        wgpu::TextureFormat::Rgba16Float
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk wave display pipeline",
            layout: effect_layout,
            shader: &module,
            vertex_entry: crate::wave_field::WAVE_DISPLAY_VERTEX_ENTRY,
            fragment_entry: crate::wave_field::WAVE_DISPLAY_FRAGMENT_ENTRY,
            buffers: &[],
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth_stencil: None,
        },
    ))
}

const FLUX_ATTRS: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x2,
    1 => Float32x2,
];

fn build_optics_ribbon_pipeline(
    device: &wgpu::Device,
    sdf_layout: &wgpu::PipelineLayout,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = crate::optics::compile_optics_ribbon(None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk optics ribbon"),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    let buffers = vertex_layout::<crate::optics::OpticsRibbonVertex>(
        wgpu::VertexStepMode::Vertex,
        &OPTICS_RIBBON_ATTRS,
    );
    let screen_blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrc,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    };
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk optics ribbon pipeline",
            layout: sdf_layout,
            shader: &module,
            vertex_entry: crate::optics::OPTICS_RIBBON_VERTEX_ENTRY,
            fragment_entry: crate::optics::OPTICS_RIBBON_FRAGMENT_ENTRY,
            buffers: &buffers,
            format: wgpu::TextureFormat::Rgba8Unorm,
            blend: Some(screen_blend),
            depth_stencil: None,
        },
    ))
}

fn build_optics_stroke_pipeline(
    device: &wgpu::Device,
    sdf_layout: &wgpu::PipelineLayout,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = crate::optics::compile_optics_stroke(None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk optics stroke"),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    let buffers = vertex_layout::<crate::optics::OpticsStrokeInstance>(
        wgpu::VertexStepMode::Instance,
        &OPTICS_STROKE_ATTRS,
    );
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk optics stroke pipeline",
            layout: sdf_layout,
            shader: &module,
            vertex_entry: crate::optics::OPTICS_STROKE_VERTEX_ENTRY,
            fragment_entry: crate::optics::OPTICS_STROKE_FRAGMENT_ENTRY,
            buffers: &buffers,
            format: wgpu::TextureFormat::Rgba8Unorm,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth_stencil: None,
        },
    ))
}

fn build_contour_chart_pipeline(
    device: &wgpu::Device,
    sdf_layout: &wgpu::PipelineLayout,
    fp16: bool,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = crate::contour_chart::compile_contour_chart(None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk contour chart"),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    let format = if fp16 {
        wgpu::TextureFormat::Rgba16Float
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk contour chart pipeline",
            layout: sdf_layout,
            shader: &module,
            vertex_entry: crate::contour_chart::CONTOUR_VERTEX_ENTRY,
            fragment_entry: crate::contour_chart::CONTOUR_FRAGMENT_ENTRY,
            buffers: &[],
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth_stencil: None,
        },
    ))
}

fn build_magnetic_filings_pipeline(
    device: &wgpu::Device,
    sdf_layout: &wgpu::PipelineLayout,
    fp16: bool,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = crate::magnetic_field::compile_magnetic_filings(None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk magnetic filings"),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    let format = if fp16 {
        wgpu::TextureFormat::Rgba16Float
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk magnetic filings pipeline",
            layout: sdf_layout,
            shader: &module,
            vertex_entry: crate::magnetic_field::FILINGS_VERTEX_ENTRY,
            fragment_entry: crate::magnetic_field::FILINGS_FRAGMENT_ENTRY,
            buffers: &[],
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth_stencil: None,
        },
    ))
}

fn build_magnetic_flux_pipeline(
    device: &wgpu::Device,
    sdf_layout: &wgpu::PipelineLayout,
    fp16: bool,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = crate::magnetic_field::compile_magnetic_flux(None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk magnetic flux"),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    let format = if fp16 {
        wgpu::TextureFormat::Rgba16Float
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    let flux_layout = vertex_layout::<crate::magnetic_field::FluxVertex>(
        wgpu::VertexStepMode::Vertex,
        &FLUX_ATTRS,
    );
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk magnetic flux pipeline",
            layout: sdf_layout,
            shader: &module,
            vertex_entry: crate::magnetic_field::FLUX_VERTEX_ENTRY,
            fragment_entry: crate::magnetic_field::FLUX_FRAGMENT_ENTRY,
            buffers: &flux_layout,
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            depth_stencil: None,
        },
    ))
}

fn build_effect_pipeline(
    device: &wgpu::Device,
    effect_layout: &wgpu::PipelineLayout,
    effect: BuiltinEffect,
    fp16: bool,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let compiled = effects::compile(effect, None)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(effect.name()),
        source: wgpu::ShaderSource::Wgsl(compiled.normalized_wgsl.into()),
    });
    let format = if fp16 {
        wgpu::TextureFormat::Rgba16Float
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    // Every pass that composites hands premultiplied colour, whose light
    // may exceed its opacity, as a window effect's glow does.
    let blend = (!effect.replaces()).then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
    let mesh_layout =
        vertex_layout::<seeddesk_scene::Vertex3D>(wgpu::VertexStepMode::Vertex, &MESH_ATTRS);
    let buffers: &[Option<wgpu::VertexBufferLayout<'_>>] = if effect == BuiltinEffect::Deform {
        &mesh_layout
    } else {
        &[]
    };
    Ok(create_pipeline(
        device,
        RenderPipelineSpec {
            label: effect.name(),
            layout: effect_layout,
            shader: &module,
            vertex_entry: effect.vertex_entry(),
            fragment_entry: effect.fragment_entry(),
            buffers,
            format,
            blend,
            depth_stencil: None,
        },
    ))
}

fn build_mesh_pipeline(
    device: &wgpu::Device,
    dual_layout: &wgpu::PipelineLayout,
    mesh_shader: &wgpu::ShaderModule,
    fp16: bool,
) -> wgpu::RenderPipeline {
    let (format, blend) = if fp16 {
        (
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        )
    } else {
        (
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::BlendState::ALPHA_BLENDING,
        )
    };
    let buffers =
        vertex_layout::<seeddesk_scene::Vertex3D>(wgpu::VertexStepMode::Vertex, &MESH_ATTRS);
    create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk mesh3d pipeline",
            layout: dual_layout,
            shader: mesh_shader,
            vertex_entry: MESH_VERTEX_ENTRY,
            fragment_entry: MESH_FRAGMENT_ENTRY,
            buffers: &buffers,
            format,
            blend: Some(blend),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
        },
    )
}

/// Builds a custom material shader pipeline targeting RGBA8 with no blending; shaders are
/// pre-validated at
/// registration, so a device refusal returns an error and causes only that pass to be skipped.
fn build_material_pipeline(
    device: &wgpu::Device,
    dual_layout: &wgpu::PipelineLayout,
    wgsl: &str,
) -> anyhow::Result<wgpu::RenderPipeline> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk custom material"),
        source: wgpu::ShaderSource::Wgsl(wgsl.to_owned().into()),
    });
    let pipeline = create_pipeline(
        device,
        RenderPipelineSpec {
            label: "seeddesk custom material pipeline",
            layout: dual_layout,
            shader: &module,
            vertex_entry: MATERIAL_PASS_VERTEX_ENTRY,
            fragment_entry: MATERIAL_PASS_FRAGMENT_ENTRY,
            buffers: &[],
            format: wgpu::TextureFormat::Rgba8Unorm,
            blend: None,
            depth_stencil: None,
        },
    );
    if let Some(error) = block_on(scope.pop()) {
        bail!("the custom material shader cannot be built into a pipeline: {error}");
    }
    Ok(pipeline)
}

/// Group 2 of the present pass: `luts` (or an identity curve) as one
/// `R32Float` row per channel.
fn create_encode_lut_group(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    luts: Option<&[TransferLut; 3]>,
) -> wgpu::BindGroup {
    let lut = present_lut_texels(luts);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("seeddesk encode LUTs"),
        size: wgpu::Extent3d {
            width: lut.width,
            height: 3,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    write_texture_2d(
        queue,
        &texture,
        [0, 0],
        lut.width,
        3,
        4,
        bytemuck::cast_slice(&lut.texels),
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("seeddesk encode LUT bind group"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 1,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::BuiltinEffect;
    use crate::test_support::{
        assert_pixel_close, create_wgpu_target, external_surface_node, material_pass_node,
        open_shared_software_vulkan, px as px_at, quadrant_rgba,
        read_wgpu_texture as read_tex_rgba, scene_of, single_node_scene, solid_box,
        upload_wgpu_texture,
    };
    use seeddesk_scene::{FrameEvalContext, MaterialInput, RectF};

    #[track_caller]
    #[allow(clippy::too_many_arguments)]
    fn encode_target_and_read(
        backend: &mut VulkanBackend,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        evaluated: &EvaluatedScene,
        viewport: [u32; 2],
        format: wgpu::TextureFormat,
        atlas: &mut TextureAtlas,
        cpu_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
        frame_inputs: &FrameInputs,
        label: &str,
    ) -> Vec<u8> {
        let (tex, view) = create_wgpu_target(device, viewport[0], viewport[1], format, label);
        let mut enc = device.create_command_encoder(&Default::default());
        backend
            .encode_into_target_view(
                evaluated,
                viewport,
                ColorSpaceMode::EncodedSrgb,
                &OutputColorTransform::default(),
                QualityBudget::for_level(crate::quality::QualityLevel::High),
                AccessibilityOverrides::default(),
                ColorRgba::BLACK,
                atlas,
                cpu_surfaces,
                frame_inputs,
                &view,
                format,
                &mut enc,
            )
            .unwrap();
        queue.submit([enc.finish()]);
        read_tex_rgba(device, queue, &tex)
    }

    #[test]
    fn shared_vulkan_device_encodes_rgba8_and_bgra8_targets_with_present_pipelines_built_ahead() {
        let (device, queue) = open_shared_software_vulkan("seeddesk tier2 shared test device");

        let mut backend =
            VulkanBackend::from_shared_device(Arc::clone(&device), Arc::clone(&queue), None)
                .expect("from_shared_device should succeed");
        assert!(Arc::ptr_eq(backend.device(), &device));
        assert!(Arc::ptr_eq(backend.queue(), &queue));
        assert!(backend.adapter_info().is_none());
        assert_eq!(backend.present_pipeline_count(), PRESENT_FORMATS.len());

        let tree = scene_of(
            901,
            1,
            vec![
                solid_box(2, RectF::new(0.0, 0.0, 16.0, 16.0), [1.0, 0.0, 0.0, 1.0]),
                solid_box(3, RectF::new(16.0, 0.0, 16.0, 16.0), [0.0, 1.0, 0.0, 1.0]),
                solid_box(4, RectF::new(0.0, 16.0, 16.0, 16.0), [0.0, 0.0, 1.0, 1.0]),
            ],
        );

        let evaluated = tree.evaluate(&FrameEvalContext::default());
        let mut atlas = TextureAtlas::default();
        let cpu_surfaces = BTreeMap::new();
        let frame_inputs = FrameInputs::default();

        let rgba_bytes = encode_target_and_read(
            &mut backend,
            &device,
            &queue,
            &evaluated,
            [32, 32],
            wgpu::TextureFormat::Rgba8Unorm,
            &mut atlas,
            &cpu_surfaces,
            &frame_inputs,
            "rgba8",
        );
        assert_eq!(px_at(&rgba_bytes, 32, 8, 8), [255, 0, 0, 255]);
        assert_eq!(px_at(&rgba_bytes, 32, 24, 8), [0, 255, 0, 255]);
        assert_eq!(px_at(&rgba_bytes, 32, 8, 24), [0, 0, 255, 255]);
        assert_eq!(backend.present_pipeline_count(), PRESENT_FORMATS.len());

        let bgra_bytes = encode_target_and_read(
            &mut backend,
            &device,
            &queue,
            &evaluated,
            [32, 32],
            wgpu::TextureFormat::Bgra8Unorm,
            &mut atlas,
            &cpu_surfaces,
            &frame_inputs,
            "bgra8",
        );
        // Bgra8Unorm stores [B, G, R, A]: red -> [0, 0, 255, 255], blue -> [255, 0, 0, 255].
        assert_eq!(px_at(&bgra_bytes, 32, 8, 8), [0, 0, 255, 255]);
        assert_eq!(px_at(&bgra_bytes, 32, 24, 8), [0, 255, 0, 255]);
        assert_eq!(px_at(&bgra_bytes, 32, 8, 24), [255, 0, 0, 255]);
        assert_eq!(backend.present_pipeline_count(), PRESENT_FORMATS.len());

        let (bgra_cached_tex, bgra_cached_view) = create_wgpu_target(
            &device,
            32,
            32,
            wgpu::TextureFormat::Bgra8Unorm,
            "bgra8-cached",
        );
        let mut enc = device.create_command_encoder(&Default::default());
        assert!(backend.encode_present_cached_working(
            [32, 32],
            ColorSpaceMode::EncodedSrgb,
            &OutputColorTransform::default(),
            &bgra_cached_view,
            wgpu::TextureFormat::Bgra8Unorm,
            &mut enc,
        ));
        queue.submit([enc.finish()]);
        let cached_bytes = read_tex_rgba(&device, &queue, &bgra_cached_tex);
        assert_eq!(px_at(&cached_bytes, 32, 8, 8), [0, 0, 255, 255]);
        assert_eq!(px_at(&cached_bytes, 32, 8, 24), [255, 0, 0, 255]);
        assert_eq!(backend.present_pipeline_count(), PRESENT_FORMATS.len());
    }

    #[test]
    fn external_gpu_texture_sampling_supports_y_inverted_and_window_effects() {
        let (device, queue) = open_shared_software_vulkan("seeddesk tier2 shared test device");

        let mut backend =
            VulkanBackend::from_shared_device(Arc::clone(&device), Arc::clone(&queue), None)
                .unwrap();

        // Create a 16x16 external GPU texture with 4 distinct quadrants:
        // top-left = red, top-right = green, bottom-left = blue, bottom-right = yellow.
        let (ext_tex, ext_view) = upload_wgpu_texture(
            &device,
            &queue,
            [16, 16],
            wgpu::TextureFormat::Rgba8Unorm,
            4,
            &quadrant_rgba(16),
            "external client gpu texture",
        );

        let tree = single_node_scene(
            902,
            external_surface_node(
                1,
                SurfaceId(77),
                RectF::new(0.0, 0.0, 16.0, 16.0),
                RectF::new(0.0, 0.0, 16.0, 16.0),
                1.0,
            )
            .kind,
        );
        let evaluated = tree.evaluate(&FrameEvalContext::default());
        let mut atlas = TextureAtlas::default();
        let cpu_surfaces = BTreeMap::new();
        let frame_inputs = FrameInputs::default();

        // y_inverted = false: TL=red, TR=green, BL=blue, BR=yellow.
        backend.register_external_gpu_texture(
            SurfaceId(77),
            ExternalGpuTexture {
                texture: Arc::clone(&ext_tex),
                view: Arc::clone(&ext_view),
                width: 16,
                height: 16,
                y_inverted: false,
                alpha: SurfaceAlpha::Straight,
            },
        );
        assert_eq!(backend.external_gpu_texture_count(), 1);
        let px = encode_target_and_read(
            &mut backend,
            &device,
            &queue,
            &evaluated,
            [16, 16],
            wgpu::TextureFormat::Rgba8Unorm,
            &mut atlas,
            &cpu_surfaces,
            &frame_inputs,
            "ext-non-inv",
        );
        assert_eq!(px_at(&px, 16, 3, 3), [255, 0, 0, 255]);
        assert_eq!(px_at(&px, 16, 12, 3), [0, 255, 0, 255]);
        assert_eq!(px_at(&px, 16, 3, 12), [0, 0, 255, 255]);
        assert_eq!(px_at(&px, 16, 12, 12), [255, 255, 0, 255]);

        // y_inverted = true: top & bottom swap cleanly on GPU -> TL=blue, TR=yellow, BL=red, BR=green.
        backend.register_external_gpu_texture(
            SurfaceId(77),
            ExternalGpuTexture {
                texture: Arc::clone(&ext_tex),
                view: Arc::clone(&ext_view),
                width: 16,
                height: 16,
                y_inverted: true,
                alpha: SurfaceAlpha::Straight,
            },
        );
        let inv_px = encode_target_and_read(
            &mut backend,
            &device,
            &queue,
            &evaluated,
            [16, 16],
            wgpu::TextureFormat::Rgba8Unorm,
            &mut atlas,
            &cpu_surfaces,
            &frame_inputs,
            "ext-inv",
        );
        assert_eq!(px_at(&inv_px, 16, 3, 3), [0, 0, 255, 255]);
        assert_eq!(px_at(&inv_px, 16, 12, 3), [255, 255, 0, 255]);
        assert_eq!(px_at(&inv_px, 16, 3, 12), [255, 0, 0, 255]);
        assert_eq!(px_at(&inv_px, 16, 12, 12), [0, 255, 0, 255]);

        // Window effect MaterialPass reading the Y-inverted GPU surface directly (progress = 1.0 -> full window).
        let fx_tree = single_node_scene(
            903,
            material_pass_node(
                1,
                RectF::new(0.0, 0.0, 16.0, 16.0),
                BuiltinEffect::Wipe.shader_id(),
                vec![MaterialInput::Surface(SurfaceId(77))],
                0,
            )
            .kind,
        );
        let fx_eval = fx_tree.evaluate(&FrameEvalContext::default());
        let fx_px = encode_target_and_read(
            &mut backend,
            &device,
            &queue,
            &fx_eval,
            [16, 16],
            wgpu::TextureFormat::Rgba8Unorm,
            &mut atlas,
            &cpu_surfaces,
            &frame_inputs,
            "ext-window-fx",
        );
        assert_eq!(px_at(&fx_px, 16, 3, 3), [0, 0, 255, 255]);
        assert_eq!(px_at(&fx_px, 16, 12, 12), [0, 255, 0, 255]);

        assert!(backend.unregister_external_gpu_texture(SurfaceId(77)));
        assert_eq!(backend.external_gpu_texture_count(), 0);
        assert!(!backend.unregister_external_gpu_texture(SurfaceId(77)));
    }

    /// `SurfaceAlpha::Opaque` GPU textures (e.g. XR24/XB24/XB4H DMA-BUFs) must render opaque
    /// regardless of 4th-channel 0 or NaN across composite, Y-flip, effects, deform, and material
    /// passes (sRGB & FP16).
    #[test]
    fn opaque_external_gpu_texture_draws_opaque_across_every_pass() {
        use seeddesk_appearance::appearance::window_deform::Lattice;

        let (device, queue) = open_shared_software_vulkan("seeddesk tier2 shared test device");
        let mut renderer = crate::SceneRenderer::with_shared_vulkan(
            Arc::clone(&device),
            Arc::clone(&queue),
            crate::SceneRendererConfig {
                background: ColorRgba([0.0, 0.0, 1.0, 1.0]),
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..crate::SceneRendererConfig::default()
            },
        )
        .unwrap();

        let probe_shader = ShaderId(0x5eed_1a77);
        renderer
            .register_material_shader(
                probe_shader,
                &format!(
                    "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n    let texel = load_input0(v.uv * mp.input0_size.xy);\n    return vec4<f32>(texel.r, texel.g, texel.a, 1.0);\n}}\n",
                    crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
                ),
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();

        let upload = |format: wgpu::TextureFormat, bytes_per_pixel: u32, data: &[u8]| {
            upload_wgpu_texture(
                &device,
                &queue,
                [8, 8],
                format,
                bytes_per_pixel,
                data,
                "opaque client gpu texture",
            )
        };

        // Top half = red (200, 40, 20), bottom half = green (20, 200, 40),
        // with zero padding byte in every pixel.
        let mut xr24_bytes = Vec::with_capacity(8 * 8 * 4);
        let mut xb24_bytes = Vec::with_capacity(8 * 8 * 4);
        for y in 0..8 {
            let (r, g, b) = if y < 4 {
                (200u8, 40, 20)
            } else {
                (20, 200, 40)
            };
            for _ in 0..8 {
                xr24_bytes.extend_from_slice(&[b, g, r, 0]);
                xb24_bytes.extend_from_slice(&[r, g, b, 0]);
            }
        }
        // `XB4H` (`Rgba16Float`): 0.75 = 0x3A00, 0.25 = 0x3400, 0.5 = 0x3800,
        // padding = 0.0 on the top half and qNaN (0x7E00) on the bottom half.
        let mut xb4h_bytes = Vec::with_capacity(8 * 8 * 8);
        for y in 0..8 {
            let channels: [u16; 4] = if y < 4 {
                [0x3A00, 0x3400, 0x3800, 0x0000]
            } else {
                [0x3400, 0x3A00, 0x3800, 0x7E00]
            };
            for _ in 0..8 {
                for ch in channels {
                    xb4h_bytes.extend_from_slice(&ch.to_le_bytes());
                }
            }
        }

        let cases = [
            (
                "XR24",
                upload(wgpu::TextureFormat::Bgra8Unorm, 4, &xr24_bytes),
                [200u8, 40, 20, 255],
                [20u8, 200, 40, 255],
            ),
            (
                "XB24",
                upload(wgpu::TextureFormat::Rgba8Unorm, 4, &xb24_bytes),
                [200u8, 40, 20, 255],
                [20u8, 200, 40, 255],
            ),
            (
                "XB4H",
                upload(wgpu::TextureFormat::Rgba16Float, 8, &xb4h_bytes),
                [191u8, 64, 128, 255],
                [64u8, 191, 128, 255],
            ),
        ];

        let surface_id = SurfaceId(88);
        let ctx = FrameEvalContext::default();
        let rect8 = RectF::new(0.0, 0.0, 8.0, 8.0);
        let composite_tree = single_node_scene(
            910,
            external_surface_node(1, surface_id, rect8, rect8, 1.0).kind,
        );
        let half_opacity_tree = single_node_scene(
            911,
            external_surface_node(1, surface_id, rect8, rect8, 0.5).kind,
        );
        let wipe_tree = single_node_scene(
            912,
            material_pass_node(
                1,
                rect8,
                BuiltinEffect::Wipe.shader_id(),
                vec![MaterialInput::Surface(surface_id)],
                0,
            )
            .kind,
        );
        let deform_tree = single_node_scene(
            913,
            crate::effects::deform::deform_mesh(&Lattice::flat(), rect8, surface_id),
        );
        let custom_tree = single_node_scene(
            914,
            material_pass_node(
                1,
                rect8,
                probe_shader,
                vec![MaterialInput::Surface(surface_id)],
                1,
            )
            .kind,
        );

        for (name, (tex, view), top_want, bot_want) in cases {
            for y_inverted in [false, true] {
                let (want_top, want_bot) = if y_inverted {
                    (bot_want, top_want)
                } else {
                    (top_want, bot_want)
                };
                renderer.register_external_gpu_texture(
                    surface_id,
                    Arc::clone(&tex),
                    Arc::clone(&view),
                    8,
                    8,
                    y_inverted,
                    SurfaceAlpha::Opaque,
                );
                for color_mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
                    renderer.set_color_mode(color_mode);
                    let tag = format!("{name} y_inverted={y_inverted} {color_mode:?}");

                    let frame = renderer
                        .render_scene(&composite_tree, &ctx, [8, 8])
                        .unwrap();
                    assert_pixel_close(
                        px_at(&frame.pixels, 8, 2, 1),
                        want_top,
                        2,
                        &format!("{tag} composite top"),
                    );
                    assert_pixel_close(
                        px_at(&frame.pixels, 8, 2, 6),
                        want_bot,
                        2,
                        &format!("{tag} composite bot"),
                    );

                    // Node opacity still blends the opaque surface over the blue background.
                    if color_mode == ColorSpaceMode::EncodedSrgb {
                        let half = renderer
                            .render_scene(&half_opacity_tree, &ctx, [8, 8])
                            .unwrap();
                        let blended_top = [
                            want_top[0] / 2,
                            want_top[1] / 2,
                            ((u16::from(want_top[2]) + 255) / 2) as u8,
                            255,
                        ];
                        assert_pixel_close(
                            px_at(&half.pixels, 8, 2, 1),
                            blended_top,
                            2,
                            &format!("{tag} half-opacity composite"),
                        );
                    }

                    let wipe = renderer.render_scene(&wipe_tree, &ctx, [8, 8]).unwrap();
                    assert_pixel_close(
                        px_at(&wipe.pixels, 8, 2, 1),
                        want_top,
                        2,
                        &format!("{tag} wipe top"),
                    );
                    assert_pixel_close(
                        px_at(&wipe.pixels, 8, 2, 6),
                        want_bot,
                        2,
                        &format!("{tag} wipe bot"),
                    );

                    let deform = renderer.render_scene(&deform_tree, &ctx, [8, 8]).unwrap();
                    assert_pixel_close(
                        px_at(&deform.pixels, 8, 2, 1),
                        want_top,
                        2,
                        &format!("{tag} deform top"),
                    );
                    assert_pixel_close(
                        px_at(&deform.pixels, 8, 2, 6),
                        want_bot,
                        2,
                        &format!("{tag} deform bot"),
                    );

                    // Custom material shader receives `(r, g, alpha=255)` in `r, g, b`.
                    let custom = renderer.render_scene(&custom_tree, &ctx, [8, 8]).unwrap();
                    assert_pixel_close(
                        px_at(&custom.pixels, 8, 2, 1),
                        [want_top[0], want_top[1], 255, 255],
                        2,
                        &format!("{tag} custom pass top"),
                    );
                    assert_pixel_close(
                        px_at(&custom.pixels, 8, 2, 6),
                        [want_bot[0], want_bot[1], 255, 255],
                        2,
                        &format!("{tag} custom pass bot"),
                    );
                }
            }
        }
    }
}
