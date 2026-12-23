//! Tier 1 direct OpenGL ES 3.0 / OpenGL 3.3 backend (`glow` + `khronos-egl` + `naga/glsl-out`).
//!
//! Creates a headless EGL pbuffer (or surfaceless) OpenGL ES 3.0 context via
//! `crate::gles3`, compiles the `#version 300 es` GLSL shaders translated from
//! our unified WGSL shaders by `crate::wgsl`, uploads dirty [`TextureAtlas`]
//! regions, executes instanced quad / `SdfBox` / separable `BackdropBlur`
//! passes into an offscreen FBO, and reads back RGBA8 pixels.
//!
//! All GL and EGL handles are destroyed deterministically in [`Drop`]. If EGL
//! or ES 3.0 is unavailable on the host, [`Gles3Backend::new`] returns a typed
//! [`Gles3Error`] so [`crate::engine::SceneRenderer`] steps down to Tier 0 CPU.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use glow::HasContext;
use seeddesk_scene::{
    ColorRgba, EvaluatedScene, MaterialInput, NodeKind, ResourceId, ShaderId, SurfaceId, Vertex3D,
};

use crate::atlas::TextureAtlas;
use crate::color::{present_lut_texels, ColorSpaceMode, OutputColorTransform, TransferLut};
use crate::effects::{self, BuiltinEffect, FrameInputs};
use crate::engine::{ExternalSurfaceBuffer, FramePassTimings, SurfaceAlpha};
use crate::gles3::{config_attributes, context_attributes, load_egl, supports_tier};
use crate::gpu_common::{
    cache_scene_vectors, clip_to_viewport, custom_pass_quad, lower_scene,
    prepare_combined_deform_mesh, prepare_effect, referenced_surfaces, BatchOp, BlurUniform,
    PresentUniform, QuadInstance, ResolvedSurface, ScreenUniform, SdfBoxInstance, TextureRef,
};
use crate::group_layers::GroupLayer;
use crate::pass3d::{
    self, CombinedDeformEffectPlan, CustomPassPlan, Pass3dFrame, PingPongFormat, PingPongPool,
    RegisteredMaterialShader, ResourceTextureStore,
};
use crate::pipeline_builder::{
    BackgroundBuilder, PipelineCache, PipelinePreparation, PipelineReadiness, PipelineWaker,
};
use crate::quality::{AccessibilityOverrides, QualityBudget};
use crate::shaders::{compile_all_builtins, BuiltinShader};
use crate::wgsl::{CompiledShader, DiskShaderCache};

/// A program a frame may draw with that is linked once per backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ProgramKey {
    Effect(BuiltinEffect),
    Mesh,
    /// A custom material shader by id and registration generation.
    Material(ShaderId, u64),
}

/// What compiling and linking one program needs, owned so it can run on
/// the build thread.
struct ProgramJob {
    key: ProgramKey,
    material: Option<Arc<CompiledShader>>,
}

impl ProgramJob {
    fn label(&self) -> &'static str {
        match self.key {
            ProgramKey::Effect(effect) => effect.name(),
            ProgramKey::Mesh => "seeddesk_mesh3d",
            ProgramKey::Material(..) => "seeddesk_custom_material",
        }
    }

    fn link(&self, gl: &glow::Context) -> Result<glow::Program, Gles3Error> {
        let translated;
        let compiled = match (self.key, &self.material) {
            (ProgramKey::Effect(effect), _) => {
                translated = effects::compile(effect, None)
                    .map_err(|e| Gles3Error::ShaderValidationFailed(format!("{e:#}")))?;
                &translated
            }
            (ProgramKey::Mesh, _) => {
                translated = pass3d::compile_mesh_shader()
                    .map_err(|e| Gles3Error::ShaderValidationFailed(format!("{e:#}")))?;
                &translated
            }
            (ProgramKey::Material(..), Some(material)) => material.as_ref(),
            (ProgramKey::Material(..), None) => {
                return Err(Gles3Error::ShaderValidationFailed(
                    "a custom material program needs its shader".to_owned(),
                ))
            }
        };
        link_compiled_program(gl, self.label(), compiled)
    }
}

/// The EGL objects a shared build context is created from, as addresses so
/// they can move to the build thread.
#[derive(Clone, Copy)]
struct SharedContextHandles {
    display: usize,
    context: usize,
    surface: Option<usize>,
}

/// An EGL context sharing objects with the drawing context, current on the
/// build thread: programs linked in it are used by the drawing context.
struct SharedGlContext {
    egl: khronos_egl::DynamicInstance<khronos_egl::EGL1_5>,
    display: khronos_egl::Display,
    context: khronos_egl::Context,
    surface: Option<khronos_egl::Surface>,
    gl: glow::Context,
}

impl SharedGlContext {
    fn make_current_here(handles: SharedContextHandles) -> Result<Self, String> {
        let egl = load_egl().map_err(|e| format!("{e:#}"))?;
        // SAFETY: the addresses are the display, context and surface the
        // drawing backend created for this thread, alive until it joins it.
        let (display, context, surface) = unsafe {
            (
                khronos_egl::Display::from_ptr(handles.display as khronos_egl::EGLDisplay),
                khronos_egl::Context::from_ptr(handles.context as khronos_egl::EGLContext),
                handles
                    .surface
                    .map(|s| khronos_egl::Surface::from_ptr(s as khronos_egl::EGLSurface)),
            )
        };
        egl.make_current(display, surface, surface, Some(context))
            .map_err(|e| format!("the shared GL context could not be made current: {e}"))?;
        // SAFETY: the shared ES 3.0 context is current on this thread and
        // `get_proc_address` returns its entry points.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name)
                    .map_or(std::ptr::null(), |f| f as *const c_void)
            })
        };
        Ok(Self {
            egl,
            display,
            context,
            surface,
            gl,
        })
    }

    /// Links job and calls glFinish so the drawing context sees the completed program on bind.
    fn link(&self, job: &ProgramJob) -> Result<glow::Program, String> {
        let program = job.link(&self.gl).map_err(|e| e.to_string())?;
        // SAFETY: the context is current on this thread.
        unsafe { self.gl.finish() };
        Ok(program)
    }
}

impl Drop for SharedGlContext {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        if let Some(surface) = self.surface.take() {
            let _ = self.egl.destroy_surface(self.display, surface);
        }
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}

type ProgramBuilder =
    BackgroundBuilder<ProgramKey, Result<SharedGlContext, String>, Result<glow::Program, String>>;

/// `EGL_PLATFORM_SURFACELESS_MESA` extension token for headless EGL displays.
const EGL_PLATFORM_SURFACELESS_MESA: khronos_egl::Enum = 0x31DD;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gles3Error {
    EglUnavailable(String),
    NoDisplay,
    InitializeFailed(String),
    BindApiFailed(String),
    NoConfig,
    ContextCreationFailed(String),
    MakeCurrentFailed(String),
    UnsupportedVersion {
        major: u32,
        minor: u32,
        is_embedded: bool,
    },
    ShaderValidationFailed(String),
    ShaderCompileFailed {
        name: String,
        log: String,
    },
    ProgramLinkFailed {
        name: String,
        log: String,
    },
    FramebufferIncomplete {
        status: u32,
    },
    GlObjectCreationFailed(&'static str),
    InvalidViewport {
        width: u32,
        height: u32,
    },
}

impl fmt::Display for Gles3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EglUnavailable(msg) => write!(f, "EGL is unavailable: {msg}"),
            Self::NoDisplay => f.write_str("no headless EGL display is available"),
            Self::InitializeFailed(msg) => write!(f, "EGL initialization failed: {msg}"),
            Self::BindApiFailed(msg) => write!(f, "failed to bind OpenGL ES API: {msg}"),
            Self::NoConfig => f.write_str("no compatible OpenGL ES 3.0 EGL config found"),
            Self::ContextCreationFailed(msg) => write!(f, "EGL context creation failed: {msg}"),
            Self::MakeCurrentFailed(msg) => write!(f, "failed to make EGL context current: {msg}"),
            Self::UnsupportedVersion {
                major,
                minor,
                is_embedded,
            } => write!(
                f,
                "GL version {major}.{minor} (embedded={is_embedded}) does not meet Tier 1 (ES 3.0 / GL 3.3)"
            ),
            Self::ShaderValidationFailed(msg) => write!(f, "WGSL -> GLSL translation failed: {msg}"),
            Self::ShaderCompileFailed { name, log } => {
                write!(f, "GLES shader `{name}` compile failed: {log}")
            }
            Self::ProgramLinkFailed { name, log } => {
                write!(f, "GLES program `{name}` link failed: {log}")
            }
            Self::FramebufferIncomplete { status } => {
                write!(f, "GLES framebuffer incomplete (status 0x{status:x})")
            }
            Self::GlObjectCreationFailed(kind) => write!(f, "failed to create GL object: {kind}"),
            Self::InvalidViewport { width, height } => {
                write!(f, "invalid GLES viewport dimensions {width}x{height}")
            }
        }
    }
}

impl std::error::Error for Gles3Error {}

/// Most scratch render targets (blur passes, backdrop copies, material
/// targets) kept between passes and frames.
const SCRATCH_TARGET_CAPACITY: usize = 8;

struct GlAtlasPage {
    generation: u64,
    width: u32,
    height: u32,
    texture: glow::Texture,
}

struct GlRenderTarget {
    width: u32,
    height: u32,
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    /// The depth renderbuffer meshes test against, on the frame target.
    depth: Option<glow::Renderbuffer>,
}

struct GlResourceTexture {
    generation: u64,
    width: u32,
    height: u32,
    texture: glow::Texture,
}

/// The GL copy of a CPU external surface, uploaded again only when the
/// surface's generation moves.
struct GlSurfaceUpload {
    generation: u64,
    /// How the texels carry alpha, kept current with the registration.
    alpha: SurfaceAlpha,
    width: u32,
    height: u32,
    texture: glow::Texture,
}

/// Tier 1 direct OpenGL ES 3.0 backend running headless on EGL.
pub struct Gles3Backend {
    /// Kept first so the background build thread and shared GL context drop before the display.
    programs: PipelineCache<ProgramKey, Result<SharedGlContext, String>, glow::Program>,
    egl: khronos_egl::DynamicInstance<khronos_egl::EGL1_5>,
    display: khronos_egl::Display,
    /// The config the drawing context, and the build context, use.
    config: khronos_egl::Config,
    surface: Option<khronos_egl::Surface>,
    context: khronos_egl::Context,
    gl: glow::Context,
    version: glow::Version,

    quad_program: glow::Program,
    sdf_program: glow::Program,
    blur_program: glow::Program,
    present_program: glow::Program,

    quad_vao: glow::VertexArray,
    sdf_vao: glow::VertexArray,
    /// Whether this context draws into half-float and into float textures,
    /// which OpenGL ES 3.0 leaves to extensions.
    float_targets: [bool; 2],
    empty_vao: glow::VertexArray,
    vbo: glow::Buffer,
    ubo: glow::Buffer,
    fallback_texture: glow::Texture,

    atlas_pages: Vec<Option<GlAtlasPage>>,
    /// The output scale vectors and glyphs are rasterized at.
    scale_percent: u16,
    target: Option<GlRenderTarget>,
    resource_textures: BTreeMap<ResourceId, GlResourceTexture>,
    /// Persistent ping-pong simulation framebuffer textures, each in its own format.
    ping_pong: PingPongPool<GlRenderTarget>,
    /// The render target whose ping-pong simulations the frames advance.
    render_target_key: u64,
    /// Released ping-pong targets not deleted yet: the context could not be
    /// made current when they were released.
    unreleased_targets: Vec<GlRenderTarget>,
    /// The straight-alpha output the present pass writes and readback reads.
    present_target: Option<GlRenderTarget>,
    /// The encode LUT texture of the output transform last presented with
    /// (`None` for the identity curve), uploaded again only when it changes.
    encode_luts: Option<(Option<[TransferLut; 3]>, glow::Texture)>,
    surface_uploads: BTreeMap<SurfaceId, GlSurfaceUpload>,
    scratch_targets: RefCell<Vec<GlRenderTarget>>,
    texture_allocations: Cell<u64>,
    /// How many more scratch target requests, group layers included,
    /// succeed before every later one fails, as a GL allocation failing
    /// mid-frame does; `None` fails none.
    #[cfg(test)]
    fail_target_requests_after: Cell<Option<u32>>,
    #[cfg(test)]
    fail_make_current: Cell<bool>,
}

/// Refcounts process-wide EGLDisplay handles because eglTerminate destroys a shared display for all
/// backends.
static DISPLAY_USERS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

