//! Compiling a theme's WGSL materials and drawing its SVG emblems: the part
//! of preparing a Theme Bundle 2.0 that runs code on the theme's content.
//!
//! [`super::ThemeBundleLoader::prepare`] reads, checks and plans every file
//! itself, then hands each material's WGSL and each emblem's bytes, with the
//! theme's budgets, to a [`ThemeContentPreparer`] as one [`ContentRequest`].
//! SeedDesk's own themes, whose content is built into the binary, are
//! prepared in-process on the [`ShaderCompileWorker`]. A repository theme's
//! are prepared by the render daemon in a short-lived child of its own
//! build (`seeddesk-renderer`'s `theme_child`), under kernel limits on its
//! address space and processor time: the child runs [`prepare_in_child`]
//! on one thread of [`THEME_PREPARATION_STACK_BYTES`], so content that makes
//! the shader compiler or the rasterizer panic, recurse past its stack or
//! allocate without end ends the child, and the theme is refused. The child
//! is not a sandbox: it runs SeedDesk's own code, and the daemon trusts its
//! answer as it trusts its own compile threads.
//!
//! The answer crosses the process boundary in the framing of
//! [`encode_answer`] and [`read_answer`], whose reader checks every part's
//! length before it reads that part, against [`AnswerLimits`]: the daemon
//! keeps the shader texts for as long as the theme is live, hands the WGSL to
//! wgpu and the GLSL to the GPU driver, so each is capped however much the
//! child managed to write.

use anyhow::{bail, ensure, Context, Result};
use seeddesk_appearance::appearance::theme::bundle_assets::plan_svg_document;
use seeddesk_appearance::appearance::theme::BundleMaterialRole;
use serde::{Deserialize, Serialize};

use crate::pass3d::pingpong::VerifiedMaterialShader;
use crate::vector::svg_document::draw_svg_plan;
use crate::vector::AssetDecodeBudgets;
use crate::wgsl::{
    validate_and_compile_with_policy, CompileRequest, CompiledShader, ShaderCompileWorker,
    ShaderPolicy,
};

/// Child stack size (half of pipeline_builder's wgpu thread stack) so deep recursion aborts in the
/// child first.
pub const THEME_PREPARATION_STACK_BYTES: usize = 4 * 1024 * 1024;

/// The most one shader text an answer may hold: a material's normalised
/// WGSL, or one of its GLSL ES stages.
pub const MAX_PREPARED_SHADER_TEXT_BYTES: u64 = 1024 * 1024;

/// The most all the shader texts of one bundle's materials may hold together.
pub const MAX_PREPARED_SHADER_TEXTS_BYTES: u64 = 16 * 1024 * 1024;

/// The most one item's description in an answer may hold, beside its texts
/// or pixels: a compiled shader's reflection, or a refusal's reason.
const MAX_ITEM_HEADER_BYTES: u64 = 16 * 1024;

const MAX_REFUSAL_REASON_BYTES: usize = 2 * 1024;

const PART_LENGTH_BYTES: u64 = 8;

/// Publicly visible wgpu device, adapter, and instance inputs that govern WGSL frontend,
/// validation, and SPIR-V compilation on Vulkan.
/// Carried only on the Vulkan tier, the sole tier that hands materials to wgpu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VulkanShaderFacts {
    pub features: wgpu::Features,
    pub downlevel: wgpu::DownlevelFlags,
    pub vendor: u32,
    pub instance_flags: wgpu::InstanceFlags,
}

impl VulkanShaderFacts {
    /// The facts of `device`, opened on `adapter` from the session's
    /// instance ([`seeddesk_gpu::instance`]).
    pub fn of(device: &wgpu::Device, adapter: &wgpu::Adapter) -> Self {
        Self {
            features: device.features(),
            downlevel: adapter.get_downlevel_capabilities().flags,
            vendor: adapter.get_info().vendor,
            instance_flags: seeddesk_gpu::instance_flags(),
        }
    }
}

/// Which limits a material's shader is held to, by what its role draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterialBudget {
    /// [`ShaderPolicy::theme_material`]
    #[default]
    Standard,
    /// [`ShaderPolicy::window_effect_material`]
    WindowEffect,
}