fn acquire_display(
    egl: &khronos_egl::DynamicInstance<khronos_egl::EGL1_5>,
    display: khronos_egl::Display,
) -> Result<(), khronos_egl::Error> {
    let mut users = DISPLAY_USERS.lock().unwrap_or_else(PoisonError::into_inner);
    egl.initialize(display)?;
    *users.entry(display.as_ptr() as usize).or_insert(0) += 1;
    Ok(())
}

/// Gives back one user's hold on `display`, terminating it when that was
/// the last.
fn release_display(
    egl: &khronos_egl::DynamicInstance<khronos_egl::EGL1_5>,
    display: khronos_egl::Display,
) {
    let mut users = DISPLAY_USERS.lock().unwrap_or_else(PoisonError::into_inner);
    let key = display.as_ptr() as usize;
    let last = match users.get_mut(&key) {
        Some(count) if *count > 1 => {
            *count -= 1;
            false
        }
        _ => {
            users.remove(&key);
            true
        }
    };
    if last {
        let _ = egl.terminate(display);
    }
}

impl Gles3Backend {
    /// Initializes a headless EGL ES 3.0 context, verifies Tier 1 version support,
    /// and compiles all four built-in GLSL ES 3.00 programs.
    pub fn new(shader_cache: Option<&DiskShaderCache>) -> Result<Self, Gles3Error> {
        let egl = load_egl().map_err(|e| Gles3Error::EglUnavailable(format!("{e:#}")))?;

        // Prefer surfaceless Mesa platform in headless environments, falling back
        // to DEFAULT_DISPLAY.
        let display = {
            // SAFETY: EGL_PLATFORM_SURFACELESS_MESA with DEFAULT_DISPLAY and an
            // empty attribute list is valid per EGL_MESA_platform_surfaceless.
            let surfaceless = unsafe {
                egl.get_platform_display(
                    EGL_PLATFORM_SURFACELESS_MESA,
                    khronos_egl::DEFAULT_DISPLAY,
                    &[khronos_egl::ATTRIB_NONE],
                )
            };
            match surfaceless {
                Ok(d) => d,
                Err(_) => {
                    // SAFETY: DEFAULT_DISPLAY is a valid native display sentinel.
                    unsafe { egl.get_display(khronos_egl::DEFAULT_DISPLAY) }
                        .ok_or(Gles3Error::NoDisplay)?
                }
            }
        };

        acquire_display(&egl, display).map_err(|e| Gles3Error::InitializeFailed(e.to_string()))?;

        let teardown_egl = |surface: Option<khronos_egl::Surface>,
                            context: Option<khronos_egl::Context>,
                            current: bool| {
            if current {
                let _ = egl.make_current(display, None, None, None);
            }
            if let Some(ctx) = context {
                let _ = egl.destroy_context(display, ctx);
            }
            if let Some(s) = surface {
                let _ = egl.destroy_surface(display, s);
            }
            release_display(&egl, display);
        };

        if let Err(e) = egl.bind_api(khronos_egl::OPENGL_ES_API) {
            teardown_egl(None, None, false);
            return Err(Gles3Error::BindApiFailed(e.to_string()));
        }

        let config = match egl.choose_first_config(display, &config_attributes()) {
            Ok(Some(cfg)) => cfg,
            _ => {
                teardown_egl(None, None, false);
                return Err(Gles3Error::NoConfig);
            }
        };

        let pbuffer_attribs = [
            khronos_egl::WIDTH,
            1,
            khronos_egl::HEIGHT,
            1,
            khronos_egl::NONE,
        ];
        let surface = egl
            .create_pbuffer_surface(display, config, &pbuffer_attribs)
            .ok();

        let context = match egl.create_context(display, config, None, &context_attributes()) {
            Ok(ctx) => ctx,
            Err(e) => {
                teardown_egl(surface, None, false);
                return Err(Gles3Error::ContextCreationFailed(e.to_string()));
            }
        };

        if let Err(e) = egl.make_current(display, surface, surface, Some(context)) {
            teardown_egl(surface, Some(context), false);
            return Err(Gles3Error::MakeCurrentFailed(e.to_string()));
        }

        // SAFETY: The EGL ES 3.0 context is current on this thread, and
        // `egl.get_proc_address` returns valid function pointers for GLES 3.0 entry points.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name)
                    .map_or(std::ptr::null(), |f| f as *const c_void)
            })
        };

        let version = gl.version().clone();
        if !supports_tier(&version) {
            teardown_egl(surface, Some(context), true);
            return Err(Gles3Error::UnsupportedVersion {
                major: version.major,
                minor: version.minor,
                is_embedded: version.is_embedded,
            });
        }

        let builtins = match compile_all_builtins(shader_cache) {
            Ok(builtins) => builtins,
            Err(e) => {
                teardown_egl(surface, Some(context), true);
                return Err(Gles3Error::ShaderValidationFailed(format!("{e:#}")));
            }
        };

        struct GlInitObjects {
            quad_program: glow::Program,
            sdf_program: glow::Program,
            blur_program: glow::Program,
            present_program: glow::Program,
            quad_vao: glow::VertexArray,
            sdf_vao: glow::VertexArray,
            float_targets: [bool; 2],
            empty_vao: glow::VertexArray,
            vbo: glow::Buffer,
            ubo: glow::Buffer,
            fallback_texture: glow::Texture,
        }

        let init_result = (|| -> Result<GlInitObjects, Gles3Error> {
            let mut linked = Vec::with_capacity(4);
            for (shader, compiled) in [
                (BuiltinShader::Quad, &builtins.quad),
                (BuiltinShader::SdfBox, &builtins.sdf_box),
                (BuiltinShader::Blur, &builtins.blur),
                (BuiltinShader::Present, &builtins.present),
            ] {
                match link_compiled_program(&gl, shader.label(), compiled) {
                    Ok(program) => linked.push(program),
                    Err(err) => {
                        // SAFETY: Context is current; cleaning up partially created programs.
                        unsafe {
                            for program in linked {
                                gl.delete_program(program);
                            }
                        }
                        return Err(err);
                    }
                }
            }
            let [quad_program, sdf_program, blur_program, present_program] =
                linked.try_into().expect("four built-in programs linked");

            // SAFETY: Context is current; creating GL VAOs, buffers, and 1x1 fallback texture.
            let (quad_vao, sdf_vao, float_targets, empty_vao, vbo, ubo, fallback_texture) = unsafe {
                let vbo = gl
                    .create_buffer()
                    .map_err(|_| Gles3Error::GlObjectCreationFailed("vbo"))?;
                let ubo = gl
                    .create_buffer()
                    .map_err(|_| Gles3Error::GlObjectCreationFailed("ubo"))?;

                let quad_vao = create_instanced_vec4_vao(
                    &gl,
                    vbo,
                    5,
                    std::mem::size_of::<QuadInstance>() as i32,
                    "quad_vao",
                )?;
                let sdf_vao = create_instanced_vec4_vao(
                    &gl,
                    vbo,
                    11,
                    std::mem::size_of::<SdfBoxInstance>() as i32,
                    "sdf_vao",
                )?;
                let float_targets = [
                    draws_into(&gl, PingPongFormat::Rgba16f)?,
                    draws_into(&gl, PingPongFormat::Rgba32f)?,
                ];

                let empty_vao = gl
                    .create_vertex_array()
                    .map_err(|_| Gles3Error::GlObjectCreationFailed("empty_vao"))?;
                gl.bind_vertex_array(None);
                gl.bind_buffer(glow::ARRAY_BUFFER, None);

                let fallback_texel = [u8::MAX; 4];
                let fallback_texture =
                    create_gl_texture(&gl, 1, 1, PingPongFormat::Rgba8, Some(&fallback_texel))?;
                (
                    quad_vao,
                    sdf_vao,
                    float_targets,
                    empty_vao,
                    vbo,
                    ubo,
                    fallback_texture,
                )
            };

            Ok(GlInitObjects {
                quad_program,
                sdf_program,
                blur_program,
                present_program,
                quad_vao,
                sdf_vao,
                float_targets,
                empty_vao,
                vbo,
                ubo,
                fallback_texture,
            })
        })();

        match init_result {
            Ok(objs) => Ok(Self {
                programs: PipelineCache::new("program"),
                egl,
                display,
                config,
                surface,
                context,
                gl,
                version,
                quad_program: objs.quad_program,
                sdf_program: objs.sdf_program,
                blur_program: objs.blur_program,
                present_program: objs.present_program,
                quad_vao: objs.quad_vao,
                sdf_vao: objs.sdf_vao,
                float_targets: objs.float_targets,
                empty_vao: objs.empty_vao,
                vbo: objs.vbo,
                ubo: objs.ubo,
                fallback_texture: objs.fallback_texture,
                atlas_pages: Vec::new(),
                scale_percent: 100,
                target: None,
                resource_textures: BTreeMap::new(),
                ping_pong: PingPongPool::new(),
                render_target_key: 0,
                unreleased_targets: Vec::new(),
                present_target: None,
                encode_luts: None,
                surface_uploads: BTreeMap::new(),
                scratch_targets: RefCell::new(Vec::new()),
                texture_allocations: Cell::new(0),
                #[cfg(test)]
                fail_target_requests_after: Cell::new(None),
                #[cfg(test)]
                fail_make_current: Cell::new(false),
            }),
            Err(err) => {
                teardown_egl(surface, Some(context), true);
                Err(err)
            }
        }
    }

    pub fn gl_version(&self) -> &glow::Version {
        &self.version
    }

    fn make_current(&self) -> Result<(), Gles3Error> {
        #[cfg(test)]
        if self.fail_make_current.get() {
            return Err(Gles3Error::MakeCurrentFailed("the test failed it".into()));
        }
        self.egl
            .make_current(self.display, self.surface, self.surface, Some(self.context))
            .map_err(|e| Gles3Error::MakeCurrentFailed(e.to_string()))
    }

    /// Sets the output scale the following frames rasterize vectors and
    /// look up glyphs at, so they stay crisp under a HiDPI viewport camera.
    pub fn set_scale_percent(&mut self, scale_percent: u16) {
        self.scale_percent = scale_percent.max(1);
    }

    /// Synchronizes only dirty sub-regions of `atlas` to GLES 2D textures.
    pub fn sync_atlas(&mut self, atlas: &mut TextureAtlas) -> Result<(), Gles3Error> {
        self.make_current()?;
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
                Some(p) => p.generation != gen || p.width != pw || p.height != ph,
                None => true,
            };
            if needs_create {
                if let Some(old) = self.atlas_pages[page_idx].take() {
                    // SAFETY: Context is current; `old.texture` is owned by this backend.
                    unsafe {
                        self.gl.delete_texture(old.texture);
                    }
                }
                // A page whose memory was freed holds nothing to sample.
                if pw == 0 || ph == 0 {
                    continue;
                }
                let initial = atlas.page_pixels(page_idx).map(|(p, _, _)| p);
                // SAFETY: Context is current; initial slice matches `pw * ph * 4`.
                let texture = unsafe { self.new_texture(pw, ph, PingPongFormat::Rgba8, initial)? };
                self.atlas_pages[page_idx] = Some(GlAtlasPage {
                    generation: gen,
                    width: pw,
                    height: ph,
                    texture,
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
            // SAFETY: Context is current; upload dimensions were validated by `TextureAtlas`.
            unsafe {
                self.gl.bind_texture(glow::TEXTURE_2D, Some(page.texture));
                self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                self.gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    upload.x as i32,
                    upload.y as i32,
                    upload.width as i32,
                    upload.height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&upload.rgba)),
                );
            }
        }
        Ok(())
    }

    /// Renders `evaluated` via instanced GLES 3.0 passes into an offscreen RGBA8
    /// FBO and reads back tightly packed top-down RGBA8 pixels.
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
    ) -> Result<(Vec<u8>, FramePassTimings), Gles3Error> {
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
        )
    }

    /// Drops ping-pong simulation `id`; returns whether it existed.
    pub fn reset_ping_pong(&mut self, id: pass3d::PingPongId) -> bool {
        let pairs = self.ping_pong.remove(id);
        let existed = !pairs.is_empty();
        self.release_ping_pong_pairs(pairs);
        existed
    }

    /// Chooses the render target whose ping-pong simulations the following
    /// frames advance; each target keeps its own.
    pub fn set_render_target_key(&mut self, key: u64) {
        self.render_target_key = key;
        self.ping_pong.set_target(key);
    }

    pub fn forget_render_target(&mut self, key: u64) {
        let pairs = self.ping_pong.forget_target(key);
        self.release_ping_pong_pairs(pairs);
    }

    fn release_ping_pong_pairs(&mut self, pairs: Vec<[GlRenderTarget; 2]>) {
        self.unreleased_targets.extend(pairs.into_iter().flatten());
        self.delete_unreleased_targets();
    }

    /// Deletes the released ping-pong targets, or, when the context cannot
    /// be made current now, says so and keeps them for the next time it is.
    fn delete_unreleased_targets(&mut self) {
        if self.unreleased_targets.is_empty() {
            return;
        }
        match self.make_current() {
            Ok(()) => {
                for target in self.unreleased_targets.drain(..) {
                    // SAFETY: the context is current and the target is owned here.
                    unsafe { delete_render_target(&self.gl, target) };
                }
            }
            Err(error) => tracing::warn!(
                error = %error,
                targets = self.unreleased_targets.len(),
                "released ping-pong targets are deleted once the GL context can be made current"
            ),
        }
    }

    pub fn clear_ping_pong_targets(&mut self) {
        let pairs = self.ping_pong.drain();
        self.release_ping_pong_pairs(pairs);
    }

    /// How many passes have written ping-pong simulation `id`.
    pub fn ping_pong_iterations(&self, id: pass3d::PingPongId) -> Option<u64> {
        self.ping_pong.peek(id).map(|e| e.iterations)
    }

    pub fn ping_pong_target_count(&self) -> usize {
        self.ping_pong.len()
    }

    /// Lets `after` more scratch target requests, group layers included,
    /// succeed and fails every later one, or with `None` none, so a test can
    /// fail a frame part of the way through.
    #[cfg(test)]
    pub(crate) fn fail_target_requests_after(&self, after: Option<u32>) {
        self.fail_target_requests_after.set(after);
    }

    #[cfg(test)]
    pub(crate) fn fail_make_current(&self, fail: bool) {
        self.fail_make_current.set(fail);
    }

    #[cfg(test)]
    pub(crate) fn unreleased_target_count(&self) -> usize {
        self.unreleased_targets.len()
    }

    /// The framebuffer and texture of the target the frame draws into now:
    /// the innermost open group layer, or the frame's own target.
    fn current_target(&self) -> (glow::Framebuffer, glow::Texture) {
        let target = self.target.as_ref().expect("the frame's target exists");
        (target.fbo, target.texture)
    }

    /// Opens a group layer as the frame's active draw target, clearing only
    /// its bounding rect to transparent.
    ///
    /// SAFETY: Caller must have this backend's context current.
    unsafe fn open_layer(
        &mut self,
        layer_of: GroupLayer,
        viewport: [u32; 2],
        parents: &mut Vec<Option<GlRenderTarget>>,
    ) -> Result<(), Gles3Error> {
        let [width, height] = viewport;
        // A layer holding a mesh has its own depth renderbuffer, as
        // the frame's target has.
        // SAFETY: guaranteed by the caller.
        let layer = unsafe { self.take_scratch(width, height, layer_of.has_mesh)? };
        // Only the layer's rect is composited, so only it is
        // cleared. Rows run top down from row 0, as the scene's do.
        let [x0, y0, x1, y1] = layer_of.rect;
        // SAFETY: guaranteed by the caller; the layer is owned here.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(layer.fbo));
            self.gl.viewport(0, 0, width as i32, height as i32);
            self.gl.enable(glow::SCISSOR_TEST);
            self.gl
                .scissor(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
            self.gl.disable(glow::SCISSOR_TEST);
        }
        parents.push(self.target.replace(layer));
        Ok(())
    }

    /// Composites the innermost open group layer onto its parent target
    /// through `quad` and returns the layer to the scratch pool.
    ///
    /// SAFETY: Caller must have this backend's context current.
    unsafe fn close_layer(
        &mut self,
        viewport: [u32; 2],
        screen: &ScreenUniform,
        quad: &QuadInstance,
        parents: &mut Vec<Option<GlRenderTarget>>,
    ) {
        let [width, height] = viewport;
        let Some(parent) = parents.pop() else {
            debug_assert!(false, "a group layer closes only once it is open");
            return;
        };
        let Some(drawn) = std::mem::replace(&mut self.target, parent) else {
            debug_assert!(false, "an open group layer is the frame's target");
            return;
        };
        let (target_fbo, _) = self.current_target();
        // SAFETY: guaranteed by the caller; both targets are owned here.
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(target_fbo));
            self.gl.viewport(0, 0, width as i32, height as i32);
            self.gl.enable(glow::BLEND);
            self.gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            draw_quads(
                &self.gl,
                self.quad_program,
                self.quad_vao,
                self.vbo,
                self.ubo,
                screen,
                drawn.texture,
                std::slice::from_ref(quad),
            );
            self.give_scratch(drawn);
        }
    }

    /// Gives back the target a frame that failed with group layers still
    /// open was drawing into, returning those layers to the scratch pool.
    fn close_open_layers(&mut self, parents: &mut Vec<Option<GlRenderTarget>>) {
        while let Some(parent) = parents.pop() {
            if let Some(layer) = std::mem::replace(&mut self.target, parent) {
                // SAFETY: the frame that opened the layer made the context
                // current, and it still is.
                unsafe { self.give_scratch(layer) };
            }
        }
    }

    /// [`Self::render_to_rgba8`] with the custom material shaders, resource
    /// textures and pointer that meshes and custom material passes use.
    #[allow(clippy::too_many_arguments)]
    pub fn render_to_rgba8_with_pass3d(
        &mut self,
        evaluated: &EvaluatedScene,
        viewport: [u32; 2],
        _color_mode: ColorSpaceMode,
        output_transform: &OutputColorTransform,
        budget: QualityBudget,
        overrides: AccessibilityOverrides,
        background: ColorRgba,
        atlas: &mut TextureAtlas,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
        frame: &FrameInputs,
        pass3d_frame: &Pass3dFrame<'_>,
    ) -> Result<(Vec<u8>, FramePassTimings), Gles3Error> {
        let [width, height] = viewport;
        if width == 0 || height == 0 {
            return Err(Gles3Error::InvalidViewport { width, height });
        }

        #[allow(clippy::disallowed_methods)]
        let frame_start = Instant::now();
        let mut timings = FramePassTimings::default();

        // Nothing this frame places is evicted for what it places later.
        atlas.begin_frame();
        // Rasterize background decorative glyphs and VectorPath nodes into
        // `atlas` prior to GL texture upload so GPU tiers see them on frame 1.
        let _ = crate::sandbox::text_decor::rasterize_evaluated_background_glyphs(
            evaluated,
            atlas,
            self.scale_percent,
        );
        let vector_regions = cache_scene_vectors(evaluated, atlas, self.scale_percent, viewport);

        self.sync_atlas(atlas)?;
        self.delete_unreleased_targets();
        self.ensure_target(width, height)?;
        self.ensure_present_target(width, height)?;
        self.ensure_encode_luts(output_transform)?;
        self.sync_surface_uploads(evaluated, external_surfaces)?;
        {
            let gl = &self.gl;
            self.programs.begin_frame(|old| {
                // SAFETY: the context is current and the program is owned here.
                unsafe { gl.delete_program(old) };
            });
        }

        let lowered = lower_scene(
            evaluated,
            viewport,
            false,
            self.scale_percent,
            budget,
            overrides,
            atlas,
            &vector_regions,
            pass3d_frame,
            |id| {
                self.surface_uploads.get(&id).map(|ext| ResolvedSurface {
                    width: ext.width,
                    height: ext.height,
                    alpha: ext.alpha,
                    y_inverted: false,
                    is_gpu: false,
                })
            },
        );

        for op in &lowered.ops {
            match *op {
                BatchOp::Effect { effect, .. } => {
                    self.ensure_program(ProgramKey::Effect(effect), None)?;
                }
                BatchOp::CombinedDeformEffect { .. } => {
                    self.ensure_program(ProgramKey::Effect(BuiltinEffect::Deform), None)?;
                }
                _ => {}
            }
        }
        if lowered.has_mesh {
            self.ensure_program(ProgramKey::Mesh, None)?;
        }
        {
            let gl = &self.gl;
            self.programs.retain(
                |key| match *key {
                    ProgramKey::Material(id, generation) => pass3d_frame
                        .registry
                        .get(id)
                        .is_some_and(|s| s.generation == generation),
                    ProgramKey::Effect(_) | ProgramKey::Mesh => true,
                },
                |program| {
                    // SAFETY: the context is current and the program is owned here.
                    unsafe { gl.delete_program(program) };
                },
            );
        }
        for plan in &lowered.custom_plans {
            let key = ProgramKey::Material(plan.shader.shader_id, plan.shader.generation);
            if let Err(error) = self.ensure_program(key, Some(plan.shader)) {
                // The pass is skipped; the rest of the frame still draws.
                tracing::warn!(error = %error, "custom material pass skipped");
            }
            if let Some(id) = plan.ping_pong {
                if let Some(format) = self.target_format(plan.format) {
                    self.ensure_ping_pong(id, plan.target_size, format)?;
                }
            }
        }
        for plan in &lowered.combined_plans {
            let key = ProgramKey::Material(plan.shader.shader_id, plan.shader.generation);
            if let Err(error) = self.ensure_program(key, Some(plan.shader)) {
                tracing::warn!(error = %error, "combined window effect shader skipped");
            }
        }
        self.sync_resource_textures(pass3d_frame.resources, &lowered.needed_resources)?;
        // The frame draws in a closure, so the ping-pong simulations and the
        // frame's target come back on every path, a frame failing part of
        // the way through included.
        let mut ping_pong = std::mem::take(&mut self.ping_pong);
        let mut layer_parents: Vec<Option<GlRenderTarget>> = Vec::new();
        // A closure called at once stands in for a `try` block here.
        #[allow(clippy::redundant_closure_call)]
        let drawn = (|| -> Result<Vec<u8>, Gles3Error> {
            // SAFETY: Context is current; all GL handles belong to `self` and stay valid for this draw.
            unsafe {
                let (root_fbo, root_tex) = self.current_target();
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(root_fbo));
                self.gl.viewport(0, 0, width as i32, height as i32);
                self.gl.disable(glow::DEPTH_TEST);
                self.gl.disable(glow::CULL_FACE);
                self.gl.enable(glow::BLEND);
                self.gl.blend_func_separate(
                    glow::SRC_ALPHA,
                    glow::ONE_MINUS_SRC_ALPHA,
                    glow::ONE,
                    glow::ONE_MINUS_SRC_ALPHA,
                );
                self.gl.clear_color(
                    background.0[0],
                    background.0[1],
                    background.0[2],
                    background.0[3],
                );
                self.gl.clear(glow::COLOR_BUFFER_BIT);

                // `naga::back::glsl` enables `ADJUST_COORDINATE_SPACE` by default,
                // negating `gl_Position.y` so WGSL top-down NDC already lands at FBO row 0.
                let screen = ScreenUniform {
                    size: [width as f32, height as f32, 0.0, 0.0],
                };
                upload_ubo(&self.gl, self.ubo, bytemuck::bytes_of(&screen));

                for op in &lowered.ops {
                    match *op {
                        BatchOp::LayerBegin(layer) => {
                            self.open_layer(layer, viewport, &mut layer_parents)?;
                        }
                        BatchOp::LayerEnd { quad } => {
                            self.close_layer(
                                viewport,
                                &screen,
                                &lowered.quads[quad as usize],
                                &mut layer_parents,
                            );
                        }
                        BatchOp::Quads {
                            first,
                            end,
                            texture,
                        } => {
                            let tex = match texture {
                                TextureRef::AtlasPage(page_idx) => {
                                    match self.atlas_pages.get(page_idx) {
                                        Some(Some(page)) => page.texture,
                                        _ => continue,
                                    }
                                }
                                TextureRef::External(id) | TextureRef::ExternalGpu(id) => {
                                    match self.surface_uploads.get(&id) {
                                        Some(ext) => ext.texture,
                                        None => continue,
                                    }
                                }
                            };
                            draw_quads(
                                &self.gl,
                                self.quad_program,
                                self.quad_vao,
                                self.vbo,
                                self.ubo,
                                &screen,
                                tex,
                                &lowered.quads[first as usize..end as usize],
                            );
                        }
                        BatchOp::SdfBoxes { first, end } => {
                            let instances = &lowered.sdfs[first as usize..end as usize];
                            if let Ok(count) = i32::try_from(instances.len()) {
                                if count > 0 {
                                    upload_ubo(&self.gl, self.ubo, bytemuck::bytes_of(&screen));
                                    self.gl.use_program(Some(self.sdf_program));
                                    self.gl.bind_vertex_array(Some(self.sdf_vao));
                                    self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
                                    self.gl.buffer_data_u8_slice(
                                        glow::ARRAY_BUFFER,
                                        bytemuck::cast_slice(instances),
                                        glow::STREAM_DRAW,
                                    );
                                    self.gl.draw_arrays_instanced(glow::TRIANGLES, 0, 6, count);
                                }
                            }
                        }
                        BatchOp::BackdropBlur(blur) => {
                            let (target_fbo, target_tex) = self.current_target();
                            let ds = budget.blur_downsample.max(1);
                            let bw = (width / ds).max(1);
                            let bh = (height / ds).max(1);
                            let scratch = self.take_scratch(bw, bh, false)?;

                            self.gl
                                .bind_framebuffer(glow::FRAMEBUFFER, Some(scratch.fbo));
                            self.gl.viewport(0, 0, bw as i32, bh as i32);
                            self.gl.disable(glow::BLEND);
                            self.gl.use_program(Some(self.blur_program));
                            let h_u = BlurUniform::horizontal([bw, bh], viewport, 0.0, &blur);
                            upload_ubo(&self.gl, self.ubo, bytemuck::bytes_of(&h_u));
                            self.gl.active_texture(glow::TEXTURE0);
                            self.gl.bind_texture(glow::TEXTURE_2D, Some(target_tex));
                            self.gl.bind_vertex_array(Some(self.empty_vao));
                            self.gl.draw_arrays(glow::TRIANGLES, 0, 6);

                            self.gl
                                .bind_framebuffer(glow::FRAMEBUFFER, Some(target_fbo));
                            self.gl.viewport(0, 0, width as i32, height as i32);
                            self.gl.enable(glow::BLEND);
                            let v_u = BlurUniform::vertical(viewport, [bw, bh], ds, 0.0, &blur);
                            upload_ubo(&self.gl, self.ubo, bytemuck::bytes_of(&v_u));
                            self.gl
                                .bind_texture(glow::TEXTURE_2D, Some(scratch.texture));
                            self.gl.draw_arrays(glow::TRIANGLES, 0, 6);

                            self.give_scratch(scratch);
                        }
                        BatchOp::Effect {
                            node: node_idx,
                            effect,
                            still,
                            plain,
                            opacity,
                        } => {
                            let node = &evaluated.nodes[node_idx];
                            let clip_arr = clip_to_viewport(node.clip, viewport);
                            self.draw_effect(
                                node, opacity, effect, still, plain, viewport, clip_arr, frame,
                            )?;
                        }
                        BatchOp::CombinedDeformEffect {
                            node: node_idx,
                            plan: plan_idx,
                            opacity,
                        } => {
                            let (target_fbo, _) = self.current_target();
                            let node = &evaluated.nodes[node_idx];
                            let clip_arr = clip_to_viewport(node.clip, viewport);
                            self.draw_combined_deform_effect(
                                node,
                                &lowered.combined_plans[plan_idx],
                                opacity.clamp(0.0, 1.0),
                                clip_arr,
                                viewport,
                                frame,
                                pass3d_frame,
                            )?;
                            self.gl
                                .bind_framebuffer(glow::FRAMEBUFFER, Some(target_fbo));
                            self.gl.viewport(0, 0, width as i32, height as i32);
                        }
                        BatchOp::Mesh {
                            node: node_idx,
                            opacity,
                        } => {
                            let node = &evaluated.nodes[node_idx];
                            let clip_arr = clip_to_viewport(node.clip, viewport);
                            self.draw_mesh(
                                node,
                                opacity,
                                viewport,
                                clip_arr,
                                budget,
                                pass3d_frame,
                            )?;
                        }
                        BatchOp::CustomPass {
                            node: node_idx,
                            plan: plan_idx,
                            opacity,
                        } => {
                            let (target_fbo, _) = self.current_target();
                            let clip_arr =
                                clip_to_viewport(evaluated.nodes[node_idx].clip, viewport);
                            self.draw_custom_pass(
                                &lowered.custom_plans[plan_idx],
                                opacity.clamp(0.0, 1.0),
                                clip_arr,
                                viewport,
                                &screen,
                                &mut ping_pong,
                                frame,
                                pass3d_frame,
                            )?;
                            self.gl
                                .bind_framebuffer(glow::FRAMEBUFFER, Some(target_fbo));
                            self.gl.viewport(0, 0, width as i32, height as i32);
                        }
                    }
                }

                // The target holds premultiplied colour; the present pass writes
                // the straight-alpha output every tier returns, through the
                // output's colour transform.
                self.encode_present(root_tex, viewport, output_transform);

                let mut pixels = vec![0u8; width as usize * height as usize * 4];
                let present_fbo = self.present_target.as_ref().expect("created above").fbo;
                self.gl
                    .bind_framebuffer(glow::FRAMEBUFFER, Some(present_fbo));
                self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
                self.gl.read_pixels(
                    0,
                    0,
                    width as i32,
                    height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixels)),
                );
                Ok(pixels)
            }
        })();
        self.close_open_layers(&mut layer_parents);
        self.ping_pong = ping_pong;
        let pixels = drawn?;

        #[allow(clippy::disallowed_methods)]
        {
            timings.total_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            timings.shell_us = timings.total_us;
        }
        Ok((pixels, timings))
    }

    pub fn effect_program_count(&self) -> usize {
        self.programs
            .count_matching(|key| matches!(key, ProgramKey::Effect(_)))
    }

    /// Draws one built-in effect pass into the bound target framebuffer.
    #[allow(clippy::too_many_arguments)]
    fn draw_effect(
        &self,
        node: &seeddesk_scene::EvaluatedNode,
        opacity: f32,
        effect: BuiltinEffect,
        still: bool,
        plain: bool,
        viewport: [u32; 2],
        clip: [f32; 4],
        frame: &FrameInputs,
    ) -> Result<(), Gles3Error> {
        let Some(&program) = self.programs.get(&ProgramKey::Effect(effect)) else {
            return Ok(());
        };
        let Some(mut prepared) = prepare_effect(
            node,
            opacity,
            still,
            plain,
            viewport,
            false,
            clip,
            frame,
            |_| false,
        ) else {
            return Ok(());
        };
        let upload = prepared
            .surface
            .and_then(|id| self.surface_uploads.get(&id));
        let resource = prepared
            .resource
            .and_then(|id| self.resource_textures.get(&id));
        if let Some(ext) = upload {
            prepared.uniforms.source[0] = ext.width as f32;
            prepared.uniforms.source[1] = ext.height as f32;
            prepared.uniforms.flags = [1.0, 0.0, ext.alpha.shader_flag(), 0.0];
        } else if let Some(res) = resource {
            prepared.uniforms.source[0] = res.width as f32;
            prepared.uniforms.source[1] = res.height as f32;
            prepared.uniforms.flags = [1.0, 0.0, 0.0, 0.0];
        }
        // SAFETY: the context is current and the target framebuffer bound by
        // `render_to_rgba8`; every object created here is deleted before return.
        unsafe {
            let gl = &self.gl;
            let texture = if let Some(uploaded) = upload {
                uploaded.texture
            } else if let Some(res) = resource {
                res.texture
            } else {
                self.fallback_texture
            };
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            upload_ubo(gl, self.ubo, bytemuck::bytes_of(&prepared.uniforms));
            gl.use_program(Some(program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let draw_result = if let Some((vertices, indices)) = &prepared.mesh {
                draw_vertex3d_mesh(gl, vertices, indices)
            } else {
                gl.bind_vertex_array(Some(self.empty_vao));
                gl.draw_arrays(glow::TRIANGLES, 0, 6);
                Ok(())
            };
            gl.enable(glow::BLEND);
            gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            draw_result?;
        }
        Ok(())
    }

    /// Links programs in a background shared GL context per `preparation` and pre-requests all
    /// built-in programs.
    /// Falls back to linking on first use when no shared context is available.
    pub fn set_pipeline_preparation(&mut self, preparation: &PipelinePreparation) {
        if !preparation.in_background() {
            self.programs.stop_background();
            return;
        }
        if self.programs.is_background() {
            return;
        }
        let context = match self.egl.create_context(
            self.display,
            self.config,
            Some(self.context),
            &context_attributes(),
        ) {
            Ok(context) => context,
            Err(error) => {
                tracing::warn!(error = %error, "no shared GL context; programs link on first use");
                return;
            }
        };
        let pbuffer = [
            khronos_egl::WIDTH,
            1,
            khronos_egl::HEIGHT,
            1,
            khronos_egl::NONE,
        ];
        let surface = self.surface.and_then(|_| {
            self.egl
                .create_pbuffer_surface(self.display, self.config, &pbuffer)
                .ok()
        });
        let handles = SharedContextHandles {
            display: self.display.as_ptr() as usize,
            context: context.as_ptr() as usize,
            surface: surface.map(|s| s.as_ptr() as usize),
        };
        match ProgramBuilder::spawn(preparation.thread_start_hook(), move || {
            SharedGlContext::make_current_here(handles)
        }) {
            Ok(builder) => self.programs.set_builder(Some(builder)),
            Err(error) => {
                tracing::warn!(error = %error, "no program build thread; programs link on first use");
                if let Some(surface) = surface {
                    let _ = self.egl.destroy_surface(self.display, surface);
                }
                let _ = self.egl.destroy_context(self.display, context);
                return;
            }
        }
        for effect in BuiltinEffect::ALL {
            self.request_program(ProgramKey::Effect(effect), None);
        }
        self.request_program(ProgramKey::Mesh, None);
    }

    /// Requests a registered custom material's program ahead of the frame
    /// that first draws it; without a build thread it is linked then.
    pub fn prepare_material_program(&mut self, shader: &RegisteredMaterialShader) {
        if self.programs.is_background() {
            self.request_program(
                ProgramKey::Material(shader.shader_id, shader.generation),
                Some(shader),
            );
        }
    }

    /// Whether the last frame drawn left out a program still building: it
    /// was drawn without that effect, and the next frame draws it again.
    pub fn frame_missed_programs(&self) -> bool {
        self.programs.frame_missed()
    }

    /// Calls `waker` when a program a frame left out is ready.
    pub fn set_program_waker(&mut self, waker: Option<PipelineWaker>) {
        self.programs.set_waker(waker);
    }

    /// Whether a frame left without a program is woken for when it is
    /// ready, rather than kept animating.
    pub fn wakes_for_programs(&self) -> bool {
        self.programs.wakes()
    }

    /// Whether a frame can draw `effect` now, requesting its program (and a
    /// wake once it is built) when it cannot yet.
    pub(crate) fn effect_readiness(&mut self, effect: BuiltinEffect) -> PipelineReadiness {
        let key = ProgramKey::Effect(effect);
        let gl = &self.gl;
        self.programs.readiness(
            key,
            || make_program_job(key, None),
            |old| {
                // SAFETY: the program is owned here and no longer drawn with.
                unsafe { gl.delete_program(old) };
            },
        )
    }

    /// Whether a frame can draw custom material `shader` in `format` now, requesting its
    /// program (and a wake once it is built) when it cannot yet.
    pub(crate) fn material_readiness(
        &mut self,
        shader: &RegisteredMaterialShader,
        format: PingPongFormat,
    ) -> PipelineReadiness {
        if self.target_format(format).is_none() {
            return PipelineReadiness::Unavailable;
        }
        let key = ProgramKey::Material(shader.shader_id, shader.generation);
        let gl = &self.gl;
        self.programs.readiness(
            key,
            || make_program_job(key, Some(Arc::clone(&shader.compiled))),
            |old| {
                // SAFETY: the program is owned here and no longer drawn with.
                unsafe { gl.delete_program(old) };
            },
        )
    }

    pub fn programs_pending(&self) -> bool {
        self.programs.has_pending()
    }

    /// Waits for every program requested so far and installs it. Tests and
    /// offline callers use it; a drawing thread never does.
    pub fn wait_for_programs(&mut self) {
        let gl = &self.gl;
        self.programs.wait_all(|old| {
            // SAFETY: the program is owned here and no longer drawn with.
            unsafe { gl.delete_program(old) };
        });
    }

    fn request_program(&mut self, key: ProgramKey, material: Option<&RegisteredMaterialShader>) {
        self.programs.request(key, || {
            make_program_job(key, material.map(|m| Arc::clone(&m.compiled)))
        });
    }

    /// Without a build thread, links `key` synchronously once (failing the frame on error); with
    /// one, requests it and omits it while building (`frame_missed_programs`).
    /// A program that failed to build remains omitted from all later frames.
    fn ensure_program(
        &mut self,
        key: ProgramKey,
        material: Option<&RegisteredMaterialShader>,
    ) -> Result<(), Gles3Error> {
        let gl = &self.gl;
        self.programs.ensure(
            key,
            || make_program_job(key, material.map(|m| Arc::clone(&m.compiled))),
            || {
                ProgramJob {
                    key,
                    material: material.map(|m| Arc::clone(&m.compiled)),
                }
                .link(gl)
            },
            |old| {
                // SAFETY: the program is owned here and no longer drawn with.
                unsafe { gl.delete_program(old) };
            },
        )
    }

    /// The format a simulation asking for `wanted` gets: half floats in place of
    /// floats this context cannot draw into, and `None` where it draws into
    /// neither. 8 bits never stand in, since they hold no state below 0 or
    /// past 1.
    pub fn target_format(&self, wanted: PingPongFormat) -> Option<PingPongFormat> {
        let [half, float] = self.float_targets;
        match wanted {
            PingPongFormat::Rgba8 => Some(PingPongFormat::Rgba8),
            PingPongFormat::Rgba32f if float => Some(PingPongFormat::Rgba32f),
            PingPongFormat::Rgba16f | PingPongFormat::Rgba32f => {
                half.then_some(PingPongFormat::Rgba16f)
            }
        }
    }

    /// Allocates simulation `id`'s two framebuffer textures of `size` in
    /// `format`, cleared to transparent, when it has none such.
    fn ensure_ping_pong(
        &mut self,
        id: pass3d::PingPongId,
        size: [u32; 2],
        format: PingPongFormat,
    ) -> Result<(), Gles3Error> {
        if self.ping_pong.get_mut(id, size, format).is_some() {
            return Ok(());
        }
        // SAFETY: the context is current; the targets are owned by the pool
        // and released through `delete_render_target`.
        unsafe {
            let make = || -> Result<GlRenderTarget, Gles3Error> {
                let target = self.new_render_target(size[0], size[1], false, format)?;
                self.gl
                    .bind_framebuffer(glow::FRAMEBUFFER, Some(target.fbo));
                self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
                Ok(target)
            };
            let a = make()?;
            let b = match make() {
                Ok(b) => b,
                Err(e) => {
                    delete_render_target(&self.gl, a);
                    return Err(e);
                }
            };
            for target in self
                .ping_pong
                .insert(id, size, format, [a, b])
                .into_iter()
                .flatten()
            {
                delete_render_target(&self.gl, target);
            }
        }
        Ok(())
    }

    /// Uploads the registered resource textures this frame binds when the
    /// GL copy is missing or older, and drops copies no longer registered.
    fn sync_resource_textures(
        &mut self,
        store: &ResourceTextureStore,
        needed: &[ResourceId],
    ) -> Result<(), Gles3Error> {
        let stale: Vec<ResourceId> = self
            .resource_textures
            .keys()
            .filter(|id| store.get(**id).is_none())
            .copied()
            .collect();
        for id in stale {
            if let Some(old) = self.resource_textures.remove(&id) {
                // SAFETY: the context is current and the texture is owned here.
                unsafe { self.gl.delete_texture(old.texture) };
            }
        }
        for id in needed {
            let Some(texture) = store.get(*id) else {
                continue;
            };
            if self
                .resource_textures
                .get(id)
                .is_some_and(|t| t.generation == texture.generation)
            {
                continue;
            }
            // SAFETY: the context is current; the slice holds width × height texels of the
            // format.
            let gl_texture = unsafe {
                self.new_texture(
                    texture.width,
                    texture.height,
                    texture.format,
                    Some(&texture.rgba),
                )?
            };
            if let Some(old) = self.resource_textures.insert(
                *id,
                GlResourceTexture {
                    generation: texture.generation,
                    width: texture.width,
                    height: texture.height,
                    texture: gl_texture,
                },
            ) {
                // SAFETY: the context is current and the texture is owned here.
                unsafe { self.gl.delete_texture(old.texture) };
            }
        }
        Ok(())
    }

    /// Draws one PBR-lite mesh into the bound target framebuffer, testing
    /// its depth renderbuffer cleared for this mesh.
    fn draw_mesh(
        &self,
        node: &seeddesk_scene::EvaluatedNode,
        opacity: f32,
        viewport: [u32; 2],
        clip: [f32; 4],
        budget: QualityBudget,
        pass3d_frame: &Pass3dFrame<'_>,
    ) -> Result<(), Gles3Error> {
        let NodeKind::Mesh3D {
            vertices,
            indices,
            material,
            lights,
            ..
        } = &node.kind
        else {
            return Ok(());
        };
        let Some(&program) = self.programs.get(&ProgramKey::Mesh) else {
            return Ok(());
        };
        let triangles = pass3d::valid_triangles(indices, vertices.len());
        if triangles.is_empty() {
            return Ok(());
        }
        let albedo = material
            .albedo_texture
            .and_then(|id| self.resource_textures.get(&id));
        let normal = material
            .normal_texture
            .and_then(|id| self.resource_textures.get(&id));
        let shading = pass3d::shading_for(budget, pass3d_frame, viewport, false, opacity, clip);
        let uniforms = pass3d::mesh_uniforms(
            node.world_transform,
            material,
            lights,
            albedo.map(|t| [t.width, t.height]),
            normal.map(|t| [t.width, t.height]),
            &shading,
        );
        // SAFETY: the context is current and the target framebuffer (with its
        // depth renderbuffer) bound by `render_to_rgba8_with_pass3d`; every
        // object created here is deleted before return.
        unsafe {
            let gl = &self.gl;
            upload_ubo(gl, self.ubo, bytemuck::bytes_of(&uniforms));
            gl.use_program(Some(program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(
                glow::TEXTURE_2D,
                Some(albedo.map_or(self.fallback_texture, |t| t.texture)),
            );
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(
                glow::TEXTURE_2D,
                Some(normal.map_or(self.fallback_texture, |t| t.texture)),
            );
            gl.active_texture(glow::TEXTURE0);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.depth_mask(true);
            gl.clear_depth_f32(1.0);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            let draw_result = draw_vertex3d_mesh(gl, vertices, &triangles);
            gl.disable(glow::DEPTH_TEST);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            draw_result?;
        }
        Ok(())
    }

    /// Runs one custom material pass into its framebuffer texture (advancing
    /// its ping-pong simulation) and shows it over the node's bounds. Leaves
    /// another framebuffer bound; the caller binds the frame target again.
    #[allow(clippy::too_many_arguments)]
    fn draw_custom_pass(
        &self,
        plan: &CustomPassPlan<'_>,
        opacity: f32,
        clip: [f32; 4],
        viewport: [u32; 2],
        screen: &ScreenUniform,
        ping_pong: &mut PingPongPool<GlRenderTarget>,
        frame: &FrameInputs,
        pass3d_frame: &Pass3dFrame<'_>,
    ) -> Result<(), Gles3Error> {
        let Some(&program) = self.programs.get(&ProgramKey::Material(
            plan.shader.shader_id,
            plan.shader.generation,
        )) else {
            return Ok(());
        };
        let Some(format) = self.target_format(plan.format) else {
            tracing::debug!(
                format = ?plan.format,
                "a simulation is left out: this OpenGL ES context cannot draw into float textures"
            );
            return Ok(());
        };
        let [width, height] = viewport;
        let size = plan.target_size;
        let target_fbo = self.target.as_ref().map(|t| t.fbo);
        let target_tex = self.target.as_ref().map(|t| t.texture);
        // SAFETY: the context is current with the frame target bound; every
        // temporary object created here is deleted before return.
        unsafe {
            let gl = &self.gl;
            let mut temporaries: Vec<GlRenderTarget> = Vec::new();
            let mut bound: [Option<(glow::Texture, [f32; 3])>; 2] = [None, None];
            for (slot, input) in plan.inputs.iter().take(2).enumerate() {
                let kind = pass3d::input_kind(*input);
                bound[slot] = match *input {
                    MaterialInput::PingPong(id) => ping_pong.peek(id).map(|e| {
                        (
                            e.read_prev().texture,
                            [e.size[0] as f32, e.size[1] as f32, kind],
                        )
                    }),
                    MaterialInput::Resource(id) => self
                        .resource_textures
                        .get(&id)
                        .map(|t| (t.texture, [t.width as f32, t.height as f32, kind])),
                    // The frame target holds premultiplied colour: the
                    // pass reads it straight.
                    MaterialInput::Backdrop => match target_tex {
                        Some(frame) => {
                            let converted =
                                match self.straight_encoded_input(frame, [width, height], false) {
                                    Ok(converted) => converted,
                                    Err(error) => {
                                        self.give_scratch_all(temporaries);
                                        return Err(error);
                                    }
                                };
                            let texture = converted.texture;
                            temporaries.push(converted);
                            Some((texture, [width as f32, height as f32, kind]))
                        }
                        None => None,
                    },
                    MaterialInput::Surface(id) => match self.surface_uploads.get(&id) {
                        Some(ext) if ext.alpha.is_premultiplied() || ext.alpha.is_opaque() => {
                            let converted = match self.straight_encoded_input(
                                ext.texture,
                                [ext.width, ext.height],
                                ext.alpha.is_opaque(),
                            ) {
                                Ok(converted) => converted,
                                Err(error) => {
                                    self.give_scratch_all(temporaries);
                                    return Err(error);
                                }
                            };
                            let texture = converted.texture;
                            temporaries.push(converted);
                            Some((texture, [ext.width as f32, ext.height as f32, kind]))
                        }
                        Some(ext) => {
                            Some((ext.texture, [ext.width as f32, ext.height as f32, kind]))
                        }
                        None => None,
                    },
                };
            }
            let iterations = plan
                .ping_pong
                .and_then(|id| ping_pong.peek(id))
                .map_or(0, |e| e.iterations);
            // A target that cannot be had gives the converted inputs back.
            let scratch = if plan.ping_pong.is_none() {
                match self.take_scratch(size[0], size[1], false) {
                    Ok(target) => Some(target),
                    Err(error) => {
                        self.give_scratch_all(temporaries);
                        return Err(error);
                    }
                }
            } else {
                None
            };
            if plan.advances(pass3d_frame.overrides, iterations) {
                let sizes = [bound[0].map(|(_, s)| s), bound[1].map(|(_, s)| s)];
                let uniforms = plan.uniforms(frame, iterations, opacity, pass3d_frame, sizes);
                let fbo = match (plan.ping_pong, &scratch) {
                    (Some(id), _) => ping_pong.peek(id).map(|e| e.write_next().fbo),
                    (None, Some(t)) => Some(t.fbo),
                    (None, None) => None,
                };
                if let Some(fbo) = fbo {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                    gl.viewport(0, 0, size[0] as i32, size[1] as i32);
                    gl.clear_color(0.0, 0.0, 0.0, 0.0);
                    gl.clear(glow::COLOR_BUFFER_BIT);
                    gl.disable(glow::BLEND);
                    upload_ubo(gl, self.ubo, bytemuck::bytes_of(&uniforms));
                    gl.use_program(Some(program));
                    for (unit, slot) in [(glow::TEXTURE0, 0), (glow::TEXTURE1, 1)] {
                        gl.active_texture(unit);
                        gl.bind_texture(
                            glow::TEXTURE_2D,
                            Some(bound[slot].map_or(self.fallback_texture, |(t, _)| t)),
                        );
                    }
                    gl.active_texture(glow::TEXTURE0);
                    gl.bind_vertex_array(Some(self.empty_vao));
                    gl.draw_arrays(glow::TRIANGLES, 0, 6);
                    gl.enable(glow::BLEND);
                    gl.active_texture(glow::TEXTURE1);
                    gl.bind_texture(glow::TEXTURE_2D, None);
                    gl.active_texture(glow::TEXTURE0);
                    if let Some(id) = plan.ping_pong {
                        if let Some(entry) = ping_pong.get_mut(id, size, format) {
                            entry.swap();
                        }
                    }
                }
            }
            // Float state is no picture: a pass showing it reads it, and the step shows nothing.
            let shown = match (plan.ping_pong, &scratch) {
                (Some(_), _) if format != PingPongFormat::Rgba8 => None,
                (Some(id), _) => ping_pong.peek(id).map(|e| e.read_prev().texture),
                (None, Some(t)) => Some(t.texture),
                (None, None) => None,
            };
            if let (Some(texture), Some(inst)) = (shown, custom_pass_quad(plan, opacity, clip, 0.0))
            {
                gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
                gl.viewport(0, 0, width as i32, height as i32);
                draw_quads(
                    gl,
                    self.quad_program,
                    self.quad_vao,
                    self.vbo,
                    self.ubo,
                    screen,
                    texture,
                    std::slice::from_ref(&inst),
                );
            }
            if let Some(t) = scratch {
                self.give_scratch(t);
            }
            self.give_scratch_all(temporaries);
        }
        Ok(())
    }

    /// Evaluates a combined `WindowEffect` into a bounded pooled scratch FBO and warps that
    /// intermediate image through `BuiltinEffect::Deform` onto the current target framebuffer.
    #[allow(clippy::too_many_arguments)]
    fn draw_combined_deform_effect(
        &self,
        node: &seeddesk_scene::EvaluatedNode,
        plan: &CombinedDeformEffectPlan<'_>,
        opacity: f32,
        clip: [f32; 4],
        viewport: [u32; 2],
        frame: &FrameInputs,
        pass3d_frame: &Pass3dFrame<'_>,
    ) -> Result<(), Gles3Error> {
        let Some(&deform_program) = self
            .programs
            .get(&ProgramKey::Effect(BuiltinEffect::Deform))
        else {
            return Ok(());
        };
        let Some(&mat_program) = self.programs.get(&ProgramKey::Material(
            plan.shader.shader_id,
            plan.shader.generation,
        )) else {
            // Defense-in-depth fallback if the custom shader failed linking synchronously.
            if let Some(effect) = node.surface_effect.as_deref() {
                if let Some(deform_only) =
                    crate::effects::deform::deform_only_stand_in(&node.kind, effect)
                {
                    let mut fallback = node.clone();
                    if let NodeKind::Mesh3D { material, .. } = &deform_only {
                        if let Some(surface_id) = crate::effects::deform::surface_of(material) {
                            fallback.clip = crate::effects::morph_stand_in_clip(
                                node.clip,
                                effect.window_bounds,
                                node.world_transform,
                                surface_id,
                                &frame.morph_reach,
                            );
                        }
                    }
                    fallback.kind = deform_only;
                    fallback.surface_effect = None;
                    let fallback_clip = clip_to_viewport(fallback.clip, viewport);
                    return self.draw_effect(
                        &fallback,
                        opacity,
                        BuiltinEffect::Deform,
                        false,
                        false,
                        viewport,
                        fallback_clip,
                        frame,
                    );
                }
            }
            return Ok(());
        };
        let Some(prepared) =
            prepare_combined_deform_mesh(node, plan, opacity, viewport, false, clip)
        else {
            return Ok(());
        };
        let [width, height] = viewport;
        let [pw, ph] = plan.target_size;
        let (target_fbo, target_tex) = self.current_target();
        // SAFETY: the context is current; every pooled scratch target is returned on all exits.
        unsafe {
            let gl = &self.gl;
            let mut temporaries: Vec<GlRenderTarget> = Vec::new();
            let mut bound: [Option<(glow::Texture, [f32; 3])>; 2] = [None, None];
            for (slot, input) in plan.inputs.iter().take(2).enumerate() {
                let kind = pass3d::input_kind(*input);
                bound[slot] = match *input {
                    MaterialInput::Surface(id) => match self.surface_uploads.get(&id) {
                        Some(ext) if ext.alpha.is_premultiplied() || ext.alpha.is_opaque() => {
                            let converted = match self.straight_encoded_input(
                                ext.texture,
                                [ext.width, ext.height],
                                ext.alpha.is_opaque(),
                            ) {
                                Ok(converted) => converted,
                                Err(error) => {
                                    self.give_scratch_all(temporaries);
                                    return Err(error);
                                }
                            };
                            let texture = converted.texture;
                            temporaries.push(converted);
                            Some((texture, [ext.width as f32, ext.height as f32, kind]))
                        }
                        Some(ext) => {
                            Some((ext.texture, [ext.width as f32, ext.height as f32, kind]))
                        }
                        None => None,
                    },
                    MaterialInput::Backdrop => {
                        let converted = match self.straight_encoded_input_region(
                            target_tex,
                            viewport,
                            plan.target_origin,
                            plan.backdrop_inv_scale(),
                            plan.target_size,
                            false,
                        ) {
                            Ok(converted) => converted,
                            Err(error) => {
                                self.give_scratch_all(temporaries);
                                return Err(error);
                            }
                        };
                        let texture = converted.texture;
                        temporaries.push(converted);
                        Some((texture, [pw as f32, ph as f32, kind]))
                    }
                    _ => None,
                };
            }
            let effect_target = match self.take_scratch(pw, ph, false) {
                Ok(target) => target,
                Err(error) => {
                    self.give_scratch_all(temporaries);
                    return Err(error);
                }
            };
            let sizes = [bound[0].map(|(_, s)| s), bound[1].map(|(_, s)| s)];
            let mat_uniforms = plan.uniforms(frame, pass3d_frame, sizes);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(effect_target.fbo));
            gl.viewport(0, 0, pw as i32, ph as i32);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.disable(glow::BLEND);
            upload_ubo(gl, self.ubo, bytemuck::bytes_of(&mat_uniforms));
            gl.use_program(Some(mat_program));
            for (unit, slot) in [(glow::TEXTURE0, 0), (glow::TEXTURE1, 1)] {
                gl.active_texture(unit);
                gl.bind_texture(
                    glow::TEXTURE_2D,
                    Some(bound[slot].map_or(self.fallback_texture, |(t, _)| t)),
                );
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_vertex_array(Some(self.empty_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.enable(glow::BLEND);

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target_fbo));
            gl.viewport(0, 0, width as i32, height as i32);
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            upload_ubo(gl, self.ubo, bytemuck::bytes_of(&prepared.uniforms));
            gl.use_program(Some(deform_program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(effect_target.texture));
            let draw_result = if let Some((vertices, indices)) = &prepared.mesh {
                draw_vertex3d_mesh(gl, vertices, indices)
            } else {
                Ok(())
            };
            gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            self.give_scratch(effect_target);
            self.give_scratch_all(temporaries);
            draw_result?;
        }
        Ok(())
    }

    /// Runs `present_program` from `source` into `dst_fbo` at `size` with
    /// `uniform`, sampling the cached encode LUTs on unit 1.
    ///
    /// SAFETY: Caller must have this backend's context current, with the
    /// encode LUTs ensured for this frame; leaves `dst_fbo` bound.
    unsafe fn run_present_pass(
        &self,
        dst_fbo: glow::Framebuffer,
        source: glow::Texture,
        size: [u32; 2],
        uniform: &PresentUniform,
    ) {
        let [width, height] = size;
        let luts = self.encode_luts.as_ref().expect("encode LUTs ensured").1;
        // SAFETY: guaranteed by the caller; every handle belongs to `self`.
        unsafe {
            let gl = &self.gl;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(dst_fbo));
            gl.viewport(0, 0, width as i32, height as i32);
            gl.disable(glow::BLEND);
            upload_ubo(gl, self.ubo, bytemuck::bytes_of(uniform));
            gl.use_program(Some(self.present_program));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(luts));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.bind_vertex_array(Some(self.empty_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.enable(glow::BLEND);
        }
    }

    /// `source`, a premultiplied or opaque encoded texture of `size`, drawn
    /// into a scratch target as straight encoded sRGB: how a custom material
    /// pass reads every input ([`crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL`]).
    /// The present program with no output transform is exactly that
    /// conversion, as on Tier 2. The caller returns the target to the pool.
    ///
    /// SAFETY: Caller must have this backend's context current, with the
    /// encode LUTs ensured for this frame; the framebuffer binding is left
    /// on the returned target.
    unsafe fn straight_encoded_input(
        &self,
        source: glow::Texture,
        size: [u32; 2],
        opaque: bool,
    ) -> Result<GlRenderTarget, Gles3Error> {
        // SAFETY: guaranteed by the caller; every handle belongs to `self`.
        unsafe {
            self.straight_encoded_input_region(source, size, [0.0, 0.0], [1.0, 1.0], size, opaque)
        }
    }

    unsafe fn straight_encoded_input_region(
        &self,
        source: glow::Texture,
        src_size: [u32; 2],
        src_origin: [f32; 2],
        inv_scale: [f32; 2],
        dst_size: [u32; 2],
        opaque: bool,
    ) -> Result<GlRenderTarget, Gles3Error> {
        let [dst_w, dst_h] = dst_size;
        let uniform = PresentUniform::straight_encoded_input_region(
            src_size, src_origin, inv_scale, false, opaque,
        );
        // SAFETY: guaranteed by the caller; every handle belongs to `self`.
        unsafe {
            let converted = self.take_scratch(dst_w, dst_h, false)?;
            self.run_present_pass(converted.fbo, source, dst_size, &uniform);
            Ok(converted)
        }
    }

    /// A texture of `width`x`height`, counted in [`Self::texture_allocations`].
    ///
    /// SAFETY: Caller must have this backend's context current; `initial`,
    /// when given, holds `width * height * 4` bytes.
    unsafe fn new_texture(
        &self,
        width: u32,
        height: u32,
        format: PingPongFormat,
        initial: Option<&[u8]>,
    ) -> Result<glow::Texture, Gles3Error> {
        self.texture_allocations
            .set(self.texture_allocations.get().saturating_add(1));
        // SAFETY: guaranteed by the caller.
        unsafe { create_gl_texture(&self.gl, width, height, format, initial) }
    }

    /// A render target of `width`x`height`, counted in [`Self::texture_allocations`].
    ///
    /// SAFETY: Caller must have this backend's context current.
    unsafe fn new_render_target(
        &self,
        width: u32,
        height: u32,
        with_depth: bool,
        format: PingPongFormat,
    ) -> Result<GlRenderTarget, Gles3Error> {
        self.texture_allocations
            .set(self.texture_allocations.get().saturating_add(1));
        // SAFETY: guaranteed by the caller.
        unsafe { create_gl_render_target(&self.gl, width, height, with_depth, format) }
    }

    /// How many textures this backend has created.
    pub fn texture_allocations(&self) -> u64 {
        self.texture_allocations.get()
    }

    /// Lends a scratch render target of `width`x`height`, with a depth
    /// renderbuffer when `with_depth`, from the pool, creating one only when
    /// none like it is free. The framebuffer
    /// binding is left wherever creation put it; callers bind their own.
    ///
    /// SAFETY: Caller must have this backend's context current.
    unsafe fn take_scratch(
        &self,
        width: u32,
        height: u32,
        with_depth: bool,
    ) -> Result<GlRenderTarget, Gles3Error> {
        #[cfg(test)]
        match self.fail_target_requests_after.get() {
            Some(0) => return Err(Gles3Error::GlObjectCreationFailed("scratch render target")),
            Some(left) => self.fail_target_requests_after.set(Some(left - 1)),
            None => {}
        }
        let mut pool = self.scratch_targets.borrow_mut();
        if let Some(index) = pool
            .iter()
            .position(|t| t.width == width && t.height == height && t.depth.is_some() == with_depth)
        {
            return Ok(pool.remove(index));
        }
        drop(pool);
        // SAFETY: guaranteed by the caller.
        unsafe { self.new_render_target(width, height, with_depth, PingPongFormat::Rgba8) }
    }

    /// Returns every target of `targets` to the scratch pool.
    ///
    /// SAFETY: Caller must have this backend's context current.
    unsafe fn give_scratch_all(&self, targets: Vec<GlRenderTarget>) {
        for target in targets {
            // SAFETY: guaranteed by the caller.
            unsafe { self.give_scratch(target) };
        }
    }

    /// Returns a scratch target to the pool, deleting the least recently
    /// returned one beyond [`SCRATCH_TARGET_CAPACITY`].
    ///
    /// SAFETY: Caller must have this backend's context current.
    unsafe fn give_scratch(&self, target: GlRenderTarget) {
        let mut pool = self.scratch_targets.borrow_mut();
        pool.push(target);
        while pool.len() > SCRATCH_TARGET_CAPACITY {
            let oldest = pool.remove(0);
            // SAFETY: guaranteed by the caller; the pool owned `oldest`.
            unsafe { delete_render_target(&self.gl, oldest) };
        }
    }

    /// Maintains GL textures for CPU external surfaces referenced by `evaluated`, re-uploading only
    /// when generation moves and reallocating only when size changes.
    /// Deletes GL copies of surfaces no longer registered.
    fn sync_surface_uploads(
        &mut self,
        evaluated: &EvaluatedScene,
        external_surfaces: &BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
    ) -> Result<(), Gles3Error> {
        let stale: Vec<SurfaceId> = self
            .surface_uploads
            .keys()
            .filter(|id| !external_surfaces.contains_key(id))
            .copied()
            .collect();
        for id in stale {
            if let Some(old) = self.surface_uploads.remove(&id) {
                // SAFETY: the context is current and the texture is owned here.
                unsafe { self.gl.delete_texture(old.texture) };
            }
        }
        for id in referenced_surfaces(evaluated) {
            let Some(ext) = external_surfaces.get(&id) else {
                continue;
            };
            if ext.width == 0 || ext.height == 0 {
                continue;
            }
            if let Some(upload) = self.surface_uploads.get_mut(&id) {
                upload.alpha = ext.alpha;
            }
            match self.surface_uploads.get_mut(&id) {
                Some(upload) if upload.generation == ext.generation => {}
                Some(upload) if upload.width == ext.width && upload.height == ext.height => {
                    // SAFETY: the context is current; the slice holds width × height × 4 bytes.
                    unsafe {
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(upload.texture));
                        self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                        self.gl.tex_sub_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            0,
                            0,
                            ext.width as i32,
                            ext.height as i32,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(Some(&ext.rgba)),
                        );
                    }
                    upload.generation = ext.generation;
                }
                _ => {
                    // SAFETY: the context is current; the slice holds width × height × 4 bytes.
                    let texture = unsafe {
                        self.new_texture(
                            ext.width,
                            ext.height,
                            PingPongFormat::Rgba8,
                            Some(&ext.rgba),
                        )?
                    };
                    if let Some(old) = self.surface_uploads.insert(
                        id,
                        GlSurfaceUpload {
                            generation: ext.generation,
                            alpha: ext.alpha,
                            width: ext.width,
                            height: ext.height,
                            texture,
                        },
                    ) {
                        // SAFETY: the context is current and the texture is owned here.
                        unsafe { self.gl.delete_texture(old.texture) };
                    }
                }
            }
        }
        Ok(())
    }

    fn ensure_present_target(&mut self, width: u32, height: u32) -> Result<(), Gles3Error> {
        if self
            .present_target
            .as_ref()
            .is_some_and(|t| t.width == width && t.height == height)
        {
            return Ok(());
        }
        // SAFETY: Context is current; the old target is owned exclusively by `self`.
        unsafe {
            if let Some(old) = self.present_target.take() {
                delete_render_target(&self.gl, old);
            }
            self.present_target =
                Some(self.new_render_target(width, height, false, PingPongFormat::Rgba8)?);
        }
        Ok(())
    }

    /// Uploads `transform`'s encode LUTs (or the identity curve) as one
    /// `R32F` row per channel unless the last upload already holds them.
    fn ensure_encode_luts(&mut self, transform: &OutputColorTransform) -> Result<(), Gles3Error> {
        if self
            .encode_luts
            .as_ref()
            .is_some_and(|(cached, _)| cached == &transform.encode_luts)
        {
            return Ok(());
        }
        let lut = present_lut_texels(transform.encode_luts.as_ref());
        // SAFETY: Context is current; the texel slice holds `width * 3` floats
        // and the replaced texture is owned here.
        unsafe {
            if let Some((_, old)) = self.encode_luts.take() {
                self.gl.delete_texture(old);
            }
            self.texture_allocations
                .set(self.texture_allocations.get().saturating_add(1));
            let texture = self
                .gl
                .create_texture()
                .map_err(|_| Gles3Error::GlObjectCreationFailed("texture"))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (parameter, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, parameter, value as i32);
            }
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::R32F as i32,
                lut.width as i32,
                3,
                0,
                glow::RED,
                glow::FLOAT,
                glow::PixelUnpackData::Slice(Some(bytemuck::cast_slice(&lut.texels))),
            );
            self.encode_luts = Some((transform.encode_luts.clone(), texture));
        }
        Ok(())
    }

    /// Runs the present pass from `working` into the present target: the
    /// straight-alpha output through `transform`, as Tier 2 presents it.
    ///
    /// SAFETY: Caller must have this backend's context current, with the
    /// present target and encode LUTs ensured for this frame.
    unsafe fn encode_present(
        &self,
        working: glow::Texture,
        viewport: [u32; 2],
        transform: &OutputColorTransform,
    ) {
        let present = self
            .present_target
            .as_ref()
            .expect("present target ensured");
        let uniform = PresentUniform::for_output(viewport, false, transform);
        // SAFETY: guaranteed by the caller; every handle belongs to `self`.
        unsafe { self.run_present_pass(present.fbo, working, viewport, &uniform) };
    }

    fn ensure_target(&mut self, width: u32, height: u32) -> Result<(), Gles3Error> {
        let needs_recreate = match &self.target {
            Some(t) => t.width != width || t.height != height,
            None => true,
        };
        if !needs_recreate {
            return Ok(());
        }
        // SAFETY: Context is current; old target is owned exclusively by `self`.
        unsafe {
            if let Some(old) = self.target.take() {
                delete_render_target(&self.gl, old);
            }
            self.target =
                Some(self.new_render_target(width, height, true, PingPongFormat::Rgba8)?);
        }
        Ok(())
    }
}

impl Drop for Gles3Backend {
    fn drop(&mut self) {
        // The build thread and its shared context end before the display.
        self.programs.stop_background();
        let made_current = self
            .egl
            .make_current(self.display, self.surface, self.surface, Some(self.context))
            .is_ok();
        if made_current {
            // SAFETY: Context is current; every handle below belongs to this backend
            // and will never be used after drop.
            unsafe {
                if let Some(target) = self.target.take() {
                    delete_render_target(&self.gl, target);
                }
                if let Some(target) = self.present_target.take() {
                    delete_render_target(&self.gl, target);
                }
                if let Some((_, texture)) = self.encode_luts.take() {
                    self.gl.delete_texture(texture);
                }
                for (_, upload) in std::mem::take(&mut self.surface_uploads) {
                    self.gl.delete_texture(upload.texture);
                }
                for target in self.scratch_targets.get_mut().drain(..) {
                    delete_render_target(&self.gl, target);
                }
                for target in self.ping_pong.drain().into_iter().flatten() {
                    delete_render_target(&self.gl, target);
                }
                for target in self.unreleased_targets.drain(..) {
                    delete_render_target(&self.gl, target);
                }
                for (_, resource) in std::mem::take(&mut self.resource_textures) {
                    self.gl.delete_texture(resource.texture);
                }
                for program in self.programs.drain() {
                    self.gl.delete_program(program);
                }
                for page in self.atlas_pages.drain(..).flatten() {
                    self.gl.delete_texture(page.texture);
                }
                self.gl.delete_texture(self.fallback_texture);
                self.gl.delete_buffer(self.vbo);
                self.gl.delete_buffer(self.ubo);
                self.gl.delete_vertex_array(self.quad_vao);
                self.gl.delete_vertex_array(self.sdf_vao);
                self.gl.delete_vertex_array(self.empty_vao);
                self.gl.delete_program(self.quad_program);
                self.gl.delete_program(self.sdf_program);
                self.gl.delete_program(self.blur_program);
                self.gl.delete_program(self.present_program);
            }
        }
        let _ = self.egl.make_current(self.display, None, None, None);
        if let Some(surface) = self.surface.take() {
            let _ = self.egl.destroy_surface(self.display, surface);
        }
        let _ = self.egl.destroy_context(self.display, self.context);
        // Other backends of this process may still draw on the display.
        release_display(&self.egl, self.display);
    }
}