impl MaterialBudget {
    #[must_use]
    pub const fn of(role: BundleMaterialRole) -> Self {
        match role {
            BundleMaterialRole::WindowEffect => Self::WindowEffect,
            BundleMaterialRole::ScreenPost
            | BundleMaterialRole::LivingBackground
            | BundleMaterialRole::SurfaceMaterial
            | BundleMaterialRole::PingPongSim => Self::Standard,
        }
    }

    #[must_use]
    pub fn policy(self) -> ShaderPolicy {
        match self {
            Self::Standard => ShaderPolicy::theme_material(),
            Self::WindowEffect => ShaderPolicy::window_effect_material(),
        }
    }
}

/// One material to compile: its WGSL, and the limits it is held to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterialSource {
    pub wgsl: String,
    pub budget: MaterialBudget,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContentRequest {
    pub budgets: AssetDecodeBudgets,
    pub materials: Vec<MaterialSource>,
    pub emblems: Vec<Vec<u8>>,
    /// Daemon-planned emblem sizes; not sent to the preparer, which re-plans independently.
    pub planned: Vec<(u32, u32)>,
    pub vulkan: Option<VulkanShaderFacts>,
}

impl ContentRequest {
    pub fn is_empty(&self) -> bool {
        self.materials.is_empty() && self.emblems.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedMaterial {
    pub compiled: CompiledShader,
    pub uses_time: bool,
    pub uses_pointer: bool,
    pub reads_input0: bool,
    pub reads_input1: bool,
}

impl PreparedMaterial {
    fn of(verified: &VerifiedMaterialShader) -> Self {
        Self {
            compiled: verified.compiled().clone(),
            uses_time: verified.uses_time(),
            uses_pointer: verified.uses_pointer(),
            reads_input0: verified.reads_input0(),
            reads_input1: verified.reads_input1(),
        }
    }

    /// The verified shader, built without compiling or parsing anything.
    pub fn into_verified(self) -> VerifiedMaterialShader {
        VerifiedMaterialShader::prepared(
            self.compiled,
            self.uses_time,
            self.uses_pointer,
            self.reads_input0,
            self.reads_input1,
        )
    }
}

/// One emblem drawn: straight RGBA8, row by row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedPicture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentAnswer {
    pub materials: Vec<Result<PreparedMaterial, String>>,
    pub pictures: Vec<Result<PreparedPicture, String>>,
}

/// Prepares a theme's materials and emblems. An error refuses the whole
/// theme; a refused material or emblem is answered as such.
pub trait ThemeContentPreparer {
    fn prepare_content(&self, request: &ContentRequest) -> Result<ContentAnswer>;