fn make_program_job(
    key: ProgramKey,
    material: Option<Arc<CompiledShader>>,
) -> impl FnOnce(&Result<SharedGlContext, String>) -> Result<glow::Program, String> + Send + 'static
{
    let job = ProgramJob { key, material };
    move |context: &Result<SharedGlContext, String>| {
        context.as_ref().map_err(Clone::clone)?.link(&job)
    }
}

/// Creates a VAO binding `attr_count` consecutive instanced `vec4` attributes
/// starting at location 0 from `vbo`.
///
/// SAFETY: Caller must have a current GLES 3.0 context and a valid `vbo`.
unsafe fn create_instanced_vec4_vao(
    gl: &glow::Context,
    vbo: glow::Buffer,
    attr_count: u32,
    stride: i32,
    label: &'static str,
) -> Result<glow::VertexArray, Gles3Error> {
    // SAFETY: Caller guarantees an active GLES 3.0 context and valid `vbo`.
    unsafe {
        let vao = gl
            .create_vertex_array()
            .map_err(|_| Gles3Error::GlObjectCreationFailed(label))?;
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        for loc in 0..attr_count {
            gl.enable_vertex_attrib_array(loc);
            gl.vertex_attrib_pointer_f32(loc, 4, glow::FLOAT, false, stride, (loc as i32) * 16);
            gl.vertex_attrib_divisor(loc, 1);
        }
        Ok(vao)
    }
}

/// Uploads and draws an indexed [`Vertex3D`] triangle list with temporary GL
/// buffers and VAO, deleting every temporary object before returning.
///
/// SAFETY: Caller must have a current GLES 3.0 context and active program/target.
unsafe fn draw_vertex3d_mesh(
    gl: &glow::Context,
    vertices: &[Vertex3D],
    indices: &[u32],
) -> Result<(), Gles3Error> {
    // SAFETY: Caller guarantees an active GLES 3.0 context; temporary objects
    // are deleted on both success and error paths.
    unsafe {
        let vao = gl
            .create_vertex_array()
            .map_err(|_| Gles3Error::GlObjectCreationFailed("vertex array"))?;
        let vbo = match gl.create_buffer() {
            Ok(b) => b,
            Err(_) => {
                gl.delete_vertex_array(vao);
                return Err(Gles3Error::GlObjectCreationFailed("buffer"));
            }
        };
        let ebo = match gl.create_buffer() {
            Ok(b) => b,
            Err(_) => {
                gl.delete_buffer(vbo);
                gl.delete_vertex_array(vao);
                return Err(Gles3Error::GlObjectCreationFailed("buffer"));
            }
        };
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_data_u8_slice(
            glow::ARRAY_BUFFER,
            bytemuck::cast_slice(vertices),
            glow::STREAM_DRAW,
        );
        let stride = std::mem::size_of::<Vertex3D>() as i32;
        for (location, (size, offset)) in [(3, 0), (3, 12), (2, 24)].into_iter().enumerate() {
            gl.enable_vertex_attrib_array(location as u32);
            gl.vertex_attrib_pointer_f32(location as u32, size, glow::FLOAT, false, stride, offset);
        }
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
        gl.buffer_data_u8_slice(
            glow::ELEMENT_ARRAY_BUFFER,
            bytemuck::cast_slice(indices),
            glow::STREAM_DRAW,
        );
        gl.draw_elements(glow::TRIANGLES, indices.len() as i32, glow::UNSIGNED_INT, 0);
        gl.bind_vertex_array(None);
        gl.delete_buffer(vbo);
        gl.delete_buffer(ebo);
        gl.delete_vertex_array(vao);
        Ok(())
    }
}