    /// The facts of the Vulkan device the renderer hands materials to, for
    /// a preparer that runs wgpu's passes first ([`run_wgpu_passes`]).
    fn vulkan_shader_facts(&self) -> Option<VulkanShaderFacts> {
        None
    }
}

/// In-process, for content built into SeedDesk's binary: every material
/// compiles at once on the worker's threads.
impl ThemeContentPreparer for ShaderCompileWorker {
    fn prepare_content(&self, request: &ContentRequest) -> Result<ContentAnswer> {
        Ok(prepare_content_with(request, |sources| {
            self.compile_batch(
                sources
                    .iter()
                    .map(|source| CompileRequest::new(source.wgsl.clone(), source.budget.policy()))
                    .collect(),
            )
            .wait()
            .into_iter()
            .map(|result| result.map_err(|error| error.to_string()))
            .collect()
        })
        .answer)
    }
}

#[derive(Debug)]
pub struct ContentWork {
    pub answer: ContentAnswer,
    pub spirv_writes: u32,
}

/// Shared preparation path for both preparers: compiles under each role's [`MaterialBudget`], checks
/// the material-pass interface, runs wgpu passes when Vulkan facts are present, and re-plans and
/// draws each emblem.
pub fn prepare_content_with(
    request: &ContentRequest,
    compile: impl FnOnce(&[MaterialSource]) -> Vec<Result<CompiledShader, String>>,
) -> ContentWork {
    let mut spirv_writes = 0;
    let mut compiled = compile(&request.materials).into_iter();
    let materials = request
        .materials
        .iter()
        .map(|_| {
            let compiled = compiled
                .next()
                .unwrap_or_else(|| Err("the shader compiler gave no answer".to_owned()))?;
            let verified =
                VerifiedMaterialShader::verify(compiled).map_err(|error| format!("{error:#}"))?;
            if let Some(facts) = &request.vulkan {
                spirv_writes += run_wgpu_passes(&verified.compiled().normalized_wgsl, facts);
            }
            Ok(PreparedMaterial::of(&verified))
        })
        .collect();
    let pictures = request
        .emblems
        .iter()
        .map(|bytes| draw_emblem(bytes, &request.budgets).map_err(|error| format!("{error:#}")))
        .collect();
    ContentWork {
        answer: ContentAnswer {
            materials,
            pictures,
        },
        spirv_writes,
    }
}

fn draw_emblem(bytes: &[u8], budgets: &AssetDecodeBudgets) -> Result<PreparedPicture> {
    let plan = plan_svg_document(bytes, budgets, seeddesk_scene::count_svg_path_commands)?
        .context("the picture paints nothing")?;
    let picture = draw_svg_plan(&plan, budgets)?;
    Ok(PreparedPicture {
        width: picture.width,
        height: picture.height,
        rgba: picture.rgba,
    })
}

/// What a preparation child runs: every material compiled in turn on this
/// thread, with no other thread started, and its SPIR-V left out of the
/// answer, since the daemon never uses a repository material's.
pub fn prepare_in_child(request: &ContentRequest) -> ContentWork {
    let mut work = prepare_content_with(request, |sources| {
        sources
            .iter()
            .map(|source| {
                validate_and_compile_with_policy(&source.wgsl, &source.budget.policy())
                    .map_err(|error| format!("{error:#}"))
            })
            .collect()
    });
    for material in work.answer.materials.iter_mut().flatten() {
        material.compiled.spirv = Vec::new();
    }
    work
}

/// The label SeedDesk gives a material's shader module on the Vulkan tier,
/// which wgpu names the module's debug source by.
pub const MATERIAL_SHADER_MODULE_LABEL: &str = "seeddesk custom material";

/// Mirrors wgpu 30.0.1's naga passes (SPIR-V 1.0, both bounds-check modes since robustness/caps are
/// hidden by wgpu's API) so panics/OOM/stack overflows abort in the child; update on wgpu upgrades.
pub fn run_wgpu_passes(wgsl: &str, facts: &VulkanShaderFacts) -> u32 {
    use naga::back::spv;
    let mut options = naga::front::wgsl::Options::new();
    options.capabilities =
        wgpu_naga_bridge::features_to_naga_capabilities(facts.features, facts.downlevel);
    let Ok(module) = naga::front::wgsl::Frontend::new_with_options(options).parse(wgsl) else {
        return 0;
    };
    let Ok(info) = wgpu_naga_bridge::create_validator(
        facts.features,
        facts.downlevel,
        naga::valid::ValidationFlags::all(),
    )
    .validate(&module) else {
        return 0;
    };
    let debug = facts.instance_flags.contains(wgpu::InstanceFlags::DEBUG);
    let mut writes = 0;
    for entry in &module.entry_points {
        let Ok((compacted, compacted_info)) = naga::back::pipeline_constants::process_overrides(
            &module,
            &info,
            Some((entry.stage, &entry.name)),
            &naga::back::PipelineConstants::default(),
        ) else {
            continue;
        };
        let pipeline = spv::PipelineOptions {
            shader_stage: entry.stage,
            entry_point: entry.name.clone(),
        };
        for unchecked in [false, true] {
            let mut spv_options = spirv_options(facts, unchecked);
            if debug {
                spv_options.debug_info = Some(spv::DebugInfo {
                    source_code: wgsl,
                    file_name: MATERIAL_SHADER_MODULE_LABEL,
                    language: spv::SourceLanguage::WGSL,
                });
            }
            let _ = spv::write_vec(&compacted, &compacted_info, &spv_options, Some(&pipeline));
            writes += 1;
        }
    }
    writes
}

/// Mirrors wgpu-hal 30.0.1 (src/vulkan/adapter.rs) SPIR-V options from facts: sets
/// FORCE_POINT_SIZE, LABEL_VARYINGS except on Qualcomm, DEBUG from instance flags, and bounds
/// checks unless unchecked (robust access).
fn spirv_options(facts: &VulkanShaderFacts, unchecked: bool) -> naga::back::spv::Options<'static> {
    use naga::back::spv::{Capability as C, WriterFlags};
    use naga::proc::{BoundsCheckPolicies, BoundsCheckPolicy};
    use wgpu::{DownlevelFlags as D, Features as F};
    const QUALCOMM_VENDOR: u32 = 0x5143;
    let features = facts.features;
    let mut capabilities = vec![
        C::Shader,
        C::Matrix,
        C::Sampled1D,
        C::Image1D,
        C::ImageQuery,
        C::DerivativeControl,
        C::StorageImageExtendedFormats,
    ];
    let mut add = |on: bool, more: &[C]| {
        if on {
            capabilities.extend_from_slice(more);
        }
    };
    add(
        facts.downlevel.contains(D::CUBE_ARRAY_TEXTURES),
        &[C::SampledCubeArray],
    );
    add(
        facts.downlevel.contains(D::MULTISAMPLED_SHADING),
        &[C::SampleRateShading],
    );
    add(features.contains(F::MULTIVIEW), &[C::MultiView]);
    add(features.contains(F::PRIMITIVE_INDEX), &[C::Geometry]);
    add(
        features.intersects(F::SUBGROUP | F::SUBGROUP_VERTEX),
        &[
            C::GroupNonUniform,
            C::GroupNonUniformVote,
            C::GroupNonUniformArithmetic,
            C::GroupNonUniformBallot,
            C::GroupNonUniformShuffle,
            C::GroupNonUniformShuffleRelative,
            C::GroupNonUniformQuad,
        ],
    );
    add(
        features.intersects(
            F::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
                | F::STORAGE_TEXTURE_ARRAY_NON_UNIFORM_INDEXING
                | F::UNIFORM_BUFFER_BINDING_ARRAYS,
        ),
        &[C::ShaderNonUniform],
    );
    add(
        features.contains(F::BGRA8UNORM_STORAGE),
        &[C::StorageImageWriteWithoutFormat],
    );
    add(
        features.contains(F::EXPERIMENTAL_RAY_QUERY),
        &[C::RayQueryKHR],
    );
    add(features.contains(F::SHADER_INT64), &[C::Int64]);
    add(features.contains(F::SHADER_F16), &[C::Float16]);
    add(features.contains(F::SHADER_I16), &[C::Int16]);
    add(
        features.intersects(
            F::SHADER_INT64_ATOMIC_ALL_OPS
                | F::SHADER_INT64_ATOMIC_MIN_MAX
                | F::TEXTURE_INT64_ATOMIC,
        ),
        &[C::Int64Atomics],
    );
    add(
        features.intersects(F::TEXTURE_INT64_ATOMIC),
        &[C::Int64ImageEXT],
    );
    add(
        features.contains(F::SHADER_FLOAT32_ATOMIC),
        &[C::AtomicFloat32AddEXT],
    );
    add(features.contains(F::CLIP_DISTANCES), &[C::ClipDistance]);
    add(
        features.intersects(F::SHADER_BARYCENTRICS | F::SHADER_PER_VERTEX),
        &[C::FragmentBarycentricKHR],
    );
    add(
        features.contains(F::SHADER_DRAW_INDEX),
        &[C::DrawParameters],
    );
    add(
        features.contains(F::EXPERIMENTAL_RAY_TRACING_PIPELINES),
        &[C::RayTracingKHR],
    );
    add(
        features.contains(F::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN),
        &[C::RayQueryPositionFetchKHR],
    );
    add(
        features.contains(F::EXPERIMENTAL_MESH_SHADER),
        &[C::MeshShadingEXT],
    );
    add(
        features.contains(F::EXPERIMENTAL_COOPERATIVE_MATRIX),
        &[C::CooperativeMatrixKHR, C::VulkanMemoryModel],
    );