/// SAFETY: Caller must have a current GLES 3.0 context on the calling thread.
unsafe fn upload_ubo(gl: &glow::Context, ubo: glow::Buffer, bytes: &[u8]) {
    // SAFETY: Caller guarantees an active GLES 3.0 context; `ubo` is a valid buffer handle.
    unsafe {
        gl.bind_buffer(glow::UNIFORM_BUFFER, Some(ubo));
        gl.buffer_data_u8_slice(glow::UNIFORM_BUFFER, bytes, glow::STREAM_DRAW);
        gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(ubo));
    }
}

/// SAFETY: Caller must have a current GLES 3.0 context on the calling thread.
#[allow(clippy::too_many_arguments)]
unsafe fn draw_quads(
    gl: &glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ubo: glow::Buffer,
    screen: &ScreenUniform,
    texture: glow::Texture,
    instances: &[QuadInstance],
) {
    let Ok(count) = i32::try_from(instances.len()) else {
        return;
    };
    if count == 0 {
        return;
    }
    // SAFETY: Caller guarantees an active GLES 3.0 context and valid handles.
    unsafe {
        upload_ubo(gl, ubo, bytemuck::bytes_of(screen));
        gl.use_program(Some(program));
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_data_u8_slice(
            glow::ARRAY_BUFFER,
            bytemuck::cast_slice(instances),
            glow::STREAM_DRAW,
        );
        gl.draw_arrays_instanced(glow::TRIANGLES, 0, 6, count);
    }
}

/// SAFETY: Caller must have a current GLES 3.0 context; when `initial` is `Some`,
/// its byte length must equal `width * height * 4`.
unsafe fn create_gl_texture(
    gl: &glow::Context,
    width: u32,
    height: u32,
    format: PingPongFormat,
    initial: Option<&[u8]>,
) -> Result<glow::Texture, Gles3Error> {
    let (internal, kind, filter) = match format {
        PingPongFormat::Rgba8 => (glow::RGBA8, glow::UNSIGNED_BYTE, glow::LINEAR),
        PingPongFormat::Rgba16f => (glow::RGBA16F, glow::HALF_FLOAT, glow::NEAREST),
        // OpenGL ES does not filter these: with `LINEAR` every read would be 0.
        PingPongFormat::Rgba32f => (glow::RGBA32F, glow::FLOAT, glow::NEAREST),
    };
    // SAFETY: Caller guarantees an active GLES 3.0 context and correctly sized pixel slice.
    unsafe {
        let texture = gl
            .create_texture()
            .map_err(|_| Gles3Error::GlObjectCreationFailed("texture"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal as i32,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            kind,
            glow::PixelUnpackData::Slice(initial),
        );
        Ok(texture)
    }
}

/// Whether the context draws into textures of `format`, found by completing a framebuffer.
///
/// SAFETY: Caller must have a current GLES 3.0 context.
unsafe fn draws_into(gl: &glow::Context, format: PingPongFormat) -> Result<bool, Gles3Error> {
    // SAFETY: guaranteed by the caller; the target is deleted here.
    unsafe {
        let drawn = match create_gl_render_target(gl, 1, 1, false, format) {
            Ok(target) => {
                delete_render_target(gl, target);
                true
            }
            Err(Gles3Error::FramebufferIncomplete { .. }) => false,
            Err(error) => return Err(error),
        };
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        // What a context without the format says of it is not a later call's error. A context
        // holds a few errors at most, but a lost one may report its loss for good.
        for _ in 0..64 {
            if gl.get_error() == glow::NO_ERROR {
                break;
            }
        }
        Ok(drawn)
    }
}

/// SAFETY: Caller must have a current GLES 3.0 context.
unsafe fn create_gl_render_target(
    gl: &glow::Context,
    width: u32,
    height: u32,
    with_depth: bool,
    format: PingPongFormat,
) -> Result<GlRenderTarget, Gles3Error> {
    // SAFETY: Caller guarantees an active GLES 3.0 context.
    unsafe {
        let texture = create_gl_texture(gl, width, height, format, None)?;
        let fbo = match gl.create_framebuffer() {
            Ok(fbo) => fbo,
            Err(_) => {
                gl.delete_texture(texture);
                return Err(Gles3Error::GlObjectCreationFailed("framebuffer"));
            }
        };
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let mut depth = None;
        if with_depth {
            match gl.create_renderbuffer() {
                Ok(rb) => {
                    gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb));
                    // 24-bit depth is core in OpenGL ES 3.0; 16-bit is the
                    // floor every implementation has.
                    gl.renderbuffer_storage(
                        glow::RENDERBUFFER,
                        glow::DEPTH_COMPONENT24,
                        width as i32,
                        height as i32,
                    );
                    if gl.get_error() != glow::NO_ERROR {
                        gl.renderbuffer_storage(
                            glow::RENDERBUFFER,
                            glow::DEPTH_COMPONENT16,
                            width as i32,
                            height as i32,
                        );
                    }
                    gl.framebuffer_renderbuffer(
                        glow::FRAMEBUFFER,
                        glow::DEPTH_ATTACHMENT,
                        glow::RENDERBUFFER,
                        Some(rb),
                    );
                    gl.bind_renderbuffer(glow::RENDERBUFFER, None);
                    depth = Some(rb);
                }
                Err(_) => {
                    gl.delete_framebuffer(fbo);
                    gl.delete_texture(texture);
                    return Err(Gles3Error::GlObjectCreationFailed("renderbuffer"));
                }
            }
        }
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            gl.delete_texture(texture);
            if let Some(rb) = depth {
                gl.delete_renderbuffer(rb);
            }
            return Err(Gles3Error::FramebufferIncomplete { status });
        }
        Ok(GlRenderTarget {
            width,
            height,
            fbo,
            texture,
            depth,
        })
    }
}