    let debug = facts.instance_flags.contains(wgpu::InstanceFlags::DEBUG);
    let mut flags = WriterFlags::empty();
    flags.set(WriterFlags::DEBUG, debug);
    flags.set(WriterFlags::LABEL_VARYINGS, facts.vendor != QUALCOMM_VENDOR);
    flags.set(WriterFlags::FORCE_POINT_SIZE, true);
    // Omitted debug non-semantic flags (Vulkan 1.3/ext, hidden by wgpu API) only affect ray
    // tracing.
    let checked = if unchecked {
        BoundsCheckPolicy::Unchecked
    } else {
        BoundsCheckPolicy::Restrict
    };
    naga::back::spv::Options {
        lang_version: (1, 0),
        flags,
        capabilities: Some(capabilities.into_iter().collect()),
        bounds_check_policies: BoundsCheckPolicies {
            index: BoundsCheckPolicy::Restrict,
            buffer: checked,
            image_load: checked,
            binding_array: BoundsCheckPolicy::Unchecked,
        },
        // Materials have no compute stage, so no workgroup memory to zero.
        zero_initialize_workgroup_memory:
            naga::back::spv::ZeroInitializeWorkgroupMemoryMode::Polyfill,
        force_loop_bounding: true,
        ray_query_initialization_tracking: true,
        trace_ray_argument_validation: true,
        use_storage_input_output_16: false,
        fake_missing_bindings: false,
        binding_map: Default::default(),
        debug_info: None,
        // Read by task stages alone, which no material has.
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: true,
        emit_int_div_checks: true,
    }
}