/// SAFETY: Caller must have a current GLES 3.0 context owning `target`.
unsafe fn delete_render_target(gl: &glow::Context, target: GlRenderTarget) {
    // SAFETY: Caller guarantees an active context and ownership of `target`.
    unsafe {
        gl.delete_framebuffer(target.fbo);
        gl.delete_texture(target.texture);
        if let Some(rb) = target.depth {
            gl.delete_renderbuffer(rb);
        }
    }
}

fn link_compiled_program(
    gl: &glow::Context,
    label: &str,
    compiled: &CompiledShader,
) -> Result<glow::Program, Gles3Error> {
    let vs = compiled
        .glsl_es
        .iter()
        .find(|ep| ep.gl_shader_kind == glow::VERTEX_SHADER)
        .ok_or_else(|| Gles3Error::ShaderValidationFailed(format!("{label} missing VS")))?;
    let fs = compiled
        .glsl_es
        .iter()
        .find(|ep| ep.gl_shader_kind == glow::FRAGMENT_SHADER)
        .ok_or_else(|| Gles3Error::ShaderValidationFailed(format!("{label} missing FS")))?;

    // SAFETY: Caller holds an active GLES 3.0 context.
    unsafe { link_glsl(gl, label, &vs.source, &fs.source) }
}

/// Links a program translated from WGSL, every uniform block at binding 0 and
/// every texture at the unit its WGSL binding names.
///
/// # Safety
/// An OpenGL ES 3.0 context must be current.
unsafe fn link_glsl(
    gl: &glow::Context,
    label: &str,
    vertex: &str,
    fragment: &str,
) -> Result<glow::Program, Gles3Error> {
    // SAFETY: the caller has a context current; every failure deletes what it
    // made.
    unsafe {
        let compile = |kind, source: &str| {
            let shader = gl
                .create_shader(kind)
                .map_err(|_| Gles3Error::GlObjectCreationFailed("shader"))?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if gl.get_shader_compile_status(shader) {
                return Ok(shader);
            }
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            Err(Gles3Error::ShaderCompileFailed {
                name: label.to_owned(),
                log,
            })
        };
        let vertex_shader = compile(glow::VERTEX_SHADER, vertex)?;
        let fragment_shader = match compile(glow::FRAGMENT_SHADER, fragment) {
            Ok(shader) => shader,
            Err(error) => {
                gl.delete_shader(vertex_shader);
                return Err(error);
            }
        };
        let Ok(program) = gl.create_program() else {
            gl.delete_shader(vertex_shader);
            gl.delete_shader(fragment_shader);
            return Err(Gles3Error::GlObjectCreationFailed("program"));
        };
        for shader in [vertex_shader, fragment_shader] {
            gl.attach_shader(program, shader);
        }
        gl.link_program(program);
        for shader in [vertex_shader, fragment_shader] {
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
        }
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(Gles3Error::ProgramLinkFailed {
                name: label.to_owned(),
                log,
            });
        }
        for name in uniform_blocks(vertex).chain(uniform_blocks(fragment)) {
            if let Some(index) = gl.get_uniform_block_index(program, name) {
                gl.uniform_block_binding(program, index, 0);
            }
        }
        gl.use_program(Some(program));
        for index in 0..gl.get_active_uniforms(program) {
            let Some(active) = gl.get_active_uniform(program, index) else {
                continue;
            };
            if active.utype != glow::SAMPLER_2D {
                continue;
            }
            if let Some(location) = gl.get_uniform_location(program, &active.name) {
                gl.uniform_1_i32(Some(&location), sampler_unit(&active.name));
            }
        }
        gl.use_program(None);
        Ok(program)
    }
}

/// The texture unit of naga's name for a texture (`_group_G_binding_B_stage`):
/// its WGSL binding.
fn sampler_unit(name: &str) -> i32 {
    name.split("_binding_")
        .nth(1)
        .and_then(|rest| {
            rest.split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|digits| digits.parse::<i32>().ok())
        })
        .filter(|unit| (0..8).contains(unit))
        .unwrap_or(0)
}

fn uniform_blocks(source: &str) -> impl Iterator<Item = &str> {
    source.lines().filter_map(|line| {
        let (name, _) = line.trim().split_once("uniform ")?.1.split_once('{')?;
        let name = name.trim();
        (!name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then_some(name)
    })
}

#[cfg(test)]
mod tests {
    use seeddesk_scene::{
        ColorRgba, CornerSpec, FrameEvalContext, NodeId, NodeKind, RectF, SceneNode, SceneTree,
        SurfaceId,
    };

    use crate::test_support::{
        external_surface_node, gles_default as gles, px, scene_of, solid_box,
    };

    /// A window surface under a frosted panel, with a corner box in `accent`
    /// so consecutive frames differ.
    fn window_under_blur(accent: [f32; 4]) -> SceneTree {
        scene_of(
            1,
            10,
            vec![
                external_surface_node(
                    1,
                    SurfaceId(9),
                    RectF::new(0.0, 0.0, 16.0, 16.0),
                    RectF::new(0.0, 0.0, 0.0, 0.0),
                    1.0,
                ),
                SceneNode::new(
                    NodeId(2),
                    NodeKind::BackdropBlur {
                        bounds: RectF::new(2.0, 2.0, 8.0, 8.0),
                        corners: [CornerSpec::Square; 4],
                        blur_radius: 3.0,
                        tint: ColorRgba([1.0, 1.0, 1.0, 0.2]),
                    },
                ),
                solid_box(3, RectF::new(28.0, 28.0, 4.0, 4.0), accent),
            ],
        )
    }

    /// Verifies Tier 1 uploads client surfaces once per content generation and reuses blur/present
    /// targets.
    /// Same-content redraws and same-size pixel updates allocate no textures; only a new size
    /// allocates.
    #[test]
    fn redrawn_frames_reuse_surface_uploads_and_blur_targets() {
        let ctx = FrameEvalContext::default();
        let mut renderer = gles();
        renderer
            .register_external_surface(
                SurfaceId(9),
                16,
                16,
                [200u8, 0, 0, 255].repeat(256),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        let red = window_under_blur([0.0, 1.0, 0.0, 1.0]);
        let blue = window_under_blur([0.0, 0.0, 1.0, 1.0]);
        renderer.render_scene(&red, &ctx, [32, 32]).unwrap();
        renderer.render_scene(&blue, &ctx, [32, 32]).unwrap();
        let warm = renderer.texture_allocations();
        assert!(warm > 0, "Tier 1 counts the textures it creates");

        for tree in [&red, &blue, &red] {
            let frame = renderer.render_scene(tree, &ctx, [32, 32]).unwrap();
            assert!(!frame.reused_idle_frame);
        }
        assert_eq!(
            renderer.texture_allocations(),
            warm,
            "redrawing the same surface and blur allocates nothing"
        );

        renderer
            .register_external_surface(
                SurfaceId(9),
                16,
                16,
                [0u8, 0, 200, 255].repeat(256),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        let frame = renderer.render_scene(&blue, &ctx, [32, 32]).unwrap();
        assert_eq!(px(&frame.pixels, 32, 14, 14), [0, 0, 200, 255]);
        assert_eq!(
            renderer.texture_allocations(),
            warm,
            "new pixels of the same size reuse the surface's texture"
        );

        renderer
            .register_external_surface(
                SurfaceId(9),
                8,
                8,
                [0u8, 200, 0, 255].repeat(64),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        let frame = renderer.render_scene(&red, &ctx, [32, 32]).unwrap();
        assert_eq!(px(&frame.pixels, 32, 14, 14), [0, 200, 0, 255]);
        assert_eq!(renderer.texture_allocations(), warm + 1);
    }

    /// A client surface that is no longer registered is not drawn, and a
    /// GL copy kept for it is released.
    #[test]
    fn an_unregistered_surface_stops_drawing() {
        let ctx = FrameEvalContext::default();
        let mut renderer = gles();
        renderer
            .register_external_surface(
                SurfaceId(9),
                16,
                16,
                [200u8, 0, 0, 255].repeat(256),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        let tree = window_under_blur([0.0, 1.0, 0.0, 1.0]);
        let frame = renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
        assert_eq!(px(&frame.pixels, 32, 14, 14), [200, 0, 0, 255]);
        renderer.unregister_external_surface(SurfaceId(9));
        let frame = renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
        assert_eq!(px(&frame.pixels, 32, 14, 14), [0, 0, 0, 255]);
    }

    /// Tier 1 renderers of one process share its EGL display. Dropping one
    /// leaves the display to the others, which keep drawing; the display
    /// ends with the last of them.
    #[test]
    fn dropping_one_tier1_renderer_leaves_the_others_drawing() {
        let ctx = FrameEvalContext::default();
        let tree = window_under_blur([0.0, 1.0, 0.0, 1.0]);
        let mut kept = gles();
        let mut dropped = gles();
        let first = kept.render_scene(&tree, &ctx, [32, 32]).unwrap();
        dropped.render_scene(&tree, &ctx, [32, 32]).unwrap();
        drop(dropped);

        kept.invalidate_frame();
        let next = kept
            .render_scene(&tree, &ctx, [32, 32])
            .expect("the remaining renderer still draws");
        assert!(!next.reused_idle_frame);
        assert_eq!(next.pixels, first.pixels);

        // A renderer made after one went draws too.
        let mut later = gles();
        let frame = later.render_scene(&tree, &ctx, [32, 32]).unwrap();
        assert_eq!(frame.pixels, first.pixels);
    }
}