// IPC framing: sequence of (8-byte LE length, payload) parts.
// Total answer length is checked against AnswerLimits::max_answer_bytes and each part length is
// checked before reading.

fn put_part(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

struct Parts<'a> {
    rest: &'a [u8],
}

impl<'a> Parts<'a> {
    fn next(&mut self, max: u64, too_long: impl FnOnce(u64) -> String) -> Result<&'a [u8]> {
        ensure!(
            self.rest.len() as u64 >= PART_LENGTH_BYTES,
            "the answer ends early"
        );
        let (length, rest) = self.rest.split_at(PART_LENGTH_BYTES as usize);
        let length = u64::from_le_bytes(length.try_into().expect("eight bytes"));
        if length > max {
            bail!("{}", too_long(length));
        }
        ensure!(rest.len() as u64 >= length, "the answer ends early");
        let (part, rest) = rest.split_at(length as usize);
        self.rest = rest;
        Ok(part)
    }

    fn json<T: serde::de::DeserializeOwned>(&mut self, max: u64, what: &str) -> Result<T> {
        let part = self.next(max, |length| {
            format!("{what} of {length} bytes exceeds the {max} it may hold")
        })?;
        serde_json::from_slice(part).with_context(|| format!("{what} does not parse"))
    }

    fn finish(self) -> Result<()> {
        ensure!(self.rest.is_empty(), "the answer goes on past its end");
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct RequestHeader {
    budgets: AssetDecodeBudgets,
    materials: Vec<MaterialBudget>,
    emblems: usize,
    vulkan: Option<FactBits>,
}

#[derive(Serialize, Deserialize)]
struct FactBits {
    features: [u64; 2],
    downlevel: u32,
    vendor: u32,
    instance_flags: u32,
}

pub fn encode_request(request: &ContentRequest) -> Result<Vec<u8>> {
    let header = RequestHeader {
        budgets: request.budgets,
        materials: request
            .materials
            .iter()
            .map(|source| source.budget)
            .collect(),
        emblems: request.emblems.len(),
        vulkan: request.vulkan.map(|facts| FactBits {
            features: [
                facts.features.features_wgpu.bits(),
                facts.features.features_webgpu.bits(),
            ],
            downlevel: facts.downlevel.bits(),
            vendor: facts.vendor,
            instance_flags: facts.instance_flags.bits(),
        }),
    };
    let mut out = Vec::new();
    put_part(&mut out, &serde_json::to_vec(&header)?);
    for source in &request.materials {
        put_part(&mut out, source.wgsl.as_bytes());
    }
    for svg in &request.emblems {
        put_part(&mut out, svg);
    }
    Ok(out)
}

/// The request [`encode_request`] wrote. The daemon of the same build wrote
/// it, so nothing in it is capped.
pub fn decode_request(bytes: &[u8]) -> Result<ContentRequest> {
    let mut parts = Parts { rest: bytes };
    let header: RequestHeader = parts.json(u64::MAX, "the request")?;
    let unlimited = |_| String::new();
    let materials = header
        .materials
        .into_iter()
        .map(|budget| {
            let part = parts.next(u64::MAX, unlimited)?;
            let wgsl =
                String::from_utf8(part.to_vec()).context("a material's WGSL is not UTF-8")?;
            Ok(MaterialSource { wgsl, budget })
        })
        .collect::<Result<_>>()?;
    let emblems = (0..header.emblems)
        .map(|_| parts.next(u64::MAX, unlimited).map(<[u8]>::to_vec))
        .collect::<Result<_>>()?;
    parts.finish()?;
    Ok(ContentRequest {
        budgets: header.budgets,
        materials,
        emblems,
        planned: Vec::new(),
        vulkan: header.vulkan.map(|bits| VulkanShaderFacts {
            features: wgpu::Features {
                features_wgpu: wgpu::FeaturesWGPU::from_bits_retain(bits.features[0]),
                features_webgpu: wgpu::FeaturesWebGPU::from_bits_retain(bits.features[1]),
            },
            downlevel: wgpu::DownlevelFlags::from_bits_retain(bits.downlevel),
            vendor: bits.vendor,
            instance_flags: wgpu::InstanceFlags::from_bits_retain(bits.instance_flags),
        }),
    })
}

/// An answered item: ready, with its texts or pixels in the parts after
/// it, or refused with its reason.
#[derive(Serialize, Deserialize)]
enum ItemHeader<T> {
    Ready(T),
    Refused(String),
}

/// A picture's size, its pixels in the part after it.
#[derive(Serialize, Deserialize)]
struct PictureHeader {
    width: u32,
    height: u32,
}

fn refusal_reason(reason: &str) -> String {
    if reason.len() <= MAX_REFUSAL_REASON_BYTES {
        return reason.to_owned();
    }
    let mut end = MAX_REFUSAL_REASON_BYTES;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

pub fn encode_answer(answer: &ContentAnswer) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    put_part(
        &mut out,
        &serde_json::to_vec(&(answer.materials.len(), answer.pictures.len()))?,
    );
    for material in &answer.materials {
        match material {
            Ok(material) => {
                let mut described = material.clone();
                described.compiled.normalized_wgsl = String::new();
                for stage in &mut described.compiled.glsl_es {
                    stage.source = String::new();
                }
                put_part(
                    &mut out,
                    &serde_json::to_vec(&ItemHeader::Ready(described))?,
                );
                put_part(&mut out, material.compiled.normalized_wgsl.as_bytes());
                for stage in &material.compiled.glsl_es {
                    put_part(&mut out, stage.source.as_bytes());
                }
            }
            Err(reason) => put_part(
                &mut out,
                &serde_json::to_vec(&ItemHeader::<PreparedMaterial>::Refused(refusal_reason(
                    reason,
                )))?,
            ),
        }
    }
    for picture in &answer.pictures {
        match picture {
            Ok(picture) => {
                put_part(
                    &mut out,
                    &serde_json::to_vec(&ItemHeader::Ready(PictureHeader {
                        width: picture.width,
                        height: picture.height,
                    }))?,
                );
                put_part(&mut out, &picture.rgba);
            }
            Err(reason) => put_part(
                &mut out,
                &serde_json::to_vec(&ItemHeader::<PictureHeader>::Refused(refusal_reason(
                    reason,
                )))?,
            ),
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerLimits {
    materials: usize,
    /// Each emblem's width and height, as the daemon planned it.
    pictures: Vec<(u32, u32)>,
}

impl AnswerLimits {
    pub fn new(request: &ContentRequest) -> Self {
        Self {
            materials: request.materials.len(),
            pictures: request.planned.clone(),
        }
    }

    fn picture_bytes(&(width, height): &(u32, u32)) -> u64 {
        u64::from(width) * u64::from(height) * 4
    }

    pub fn max_answer_bytes(&self) -> u64 {
        let items = (self.materials + self.pictures.len()) as u64 + 1;
        // Up to 4 parts per item: header, WGSL, and two GLSL ES stages.
        let framing = items * (MAX_ITEM_HEADER_BYTES + 4 * PART_LENGTH_BYTES);
        MAX_PREPARED_SHADER_TEXTS_BYTES
            + self.pictures.iter().map(Self::picture_bytes).sum::<u64>()
            + framing
    }
}

/// Validates an untrusted child answer against limits while decoding: checks total and per-part
/// lengths before reading, matches material/picture counts and planned dimensions, forbids SPIR-V,
/// and enforces MAX_PREPARED_SHADER_TEXT_BYTES and MAX_PREPARED_SHADER_TEXTS_BYTES.
pub fn read_answer(bytes: &[u8], limits: &AnswerLimits) -> Result<ContentAnswer> {
    ensure!(
        bytes.len() as u64 <= limits.max_answer_bytes(),
        "the answer of {} bytes exceeds the {} it may hold",
        bytes.len(),
        limits.max_answer_bytes()
    );
    let mut parts = Parts { rest: bytes };
    let (materials, pictures): (usize, usize) = parts.json(MAX_ITEM_HEADER_BYTES, "the answer")?;
    ensure!(
        materials == limits.materials && pictures == limits.pictures.len(),
        "the answer holds {materials} materials and {pictures} pictures, where {} and {} were asked for",
        limits.materials,
        limits.pictures.len()
    );
    let mut texts_left = MAX_PREPARED_SHADER_TEXTS_BYTES;
    let mut text = |parts: &mut Parts<'_>| -> Result<String> {
        let part = parts.next(MAX_PREPARED_SHADER_TEXT_BYTES, |_| {
            "a material's shader written out for the GPU exceeds 1 MiB".to_owned()
        })?;
        texts_left = texts_left.checked_sub(part.len() as u64).context(
            "the shaders written out for the GPU of the theme's materials exceed 16 MiB together",
        )?;
        String::from_utf8(part.to_vec()).context("a material's shader text is not UTF-8")
    };
    let mut answered_materials = Vec::with_capacity(materials);
    for _ in 0..materials {
        let header: ItemHeader<PreparedMaterial> =
            parts.json(MAX_ITEM_HEADER_BYTES, "a material's description")?;
        answered_materials.push(match header {
            ItemHeader::Refused(reason) => Err(reason),
            ItemHeader::Ready(mut material) => {
                ensure!(
                    material.compiled.spirv.is_empty(),
                    "the answer carries a material's SPIR-V, which it never may"
                );
                ensure!(
                    material.compiled.normalized_wgsl.is_empty()
                        && material
                            .compiled
                            .glsl_es
                            .iter()
                            .all(|stage| stage.source.is_empty()),
                    "a material's description holds shader text"
                );
                material.compiled.normalized_wgsl = text(&mut parts)?;
                for stage in &mut material.compiled.glsl_es {
                    stage.source = text(&mut parts)?;
                }
                Ok(material)
            }
        });
    }
    let mut answered_pictures = Vec::with_capacity(pictures);
    for planned in &limits.pictures {
        let header: ItemHeader<PictureHeader> =
            parts.json(MAX_ITEM_HEADER_BYTES, "a picture's description")?;
        answered_pictures.push(match header {
            ItemHeader::Refused(reason) => Err(reason),
            ItemHeader::Ready(PictureHeader { width, height }) => {
                ensure!(
                    (width, height) == *planned,
                    "a picture was drawn {width}×{height}, where {}×{} was planned",
                    planned.0,
                    planned.1
                );
                let expected = AnswerLimits::picture_bytes(planned);
                let rgba = parts.next(expected, |length| {
                    format!("a picture's {length} bytes exceed the {expected} planned")
                })?;
                ensure!(
                    rgba.len() as u64 == expected,
                    "a picture's {} bytes fall short of the {expected} planned",
                    rgba.len()
                );
                Ok(PreparedPicture {
                    width,
                    height,
                    rgba: rgba.to_vec(),
                })
            }
        });
    }
    parts.finish()?;
    Ok(ContentAnswer {
        materials: answered_materials,
        pictures: answered_pictures,
    })
}
