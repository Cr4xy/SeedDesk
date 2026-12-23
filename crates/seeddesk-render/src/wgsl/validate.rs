//! Static `naga::Module` safety validator and per-pixel cost estimator.
//!
//! Untrusted Theme Bundles 2.0 WGSL shaders are parsed into Naga IR and
//! checked here before any backend translation or GPU pipeline creation:
//!
//! - Every reachable function call graph is checked for cycles (recursion).
//! - Every `Statement::Loop` is proven to have a compile-time constant upper
//!   bound on iterations without integer wrap-around when required by policy.
//! - Global bindings are isolated to allowed bind groups and permitted
//!   resource classes (no storage buffers, storage textures, atomics, or
//!   compute entry points for untrusted theme materials).
//! - Under a theme policy, fragment entry points are lowered for the CPU tier, which refuses
//!   what that tier cannot run ([`super::cpu_eval::ThemeWgslProfile`]) on every tier alike.
//! - Reachable IR statements and expressions are folded with proven loop
//!   multipliers to produce a [`ShaderCostReport`] and [`ShaderQualityClass`]
//!   for the automatic quality ladder.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::cpu_eval::ThemeWgslProfile;
use super::cpu_lower::LoopBounds;

/// Fallback trip count assumed for dynamic loops when a policy permits
/// unbounded loops (such as trusted built-in shaders like box-sampling passes).
const BUILTIN_DYNAMIC_LOOP_ESTIMATE: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShaderPolicy {
    pub max_loop_iterations: u32,
    /// Maximum nesting depth of loops across functions reachable from an entry point.
    pub max_loop_depth: u32,
    pub max_texture_samples: u32,
    pub max_alu_ops: u32,
    pub max_statements: u32,
    /// Maximum private + call-stack local memory bytes per invocation.
    pub max_private_bytes: u32,
    pub allowed_bind_groups: Vec<u32>,
    pub allow_storage_buffers: bool,
    pub allow_storage_textures: bool,
    /// Whether `@compute` entry points (and workgroup memory) are permitted.
    pub allow_compute: bool,
    pub allow_atomics: bool,
    pub max_cost_score: u32,
    pub require_bounded_loops: bool,
    /// Whether the GLSL ES translation holds every dynamic index and texel
    /// load in range ([`super::restrict`]), refusing a shader it cannot.
    #[serde(default)]
    pub restrict_gles_bounds: bool,
    /// Whether fragment entry points must be inside the [`ThemeWgslProfile`], so that a shader
    /// accepted here runs on every tier, the CPU's included.
    #[serde(default)]
    pub theme_profile: bool,
}

impl ShaderPolicy {
    /// Strict safety policy for untrusted Theme Bundle 2.0 material shaders.
    pub fn theme_material() -> Self {
        Self {
            max_loop_iterations: 64,
            max_loop_depth: 3,
            max_texture_samples: 32,
            max_alu_ops: 2048,
            max_statements: 512,
            max_private_bytes: 4096,
            allowed_bind_groups: vec![0, 1],
            allow_storage_buffers: false,
            allow_storage_textures: false,
            allow_compute: false,
            allow_atomics: false,
            max_cost_score: 4096,
            require_bounded_loops: true,
            restrict_gles_bounds: true,
            theme_profile: true,
        }
    }

    /// What a theme's `window_effect` material may cost, whoever wrote the theme: the rules of
    /// [`Self::theme_material`] with room for more work in each pixel. Such a shader runs only
    /// while a window opens, closes or changes its size, at most 1.6 seconds, and covers one
    /// window, where every other role may cover the whole desktop for as long as it is shown.
    pub fn window_effect_material() -> Self {
        let standard = Self::theme_material();
        let max_alu_ops = 8192;
        Self {
            max_alu_ops,
            max_statements: 1024,
            // As much as an effect within every other limit can score.
            max_cost_score: compute_cost_score(
                max_alu_ops,
                standard.max_texture_samples,
                standard.max_loop_depth,
            ),
            ..standard
        }
    }

    /// Relaxed policy for trusted built-in SeedDesk shaders while still
    /// checking structure, nesting bounds, recursion, and cost reporting.
    pub fn built_in() -> Self {
        Self {
            max_loop_iterations: 1024,
            max_loop_depth: 6,
            max_texture_samples: 256,
            max_alu_ops: 32_768,
            max_statements: 4096,
            max_private_bytes: 16_384,
            allowed_bind_groups: (0..4).collect(),
            allow_storage_buffers: true,
            allow_storage_textures: true,
            allow_compute: true,
            allow_atomics: true,
            max_cost_score: 65_536,
            require_bounded_loops: false,
            restrict_gles_bounds: false,
            theme_profile: false,
        }
    }

    /// Deterministic SHA-256 hex digest of this policy's rules for cache and
    /// worker request keying.
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"seeddesk-shader-policy-v1");
        hasher.update(self.max_loop_iterations.to_le_bytes());
        hasher.update(self.max_loop_depth.to_le_bytes());
        hasher.update(self.max_texture_samples.to_le_bytes());
        hasher.update(self.max_alu_ops.to_le_bytes());
        hasher.update(self.max_statements.to_le_bytes());
        hasher.update(self.max_private_bytes.to_le_bytes());
        let mut groups = self.allowed_bind_groups.clone();
        groups.sort_unstable();
        groups.dedup();
        hasher.update((groups.len() as u32).to_le_bytes());
        for group in groups {
            hasher.update(group.to_le_bytes());
        }
        let flags: u8 = u8::from(self.allow_storage_buffers)
            | (u8::from(self.allow_storage_textures) << 1)
            | (u8::from(self.allow_compute) << 2)
            | (u8::from(self.allow_atomics) << 3)
            | (u8::from(self.require_bounded_loops) << 4)
            | (u8::from(self.restrict_gles_bounds) << 5)
            | (u8::from(self.theme_profile) << 6);
        hasher.update([flags]);
        hasher.update(self.max_cost_score.to_le_bytes());
        hex_digest(&hasher.finalize())
    }
}

/// Typed static safety validation error for a WGSL module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShaderValidationError {
    ComputeDisallowed {
        entry_point: String,
    },
    UnsupportedStage {
        entry_point: String,
        stage: String,
    },
    RecursionDetected {
        function: String,
    },
    UnboundedLoop {
        entry_point: String,
        reason: String,
    },
    LoopIterationsExceeded {
        entry_point: String,
        trip_count: u32,
        limit: u32,
    },
    LoopDepthExceeded {
        entry_point: String,
        depth: u32,
        limit: u32,
    },
    DisallowedBindGroup {
        group: u32,
        binding: u32,
        allowed: Vec<u32>,
    },
    StorageBufferDisallowed {
        group: u32,
        binding: u32,
    },
    StorageTextureDisallowed {
        group: u32,
        binding: u32,
    },
    AtomicsDisallowed {
        context: String,
    },
    /// Workgroup memory was used when `allow_compute` is false.
    WorkgroupMemoryDisallowed {
        context: String,
    },
    TextureSamplesExceeded {
        entry_point: String,
        samples: u32,
        limit: u32,
    },
    AluOpsExceeded {
        entry_point: String,
        alu_ops: u32,
        limit: u32,
    },
    StatementsExceeded {
        entry_point: String,
        statements: u32,
        limit: u32,
    },
    PrivateMemoryExceeded {
        entry_point: String,
        bytes: u32,
        limit: u32,
    },
    CostScoreExceeded {
        entry_point: String,
        cost_score: u32,
        limit: u32,
    },
    LayoutError {
        detail: String,
    },
    /// The shader is outside the [`ThemeWgslProfile`].
    OutsideThemeProfile {
        entry_point: String,
        reason: String,
    },
}

impl fmt::Display for ShaderValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ComputeDisallowed { entry_point } => {
                write!(
                    f,
                    "compute entry point `{entry_point}` is not allowed by policy"
                )
            }
            Self::UnsupportedStage { entry_point, stage } => {
                write!(
                    f,
                    "entry point `{entry_point}` uses unsupported stage `{stage}`"
                )
            }
            Self::RecursionDetected { function } => {
                write!(f, "recursive shader call detected involving `{function}`")
            }
            Self::UnboundedLoop {
                entry_point,
                reason,
            } => {
                write!(f, "unbounded loop in `{entry_point}`: {reason}")
            }
            Self::LoopIterationsExceeded {
                entry_point,
                trip_count,
                limit,
            } => {
                write!(
                    f,
                    "loop in `{entry_point}` runs {trip_count} iterations, exceeding limit {limit}"
                )
            }
            Self::LoopDepthExceeded {
                entry_point,
                depth,
                limit,
            } => {
                write!(
                    f,
                    "loop nesting depth {depth} in `{entry_point}` exceeds limit {limit}"
                )
            }
            Self::DisallowedBindGroup {
                group,
                binding,
                allowed,
            } => {
                write!(
                    f,
                    "binding @group({group}) @binding({binding}) is outside allowed bind groups {allowed:?}"
                )
            }
            Self::StorageBufferDisallowed { group, binding } => {
                write!(
                    f,
                    "storage buffer at @group({group}) @binding({binding}) is not allowed by policy"
                )
            }
            Self::StorageTextureDisallowed { group, binding } => {
                write!(
                    f,
                    "storage texture at @group({group}) @binding({binding}) is not allowed by policy"
                )
            }
            Self::AtomicsDisallowed { context } => {
                write!(f, "atomic usage in {context} is not allowed by policy")
            }
            Self::WorkgroupMemoryDisallowed { context } => {
                write!(f, "workgroup memory in {context} is not allowed by policy")
            }
            Self::TextureSamplesExceeded {
                entry_point,
                samples,
                limit,
            } => {
                write!(
                    f,
                    "entry point `{entry_point}` performs {samples} estimated texture samples, exceeding limit {limit}"
                )
            }
            Self::AluOpsExceeded {
                entry_point,
                alu_ops,
                limit,
            } => {
                write!(
                    f,
                    "entry point `{entry_point}` requires {alu_ops} estimated ALU ops, exceeding limit {limit}"
                )
            }
            Self::StatementsExceeded {
                entry_point,
                statements,
                limit,
            } => {
                write!(
                    f,
                    "entry point `{entry_point}` has {statements} reachable statements, exceeding limit {limit}"
                )
            }
            Self::PrivateMemoryExceeded {
                entry_point,
                bytes,
                limit,
            } => {
                write!(
                    f,
                    "entry point `{entry_point}` uses {bytes} bytes of private/local memory, exceeding limit {limit}"
                )
            }
            Self::CostScoreExceeded {
                entry_point,
                cost_score,
                limit,
            } => {
                write!(
                    f,
                    "entry point `{entry_point}` has static cost score {cost_score}, exceeding limit {limit}"
                )
            }
            Self::LayoutError { detail } => {
                write!(f, "shader type layout calculation failed: {detail}")
            }
            Self::OutsideThemeProfile {
                entry_point,
                reason,
            } => {
                write!(
                    f,
                    "entry point `{entry_point}` is outside the theme WGSL profile: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for ShaderValidationError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ShaderBindingKind {
    UniformBuffer,
    StorageBufferReadOnly,
    StorageBufferReadWrite,
    SampledTexture,
    DepthTexture,
    ExternalTexture,
    StorageTexture,
    Sampler,
    ComparisonSampler,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaderBindingInfo {
    pub group: u32,
    pub binding: u32,
    pub kind: ShaderBindingKind,
    pub name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ShaderStageKind {
    Vertex,
    Fragment,
    Compute,
    Other,
}

impl From<naga::ShaderStage> for ShaderStageKind {
    fn from(stage: naga::ShaderStage) -> Self {
        match stage {
            naga::ShaderStage::Vertex => Self::Vertex,
            naga::ShaderStage::Fragment => Self::Fragment,
            naga::ShaderStage::Compute => Self::Compute,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaderEntryPointInfo {
    pub name: String,
    pub stage: ShaderStageKind,
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum ShaderQualityClass {
    /// Lightweight material (solid fills, simple gradients, basic SDFs).
    #[default]
    Low,
    /// Moderate material (few texture taps or light procedural math).
    Medium,
    /// Expensive material (multi-tap blur, complex lighting/procedural passes).
    High,
    /// Very heavy shader that should step down on lower hardware tiers.
    Excessive,
}

impl ShaderQualityClass {
    pub fn classify(
        cost_score: u32,
        estimated_texture_samples: u32,
        estimated_alu_ops: u32,
    ) -> Self {
        if cost_score <= 128 && estimated_texture_samples <= 2 && estimated_alu_ops <= 128 {
            Self::Low
        } else if cost_score <= 512 && estimated_texture_samples <= 8 && estimated_alu_ops <= 512 {
            Self::Medium
        } else if cost_score <= 2048 && estimated_texture_samples <= 32 && estimated_alu_ops <= 1536
        {
            Self::High
        } else {
            Self::Excessive
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaderCostReport {
    pub estimated_alu_ops: u32,
    pub estimated_texture_samples: u32,
    pub max_loop_depth: u32,
    pub max_loop_trip_count: u32,
    pub statement_count: u32,
    pub private_memory_bytes: u32,
    pub cost_score: u32,
    pub quality_tier: ShaderQualityClass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderValidationResult {
    pub cost: ShaderCostReport,
    pub bindings: Vec<ShaderBindingInfo>,
    pub entry_points: Vec<ShaderEntryPointInfo>,
}

pub fn validate_module(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
    policy: &ShaderPolicy,
) -> Result<ShaderValidationResult, ShaderValidationError> {
    let mut layouter = naga::proc::Layouter::default();
    layouter
        .update(module.to_ctx())
        .map_err(|err| ShaderValidationError::LayoutError {
            detail: err.to_string(),
        })?;

    let mut entry_points = Vec::with_capacity(module.entry_points.len());
    for ep in &module.entry_points {
        match ep.stage {
            naga::ShaderStage::Vertex | naga::ShaderStage::Fragment => {}
            naga::ShaderStage::Compute => {
                if !policy.allow_compute {
                    return Err(ShaderValidationError::ComputeDisallowed {
                        entry_point: ep.name.clone(),
                    });
                }
            }
            other => {
                if !policy.allow_compute {
                    return Err(ShaderValidationError::UnsupportedStage {
                        entry_point: ep.name.clone(),
                        stage: format!("{other:?}"),
                    });
                }
            }
        }
        entry_points.push(ShaderEntryPointInfo {
            name: ep.name.clone(),
            stage: ShaderStageKind::from(ep.stage),
        });
    }

    let mut used_globals: HashSet<naga::Handle<naga::GlobalVariable>> = HashSet::new();
    for (ep_idx, _ep) in module.entry_points.iter().enumerate() {
        let ep_info = info.get_entry_point(ep_idx);
        for (gv_handle, _gv) in module.global_variables.iter() {
            if !ep_info[gv_handle].is_empty() {
                used_globals.insert(gv_handle);
            }
        }
    }

    let mut bindings = Vec::new();
    for (gv_handle, gv) in module.global_variables.iter() {
        let is_used = used_globals.contains(&gv_handle);
        let has_binding = gv.binding.is_some();

        // Always enforce policy on bound globals and used globals so dead-code
        // declarations of forbidden resources cannot sneak past validation.
        if is_used || has_binding {
            validate_global_variable(module, gv, policy)?;
        } else if !policy.allow_atomics && type_contains_atomic(module, gv.ty) {
            return Err(ShaderValidationError::AtomicsDisallowed {
                context: format!(
                    "global variable `{}`",
                    gv.name.as_deref().unwrap_or("<unnamed>")
                ),
            });
        }

        if let Some(binding) = gv.binding {
            bindings.push(ShaderBindingInfo {
                group: binding.group,
                binding: binding.binding,
                kind: classify_binding_kind(module, gv),
                name: gv.name.clone(),
            });
        }
    }
    bindings.sort_by_key(|b| (b.group, b.binding));
    bindings.dedup_by_key(|b| (b.group, b.binding));

    let mut analyzer = ModuleAnalyzer {
        module,
        policy,
        layouter: &layouter,
        func_states: HashMap::new(),
        loop_bounds: LoopBounds::new(),
    };

    let mut fragment_reports = Vec::new();
    let mut all_reports = Vec::new();

    for (ep_idx, ep) in module.entry_points.iter().enumerate() {
        let ep_info = info.get_entry_point(ep_idx);
        let mut global_private_bytes: u32 = 0;
        for (gv_handle, gv) in module.global_variables.iter() {
            if !ep_info[gv_handle].is_empty() && gv.space == naga::AddressSpace::Private {
                global_private_bytes = global_private_bytes.saturating_add(layouter[gv.ty].size);
            }
        }

        let summary = analyzer.analyze_function_body(&ep.function, &ep.name)?;
        let private_memory_bytes = global_private_bytes.saturating_add(summary.max_stack_bytes);
        if private_memory_bytes > policy.max_private_bytes {
            return Err(ShaderValidationError::PrivateMemoryExceeded {
                entry_point: ep.name.clone(),
                bytes: private_memory_bytes,
                limit: policy.max_private_bytes,
            });
        }
        if summary.max_loop_depth > policy.max_loop_depth {
            return Err(ShaderValidationError::LoopDepthExceeded {
                entry_point: ep.name.clone(),
                depth: summary.max_loop_depth,
                limit: policy.max_loop_depth,
            });
        }
        if summary.texture_samples > policy.max_texture_samples {
            return Err(ShaderValidationError::TextureSamplesExceeded {
                entry_point: ep.name.clone(),
                samples: summary.texture_samples,
                limit: policy.max_texture_samples,
            });
        }
        if summary.alu_ops > policy.max_alu_ops {
            return Err(ShaderValidationError::AluOpsExceeded {
                entry_point: ep.name.clone(),
                alu_ops: summary.alu_ops,
                limit: policy.max_alu_ops,
            });
        }
        if summary.static_statements > policy.max_statements {
            return Err(ShaderValidationError::StatementsExceeded {
                entry_point: ep.name.clone(),
                statements: summary.static_statements,
                limit: policy.max_statements,
            });
        }

        let cost_score = compute_cost_score(
            summary.alu_ops,
            summary.texture_samples,
            summary.max_loop_depth,
        );
        if cost_score > policy.max_cost_score {
            return Err(ShaderValidationError::CostScoreExceeded {
                entry_point: ep.name.clone(),
                cost_score,
                limit: policy.max_cost_score,
            });
        }

        let report = ShaderCostReport {
            estimated_alu_ops: summary.alu_ops,
            estimated_texture_samples: summary.texture_samples,
            max_loop_depth: summary.max_loop_depth,
            max_loop_trip_count: summary.max_loop_trip_count,
            statement_count: summary.static_statements,
            private_memory_bytes,
            cost_score,
            quality_tier: ShaderQualityClass::classify(
                cost_score,
                summary.texture_samples,
                summary.alu_ops,
            ),
        };
        if ep.stage == naga::ShaderStage::Fragment {
            fragment_reports.push(report);
        }
        all_reports.push(report);
    }

    if policy.theme_profile {
        ThemeWgslProfile::check(module, info, &analyzer.loop_bounds).map_err(
            |(entry_point, reason)| ShaderValidationError::OutsideThemeProfile {
                entry_point,
                reason,
            },
        )?;
    }

    // Per-pixel cost prefers fragment entry points when present, falling back
    // to the worst entry point across the module otherwise.
    let selected = if !fragment_reports.is_empty() {
        aggregate_cost_reports(&fragment_reports)
    } else {
        aggregate_cost_reports(&all_reports)
    };

    Ok(ShaderValidationResult {
        cost: selected,
        bindings,
        entry_points,
    })
}

fn compute_cost_score(alu_ops: u32, texture_samples: u32, max_loop_depth: u32) -> u32 {
    alu_ops
        .saturating_add(texture_samples.saturating_mul(24))
        .saturating_add(max_loop_depth.saturating_mul(16))
}

fn aggregate_cost_reports(reports: &[ShaderCostReport]) -> ShaderCostReport {
    if reports.is_empty() {
        return ShaderCostReport::default();
    }
    let mut agg = ShaderCostReport::default();
    for r in reports {
        agg.estimated_alu_ops = agg.estimated_alu_ops.max(r.estimated_alu_ops);
        agg.estimated_texture_samples = agg
            .estimated_texture_samples
            .max(r.estimated_texture_samples);
        agg.max_loop_depth = agg.max_loop_depth.max(r.max_loop_depth);
        agg.max_loop_trip_count = agg.max_loop_trip_count.max(r.max_loop_trip_count);
        agg.statement_count = agg.statement_count.max(r.statement_count);
        agg.private_memory_bytes = agg.private_memory_bytes.max(r.private_memory_bytes);
        agg.cost_score = agg.cost_score.max(r.cost_score);
    }
    agg.quality_tier = ShaderQualityClass::classify(
        agg.cost_score,
        agg.estimated_texture_samples,
        agg.estimated_alu_ops,
    );
    agg
}

fn validate_global_variable(
    module: &naga::Module,
    gv: &naga::GlobalVariable,
    policy: &ShaderPolicy,
) -> Result<(), ShaderValidationError> {
    if !policy.allow_atomics && type_contains_atomic(module, gv.ty) {
        return Err(ShaderValidationError::AtomicsDisallowed {
            context: format!(
                "global variable `{}`",
                gv.name.as_deref().unwrap_or("<unnamed>")
            ),
        });
    }

    if gv.space == naga::AddressSpace::WorkGroup && !policy.allow_compute {
        return Err(ShaderValidationError::WorkgroupMemoryDisallowed {
            context: format!(
                "global variable `{}`",
                gv.name.as_deref().unwrap_or("<unnamed>")
            ),
        });
    }

    let (group, binding) = gv.binding.map_or((0, 0), |rb| (rb.group, rb.binding));

    if let Some(rb) = gv.binding {
        if !policy.allowed_bind_groups.contains(&rb.group) {
            return Err(ShaderValidationError::DisallowedBindGroup {
                group: rb.group,
                binding: rb.binding,
                allowed: policy.allowed_bind_groups.clone(),
            });
        }
    }

    if matches!(gv.space, naga::AddressSpace::Storage { .. }) && !policy.allow_storage_buffers {
        return Err(ShaderValidationError::StorageBufferDisallowed { group, binding });
    }

    if !policy.allow_storage_textures && type_is_storage_texture(module, gv.ty) {
        return Err(ShaderValidationError::StorageTextureDisallowed { group, binding });
    }

    Ok(())
}

fn classify_binding_kind(module: &naga::Module, gv: &naga::GlobalVariable) -> ShaderBindingKind {
    match gv.space {
        naga::AddressSpace::Uniform => ShaderBindingKind::UniformBuffer,
        naga::AddressSpace::Storage { access } => {
            if access.contains(naga::StorageAccess::STORE)
                || access.contains(naga::StorageAccess::ATOMIC)
            {
                ShaderBindingKind::StorageBufferReadWrite
            } else {
                ShaderBindingKind::StorageBufferReadOnly
            }
        }
        naga::AddressSpace::Handle => classify_handle_type(module, gv.ty),
        _ => ShaderBindingKind::Other,
    }
}

fn classify_handle_type(module: &naga::Module, ty: naga::Handle<naga::Type>) -> ShaderBindingKind {
    match module.types[ty].inner {
        naga::TypeInner::Image { class, .. } => match class {
            naga::ImageClass::Sampled { .. } => ShaderBindingKind::SampledTexture,
            naga::ImageClass::Depth { .. } => ShaderBindingKind::DepthTexture,
            naga::ImageClass::External => ShaderBindingKind::ExternalTexture,
            naga::ImageClass::Storage { .. } => ShaderBindingKind::StorageTexture,
        },
        naga::TypeInner::Sampler { comparison: false } => ShaderBindingKind::Sampler,
        naga::TypeInner::Sampler { comparison: true } => ShaderBindingKind::ComparisonSampler,
        naga::TypeInner::BindingArray { base, .. } => classify_handle_type(module, base),
        _ => ShaderBindingKind::Other,
    }
}

fn type_is_storage_texture(module: &naga::Module, ty: naga::Handle<naga::Type>) -> bool {
    match module.types[ty].inner {
        naga::TypeInner::Image {
            class: naga::ImageClass::Storage { .. },
            ..
        } => true,
        naga::TypeInner::BindingArray { base, .. } => type_is_storage_texture(module, base),
        _ => false,
    }
}

fn type_contains_atomic(module: &naga::Module, ty: naga::Handle<naga::Type>) -> bool {
    let mut visited = HashSet::new();
    type_contains_atomic_inner(module, ty, &mut visited)
}

fn type_contains_atomic_inner(
    module: &naga::Module,
    ty: naga::Handle<naga::Type>,
    visited: &mut HashSet<naga::Handle<naga::Type>>,
) -> bool {
    if !visited.insert(ty) {
        return false;
    }
    match &module.types[ty].inner {
        naga::TypeInner::Atomic(_) => true,
        naga::TypeInner::Pointer { base, .. }
        | naga::TypeInner::Array { base, .. }
        | naga::TypeInner::BindingArray { base, .. } => {
            type_contains_atomic_inner(module, *base, visited)
        }
        naga::TypeInner::Struct { members, .. } => members
            .iter()
            .any(|m| type_contains_atomic_inner(module, m.ty, visited)),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug)]
enum VisitState {
    Visiting,
    Done(FunctionSummary),
}

#[derive(Clone, Copy, Debug, Default)]
struct FunctionSummary {
    alu_ops: u32,
    texture_samples: u32,
    max_loop_depth: u32,
    max_loop_trip_count: u32,
    static_statements: u32,
    max_stack_bytes: u32,
}

struct ModuleAnalyzer<'a> {
    module: &'a naga::Module,
    policy: &'a ShaderPolicy,
    layouter: &'a naga::proc::Layouter,
    func_states: HashMap<naga::Handle<naga::Function>, VisitState>,
    loop_bounds: LoopBounds,
}

impl<'a> ModuleAnalyzer<'a> {
    fn analyze_helper(
        &mut self,
        handle: naga::Handle<naga::Function>,
        entry_point_name: &str,
    ) -> Result<FunctionSummary, ShaderValidationError> {
        if let Some(state) = self.func_states.get(&handle).copied() {
            return match state {
                VisitState::Visiting => {
                    let func_name = self.module.functions[handle]
                        .name
                        .clone()
                        .unwrap_or_else(|| format!("fn#{:?}", handle.index()));
                    Err(ShaderValidationError::RecursionDetected {
                        function: func_name,
                    })
                }
                VisitState::Done(summary) => Ok(summary),
            };
        }

        self.func_states.insert(handle, VisitState::Visiting);
        let func = &self.module.functions[handle];
        let summary = self.analyze_function_body(func, entry_point_name)?;
        self.func_states.insert(handle, VisitState::Done(summary));
        Ok(summary)
    }

    fn analyze_function_body(
        &mut self,
        func: &naga::Function,
        entry_point_name: &str,
    ) -> Result<FunctionSummary, ShaderValidationError> {
        let mut own_local_bytes: u32 = 0;
        let mut local_consts: HashMap<naga::Handle<naga::LocalVariable>, Option<ConstInt>> =
            HashMap::new();

        for (lv_handle, lv) in func.local_variables.iter() {
            if !self.policy.allow_atomics && type_contains_atomic(self.module, lv.ty) {
                return Err(ShaderValidationError::AtomicsDisallowed {
                    context: format!("local variable in `{entry_point_name}`"),
                });
            }
            own_local_bytes = own_local_bytes.saturating_add(self.layouter[lv.ty].size);

            let init_val = match lv.init {
                Some(expr) => eval_const_int(expr, &func.expressions, self.module),
                None => zero_const_int_for_type(self.module, lv.ty),
            };
            local_consts.insert(lv_handle, init_val);
        }

        let block_summary =
            self.analyze_block(&func.body, func, entry_point_name, 0, &mut local_consts)?;

        Ok(FunctionSummary {
            alu_ops: block_summary.alu_ops,
            texture_samples: block_summary.texture_samples,
            max_loop_depth: block_summary.max_loop_depth,
            max_loop_trip_count: block_summary.max_loop_trip_count,
            static_statements: block_summary.static_statements,
            max_stack_bytes: own_local_bytes.saturating_add(block_summary.max_callee_stack_bytes),
        })
    }

    fn analyze_block(
        &mut self,
        block: &naga::Block,
        func: &naga::Function,
        entry_point_name: &str,
        loop_depth: u32,
        local_consts: &mut HashMap<naga::Handle<naga::LocalVariable>, Option<ConstInt>>,
    ) -> Result<BlockSummary, ShaderValidationError> {
        let mut acc = BlockSummary::default();

        for stmt in block.iter() {
            match stmt {
                naga::Statement::Emit(range) => {
                    let (alu, samples) = estimate_emitted_expressions(range.clone(), func);
                    acc.alu_ops = acc.alu_ops.saturating_add(alu);
                    acc.texture_samples = acc.texture_samples.saturating_add(samples);
                }
                naga::Statement::Block(inner) => {
                    let sub = self.analyze_block(
                        inner,
                        func,
                        entry_point_name,
                        loop_depth,
                        local_consts,
                    )?;
                    acc.merge_sequential(sub);
                }
                naga::Statement::If {
                    condition: _,
                    accept,
                    reject,
                } => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    let mut accept_consts = local_consts.clone();
                    let mut reject_consts = local_consts.clone();
                    let s_accept = self.analyze_block(
                        accept,
                        func,
                        entry_point_name,
                        loop_depth,
                        &mut accept_consts,
                    )?;
                    let s_reject = self.analyze_block(
                        reject,
                        func,
                        entry_point_name,
                        loop_depth,
                        &mut reject_consts,
                    )?;
                    acc.merge_branch(&[s_accept, s_reject]);
                    invalidate_mutated_locals(accept, func, local_consts);
                    invalidate_mutated_locals(reject, func, local_consts);
                }
                naga::Statement::Switch { selector: _, cases } => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    let mut branch_summaries = Vec::with_capacity(cases.len());
                    for case in cases {
                        let mut case_consts = local_consts.clone();
                        let s_case = self.analyze_block(
                            &case.body,
                            func,
                            entry_point_name,
                            loop_depth,
                            &mut case_consts,
                        )?;
                        branch_summaries.push(s_case);
                        invalidate_mutated_locals(&case.body, func, local_consts);
                    }
                    acc.merge_branch(&branch_summaries);
                }
                naga::Statement::Loop {
                    body,
                    continuing,
                    break_if,
                } => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    let next_depth = loop_depth.saturating_add(1);
                    if next_depth > self.policy.max_loop_depth {
                        return Err(ShaderValidationError::LoopDepthExceeded {
                            entry_point: entry_point_name.to_string(),
                            depth: next_depth,
                            limit: self.policy.max_loop_depth,
                        });
                    }

                    let trip_count = match prove_loop_trip_count(
                        body,
                        continuing,
                        *break_if,
                        func,
                        self.module,
                        local_consts,
                    ) {
                        Ok(bound) => {
                            if bound > self.policy.max_loop_iterations {
                                return Err(ShaderValidationError::LoopIterationsExceeded {
                                    entry_point: entry_point_name.to_string(),
                                    trip_count: bound,
                                    limit: self.policy.max_loop_iterations,
                                });
                            }
                            self.loop_bounds.insert(std::ptr::from_ref(body), bound);
                            bound
                        }
                        Err(reason) => {
                            if self.policy.require_bounded_loops {
                                return Err(ShaderValidationError::UnboundedLoop {
                                    entry_point: entry_point_name.to_string(),
                                    reason,
                                });
                            }
                            BUILTIN_DYNAMIC_LOOP_ESTIMATE.min(self.policy.max_loop_iterations)
                        }
                    };

                    // Any local mutated anywhere inside the loop cannot keep its
                    // pre-loop constant across iterations.
                    invalidate_mutated_locals(body, func, local_consts);
                    invalidate_mutated_locals(continuing, func, local_consts);

                    let mut body_consts = local_consts.clone();
                    let s_body = self.analyze_block(
                        body,
                        func,
                        entry_point_name,
                        next_depth,
                        &mut body_consts,
                    )?;
                    let mut cont_consts = body_consts;
                    let s_cont = self.analyze_block(
                        continuing,
                        func,
                        entry_point_name,
                        next_depth,
                        &mut cont_consts,
                    )?;

                    let mut iter_summary = BlockSummary::default();
                    iter_summary.merge_sequential(s_body);
                    iter_summary.merge_sequential(s_cont);

                    acc.alu_ops = acc
                        .alu_ops
                        .saturating_add(iter_summary.alu_ops.saturating_mul(trip_count));
                    acc.texture_samples = acc
                        .texture_samples
                        .saturating_add(iter_summary.texture_samples.saturating_mul(trip_count));
                    acc.static_statements = acc
                        .static_statements
                        .saturating_add(iter_summary.static_statements);
                    acc.max_loop_depth = acc
                        .max_loop_depth
                        .max(next_depth)
                        .max(iter_summary.max_loop_depth);
                    acc.max_loop_trip_count = acc
                        .max_loop_trip_count
                        .max(trip_count)
                        .max(iter_summary.max_loop_trip_count);
                    acc.max_callee_stack_bytes = acc
                        .max_callee_stack_bytes
                        .max(iter_summary.max_callee_stack_bytes);
                }
                naga::Statement::Store { pointer, value } => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    acc.alu_ops = acc.alu_ops.saturating_add(1);
                    match func.expressions[*pointer] {
                        naga::Expression::LocalVariable(lv) => {
                            let val = eval_const_int(*value, &func.expressions, self.module);
                            local_consts.insert(lv, val);
                        }
                        _ => {
                            if let Some(lv) = root_local_variable(*pointer, &func.expressions) {
                                local_consts.insert(lv, None);
                            }
                        }
                    }
                }
                naga::Statement::Call {
                    function,
                    arguments,
                    result: _,
                } => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    for &arg in arguments {
                        if let Some(lv) = root_local_variable(arg, &func.expressions) {
                            local_consts.insert(lv, None);
                        }
                    }
                    let callee = self.analyze_helper(*function, entry_point_name)?;
                    let combined_depth = loop_depth.saturating_add(callee.max_loop_depth);
                    if combined_depth > self.policy.max_loop_depth {
                        return Err(ShaderValidationError::LoopDepthExceeded {
                            entry_point: entry_point_name.to_string(),
                            depth: combined_depth,
                            limit: self.policy.max_loop_depth,
                        });
                    }
                    acc.alu_ops = acc.alu_ops.saturating_add(callee.alu_ops);
                    acc.texture_samples =
                        acc.texture_samples.saturating_add(callee.texture_samples);
                    acc.static_statements = acc
                        .static_statements
                        .saturating_add(callee.static_statements);
                    acc.max_loop_depth = acc.max_loop_depth.max(combined_depth);
                    acc.max_loop_trip_count =
                        acc.max_loop_trip_count.max(callee.max_loop_trip_count);
                    acc.max_callee_stack_bytes =
                        acc.max_callee_stack_bytes.max(callee.max_stack_bytes);
                }
                naga::Statement::Atomic { pointer, .. } => {
                    if !self.policy.allow_atomics {
                        return Err(ShaderValidationError::AtomicsDisallowed {
                            context: format!("entry point `{entry_point_name}`"),
                        });
                    }
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    acc.alu_ops = acc.alu_ops.saturating_add(8);
                    if let Some(lv) = root_local_variable(*pointer, &func.expressions) {
                        local_consts.insert(lv, None);
                    }
                }
                naga::Statement::ImageAtomic { .. } => {
                    if !self.policy.allow_atomics {
                        return Err(ShaderValidationError::AtomicsDisallowed {
                            context: format!("entry point `{entry_point_name}`"),
                        });
                    }
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    acc.alu_ops = acc.alu_ops.saturating_add(8);
                    acc.texture_samples = acc.texture_samples.saturating_add(1);
                }
                naga::Statement::ImageStore { .. } => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    acc.alu_ops = acc.alu_ops.saturating_add(4);
                }
                naga::Statement::WorkGroupUniformLoad { .. } => {
                    if !self.policy.allow_compute {
                        return Err(ShaderValidationError::WorkgroupMemoryDisallowed {
                            context: format!("entry point `{entry_point_name}`"),
                        });
                    }
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    acc.alu_ops = acc.alu_ops.saturating_add(4);
                }
                naga::Statement::ControlBarrier(_) | naga::Statement::MemoryBarrier(_) => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    acc.alu_ops = acc.alu_ops.saturating_add(4);
                }
                naga::Statement::Break
                | naga::Statement::Continue
                | naga::Statement::Return { .. }
                | naga::Statement::Kill => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                }
                naga::Statement::RayQuery { .. }
                | naga::Statement::RayPipelineFunction(_)
                | naga::Statement::SubgroupBallot { .. }
                | naga::Statement::SubgroupGather { .. }
                | naga::Statement::SubgroupCollectiveOperation { .. }
                | naga::Statement::CooperativeStore { .. } => {
                    acc.static_statements = acc.static_statements.saturating_add(1);
                    acc.alu_ops = acc.alu_ops.saturating_add(8);
                }
            }
        }

        Ok(acc)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct BlockSummary {
    alu_ops: u32,
    texture_samples: u32,
    max_loop_depth: u32,
    max_loop_trip_count: u32,
    static_statements: u32,
    max_callee_stack_bytes: u32,
}

impl BlockSummary {
    fn merge_sequential(&mut self, other: Self) {
        self.alu_ops = self.alu_ops.saturating_add(other.alu_ops);
        self.texture_samples = self.texture_samples.saturating_add(other.texture_samples);
        self.max_loop_depth = self.max_loop_depth.max(other.max_loop_depth);
        self.max_loop_trip_count = self.max_loop_trip_count.max(other.max_loop_trip_count);
        self.static_statements = self
            .static_statements
            .saturating_add(other.static_statements);
        self.max_callee_stack_bytes = self
            .max_callee_stack_bytes
            .max(other.max_callee_stack_bytes);
    }

    fn merge_branch(&mut self, branches: &[Self]) {
        let mut branch_alu = 0u32;
        let mut branch_samples = 0u32;
        let mut branch_depth = 0u32;
        let mut branch_trip = 0u32;
        let mut branch_stack = 0u32;
        for b in branches {
            branch_alu = branch_alu.max(b.alu_ops);
            branch_samples = branch_samples.max(b.texture_samples);
            branch_depth = branch_depth.max(b.max_loop_depth);
            branch_trip = branch_trip.max(b.max_loop_trip_count);
            branch_stack = branch_stack.max(b.max_callee_stack_bytes);
            self.static_statements = self.static_statements.saturating_add(b.static_statements);
        }
        self.alu_ops = self.alu_ops.saturating_add(branch_alu);
        self.texture_samples = self.texture_samples.saturating_add(branch_samples);
        self.max_loop_depth = self.max_loop_depth.max(branch_depth);
        self.max_loop_trip_count = self.max_loop_trip_count.max(branch_trip);
        self.max_callee_stack_bytes = self.max_callee_stack_bytes.max(branch_stack);
    }
}

fn estimate_emitted_expressions(
    range: naga::Range<naga::Expression>,
    func: &naga::Function,
) -> (u32, u32) {
    let mut alu: u32 = 0;
    let mut samples: u32 = 0;
    for expr_handle in range {
        match &func.expressions[expr_handle] {
            naga::Expression::ImageSample { .. } | naga::Expression::ImageLoad { .. } => {
                samples = samples.saturating_add(1);
                alu = alu.saturating_add(1);
            }
            naga::Expression::ImageQuery { .. } => {
                alu = alu.saturating_add(1);
            }
            naga::Expression::Binary { op, .. } => {
                let cost = match op {
                    naga::BinaryOperator::Divide | naga::BinaryOperator::Modulo => 4,
                    _ => 1,
                };
                alu = alu.saturating_add(cost);
            }
            naga::Expression::Unary { .. }
            | naga::Expression::Select { .. }
            | naga::Expression::Relational { .. }
            | naga::Expression::As { .. } => {
                alu = alu.saturating_add(1);
            }
            naga::Expression::Derivative { .. } => {
                alu = alu.saturating_add(2);
            }
            naga::Expression::Math { fun, .. } => {
                let cost = match fun {
                    naga::MathFunction::Sin
                    | naga::MathFunction::Cos
                    | naga::MathFunction::Tan
                    | naga::MathFunction::Sinh
                    | naga::MathFunction::Cosh
                    | naga::MathFunction::Tanh
                    | naga::MathFunction::Asin
                    | naga::MathFunction::Acos
                    | naga::MathFunction::Atan
                    | naga::MathFunction::Atan2
                    | naga::MathFunction::Asinh
                    | naga::MathFunction::Acosh
                    | naga::MathFunction::Atanh
                    | naga::MathFunction::Exp
                    | naga::MathFunction::Exp2
                    | naga::MathFunction::Log
                    | naga::MathFunction::Log2
                    | naga::MathFunction::Pow
                    | naga::MathFunction::Inverse => 8,
                    naga::MathFunction::Sqrt
                    | naga::MathFunction::InverseSqrt
                    | naga::MathFunction::Length
                    | naga::MathFunction::Distance
                    | naga::MathFunction::Normalize
                    | naga::MathFunction::Reflect
                    | naga::MathFunction::Refract
                    | naga::MathFunction::SmoothStep
                    | naga::MathFunction::Determinant => 4,
                    _ => 2,
                };
                alu = alu.saturating_add(cost);
            }
            naga::Expression::Compose { .. }
            | naga::Expression::Splat { .. }
            | naga::Expression::Swizzle { .. }
            | naga::Expression::Access { .. }
            | naga::Expression::AccessIndex { .. }
            | naga::Expression::Load { .. } => {
                alu = alu.saturating_add(1);
            }
            naga::Expression::ArrayLength(_)
            | naga::Expression::CooperativeLoad { .. }
            | naga::Expression::CooperativeMultiplyAdd { .. } => {
                alu = alu.saturating_add(2);
            }
            naga::Expression::Literal(_)
            | naga::Expression::Constant(_)
            | naga::Expression::Override(_)
            | naga::Expression::ZeroValue(_)
            | naga::Expression::FunctionArgument(_)
            | naga::Expression::GlobalVariable(_)
            | naga::Expression::LocalVariable(_)
            | naga::Expression::CallResult(_)
            | naga::Expression::AtomicResult { .. }
            | naga::Expression::WorkGroupUniformLoadResult { .. }
            | naga::Expression::RayQueryVertexPositions { .. }
            | naga::Expression::RayQueryProceedResult
            | naga::Expression::RayQueryGetIntersection { .. }
            | naga::Expression::SubgroupBallotResult
            | naga::Expression::SubgroupOperationResult { .. } => {}
        }
    }
    (alu, samples)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConstInt {
    I32(i32),
    U32(u32),
}

impl ConstInt {
    fn as_i128(self) -> i128 {
        match self {
            Self::I32(v) => i128::from(v),
            Self::U32(v) => i128::from(v),
        }
    }

    fn type_bounds(self) -> (i128, i128) {
        match self {
            Self::I32(_) => (i128::from(i32::MIN), i128::from(i32::MAX)),
            Self::U32(_) => (0, i128::from(u32::MAX)),
        }
    }

    fn same_kind(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::I32(_), Self::I32(_)) | (Self::U32(_), Self::U32(_))
        )
    }
}

fn zero_const_int_for_type(
    module: &naga::Module,
    ty: naga::Handle<naga::Type>,
) -> Option<ConstInt> {
    match module.types[ty].inner {
        naga::TypeInner::Scalar(naga::Scalar::I32) => Some(ConstInt::I32(0)),
        naga::TypeInner::Scalar(naga::Scalar::U32) => Some(ConstInt::U32(0)),
        _ => None,
    }
}

fn eval_const_int(
    expr: naga::Handle<naga::Expression>,
    arena: &naga::Arena<naga::Expression>,
    module: &naga::Module,
) -> Option<ConstInt> {
    eval_const_int_depth(expr, arena, module, 0)
}

fn eval_const_int_depth(
    expr: naga::Handle<naga::Expression>,
    arena: &naga::Arena<naga::Expression>,
    module: &naga::Module,
    depth: u32,
) -> Option<ConstInt> {
    if depth > 32 {
        return None;
    }
    match arena[expr] {
        naga::Expression::Literal(naga::Literal::I32(v)) => Some(ConstInt::I32(v)),
        naga::Expression::Literal(naga::Literal::U32(v)) => Some(ConstInt::U32(v)),
        naga::Expression::Literal(naga::Literal::AbstractInt(v)) => {
            i32::try_from(v).ok().map(ConstInt::I32)
        }
        naga::Expression::Constant(handle) => {
            let init = module.constants[handle].init;
            eval_const_int_depth(init, &module.global_expressions, module, depth + 1)
        }
        naga::Expression::ZeroValue(ty) => zero_const_int_for_type(module, ty),
        naga::Expression::Unary {
            op: naga::UnaryOperator::Negate,
            expr: inner,
        } => match eval_const_int_depth(inner, arena, module, depth + 1)? {
            ConstInt::I32(v) => v.checked_neg().map(ConstInt::I32),
            ConstInt::U32(_) => None,
        },
        naga::Expression::Binary { op, left, right } => {
            let lhs = eval_const_int_depth(left, arena, module, depth + 1)?;
            let rhs = eval_const_int_depth(right, arena, module, depth + 1)?;
            match (lhs, rhs, op) {
                (ConstInt::I32(a), ConstInt::I32(b), naga::BinaryOperator::Add) => {
                    a.checked_add(b).map(ConstInt::I32)
                }
                (ConstInt::I32(a), ConstInt::I32(b), naga::BinaryOperator::Subtract) => {
                    a.checked_sub(b).map(ConstInt::I32)
                }
                (ConstInt::I32(a), ConstInt::I32(b), naga::BinaryOperator::Multiply) => {
                    a.checked_mul(b).map(ConstInt::I32)
                }
                (ConstInt::I32(a), ConstInt::I32(b), naga::BinaryOperator::Divide) => {
                    a.checked_div(b).map(ConstInt::I32)
                }
                (ConstInt::I32(a), ConstInt::I32(b), naga::BinaryOperator::Modulo) => {
                    a.checked_rem(b).map(ConstInt::I32)
                }
                (ConstInt::U32(a), ConstInt::U32(b), naga::BinaryOperator::Add) => {
                    a.checked_add(b).map(ConstInt::U32)
                }
                (ConstInt::U32(a), ConstInt::U32(b), naga::BinaryOperator::Subtract) => {
                    a.checked_sub(b).map(ConstInt::U32)
                }
                (ConstInt::U32(a), ConstInt::U32(b), naga::BinaryOperator::Multiply) => {
                    a.checked_mul(b).map(ConstInt::U32)
                }
                (ConstInt::U32(a), ConstInt::U32(b), naga::BinaryOperator::Divide) => {
                    a.checked_div(b).map(ConstInt::U32)
                }
                (ConstInt::U32(a), ConstInt::U32(b), naga::BinaryOperator::Modulo) => {
                    a.checked_rem(b).map(ConstInt::U32)
                }
                _ => None,
            }
        }
        naga::Expression::As {
            expr: inner,
            kind,
            convert: Some(4),
        } => {
            let val = eval_const_int_depth(inner, arena, module, depth + 1)?;
            match (val, kind) {
                (ConstInt::I32(v), naga::ScalarKind::Sint) => Some(ConstInt::I32(v)),
                (ConstInt::I32(v), naga::ScalarKind::Uint) => {
                    u32::try_from(v).ok().map(ConstInt::U32)
                }
                (ConstInt::U32(v), naga::ScalarKind::Uint) => Some(ConstInt::U32(v)),
                (ConstInt::U32(v), naga::ScalarKind::Sint) => {
                    i32::try_from(v).ok().map(ConstInt::I32)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn root_local_variable(
    mut expr: naga::Handle<naga::Expression>,
    arena: &naga::Arena<naga::Expression>,
) -> Option<naga::Handle<naga::LocalVariable>> {
    loop {
        match arena[expr] {
            naga::Expression::LocalVariable(lv) => return Some(lv),
            naga::Expression::Access { base, .. } | naga::Expression::AccessIndex { base, .. } => {
                expr = base;
            }
            _ => return None,
        }
    }
}

fn invalidate_mutated_locals(
    block: &naga::Block,
    func: &naga::Function,
    local_consts: &mut HashMap<naga::Handle<naga::LocalVariable>, Option<ConstInt>>,
) {
    for stmt in block.iter() {
        match stmt {
            naga::Statement::Store { pointer, .. } | naga::Statement::Atomic { pointer, .. } => {
                if let Some(lv) = root_local_variable(*pointer, &func.expressions) {
                    local_consts.insert(lv, None);
                }
            }
            naga::Statement::Call { arguments, .. } => {
                for &arg in arguments {
                    if let Some(lv) = root_local_variable(arg, &func.expressions) {
                        local_consts.insert(lv, None);
                    }
                }
            }
            naga::Statement::Block(inner) => invalidate_mutated_locals(inner, func, local_consts),
            naga::Statement::If { accept, reject, .. } => {
                invalidate_mutated_locals(accept, func, local_consts);
                invalidate_mutated_locals(reject, func, local_consts);
            }
            naga::Statement::Switch { cases, .. } => {
                for case in cases {
                    invalidate_mutated_locals(&case.body, func, local_consts);
                }
            }
            naga::Statement::Loop {
                body, continuing, ..
            } => {
                invalidate_mutated_locals(body, func, local_consts);
                invalidate_mutated_locals(continuing, func, local_consts);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum CheckTiming {
    BeforeBody,
    AfterContinuing,
}

#[derive(Clone, Copy, Debug)]
struct NormalizedCondition {
    counter: naga::Handle<naga::LocalVariable>,
    counter_load_expr: naga::Handle<naga::Expression>,
    continue_op: CmpOp,
    bound: ConstInt,
    timing: CheckTiming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CmpOp {
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Equal,
    NotEqual,
}

impl CmpOp {
    fn from_binary(op: naga::BinaryOperator) -> Option<Self> {
        match op {
            naga::BinaryOperator::Less => Some(Self::Less),
            naga::BinaryOperator::LessEqual => Some(Self::LessEqual),
            naga::BinaryOperator::Greater => Some(Self::Greater),
            naga::BinaryOperator::GreaterEqual => Some(Self::GreaterEqual),
            naga::BinaryOperator::Equal => Some(Self::Equal),
            naga::BinaryOperator::NotEqual => Some(Self::NotEqual),
            _ => None,
        }
    }

    fn flip_operands(self) -> Self {
        match self {
            Self::Less => Self::Greater,
            Self::LessEqual => Self::GreaterEqual,
            Self::Greater => Self::Less,
            Self::GreaterEqual => Self::LessEqual,
            Self::Equal => Self::Equal,
            Self::NotEqual => Self::NotEqual,
        }
    }

    fn negate(self) -> Self {
        match self {
            Self::Less => Self::GreaterEqual,
            Self::LessEqual => Self::Greater,
            Self::Greater => Self::LessEqual,
            Self::GreaterEqual => Self::Less,
            Self::Equal => Self::NotEqual,
            Self::NotEqual => Self::Equal,
        }
    }

    fn holds(self, lhs: i128, rhs: i128) -> bool {
        match self {
            Self::Less => lhs < rhs,
            Self::LessEqual => lhs <= rhs,
            Self::Greater => lhs > rhs,
            Self::GreaterEqual => lhs >= rhs,
            Self::Equal => lhs == rhs,
            Self::NotEqual => lhs != rhs,
        }
    }
}

fn is_empty_or_emit_only(block: &naga::Block) -> bool {
    block.iter().all(|stmt| match stmt {
        naga::Statement::Emit(_) => true,
        naga::Statement::Block(inner) => is_empty_or_emit_only(inner),
        _ => false,
    })
}

fn is_unconditional_break(block: &naga::Block) -> bool {
    for stmt in block.iter() {
        match stmt {
            naga::Statement::Emit(_) => continue,
            naga::Statement::Break => return true,
            naga::Statement::Block(inner) => {
                if is_unconditional_break(inner) {
                    return true;
                }
            }
            _ => return false,
        }
    }
    false
}

fn extract_loop_conditions(
    body: &naga::Block,
    break_if: Option<naga::Handle<naga::Expression>>,
    func: &naga::Function,
    module: &naga::Module,
) -> Vec<NormalizedCondition> {
    let mut candidates = Vec::new();

    let mut emitted_before_header = HashSet::new();
    for stmt in body.iter() {
        match stmt {
            naga::Statement::Emit(range) => {
                for h in range.clone() {
                    emitted_before_header.insert(h);
                }
            }
            naga::Statement::If {
                condition,
                accept,
                reject,
            } => {
                let cond_is_continue =
                    if is_empty_or_emit_only(accept) && is_unconditional_break(reject) {
                        Some(true)
                    } else if is_unconditional_break(accept) && is_empty_or_emit_only(reject) {
                        Some(false)
                    } else {
                        None
                    };

                if let Some(is_continue) = cond_is_continue {
                    if let Some(norm) = parse_condition_expr(
                        *condition,
                        !is_continue,
                        CheckTiming::BeforeBody,
                        func,
                        module,
                    ) {
                        if emitted_before_header.contains(&norm.counter_load_expr) {
                            candidates.push(norm);
                        }
                    }
                }
                break;
            }
            _ => break,
        }
    }

    if let Some(expr) = break_if {
        if let Some(norm) = parse_condition_expr(
            expr,
            true, // break_if breaks when true -> continues when negated
            CheckTiming::AfterContinuing,
            func,
            module,
        ) {
            candidates.push(norm);
        }
    }

    candidates
}

fn parse_condition_expr(
    mut expr: naga::Handle<naga::Expression>,
    mut negated: bool,
    timing: CheckTiming,
    func: &naga::Function,
    module: &naga::Module,
) -> Option<NormalizedCondition> {
    let mut unwrap_guard = 0;
    while let naga::Expression::Unary {
        op: naga::UnaryOperator::LogicalNot,
        expr: inner,
    } = func.expressions[expr]
    {
        negated = !negated;
        expr = inner;
        unwrap_guard += 1;
        if unwrap_guard > 16 {
            return None;
        }
    }

    let naga::Expression::Binary { op, left, right } = func.expressions[expr] else {
        return None;
    };
    let cmp = CmpOp::from_binary(op)?;

    let (counter, counter_load_expr, bound, mut continue_op) =
        if let Some(lv) = extract_local_load(left, &func.expressions) {
            let b = eval_const_int(right, &func.expressions, module)?;
            (lv, left, b, cmp)
        } else {
            let lv = extract_local_load(right, &func.expressions)?;
            let b = eval_const_int(left, &func.expressions, module)?;
            (lv, right, b, cmp.flip_operands())
        };

    if negated {
        continue_op = continue_op.negate();
    }

    Some(NormalizedCondition {
        counter,
        counter_load_expr,
        continue_op,
        bound,
        timing,
    })
}

fn extract_local_load(
    expr: naga::Handle<naga::Expression>,
    arena: &naga::Arena<naga::Expression>,
) -> Option<naga::Handle<naga::LocalVariable>> {
    if let naga::Expression::Load { pointer } = arena[expr] {
        if let naga::Expression::LocalVariable(lv) = arena[pointer] {
            return Some(lv);
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateLocation {
    Continuing,
    Body,
}

#[derive(Clone, Copy, Debug)]
struct CounterUpdate {
    location: UpdateLocation,
    step: i128,
    load_expr: naga::Handle<naga::Expression>,
    emitted_after_update_in_continuing: bool,
}

#[derive(Default)]
struct CounterMutationScan {
    unconditional_stores: Vec<(
        naga::Handle<naga::Expression>,
        HashSet<naga::Handle<naga::Expression>>,
    )>,
    unsafe_mutations: usize,
}

fn scan_counter_mutations(
    block: &naga::Block,
    counter: naga::Handle<naga::LocalVariable>,
    func: &naga::Function,
    unconditional_context: bool,
    emitted_so_far: &mut HashSet<naga::Handle<naga::Expression>>,
    scan: &mut CounterMutationScan,
) {
    for stmt in block.iter() {
        match stmt {
            naga::Statement::Emit(range) => {
                if unconditional_context {
                    for h in range.clone() {
                        emitted_so_far.insert(h);
                    }
                }
            }
            naga::Statement::Block(inner) => {
                scan_counter_mutations(
                    inner,
                    counter,
                    func,
                    unconditional_context,
                    emitted_so_far,
                    scan,
                );
            }
            naga::Statement::Store { pointer, value } => {
                if matches!(func.expressions[*pointer], naga::Expression::LocalVariable(lv) if lv == counter)
                {
                    if unconditional_context {
                        scan.unconditional_stores
                            .push((*value, emitted_so_far.clone()));
                    } else {
                        scan.unsafe_mutations += 1;
                    }
                } else if root_local_variable(*pointer, &func.expressions) == Some(counter) {
                    scan.unsafe_mutations += 1;
                }
            }
            naga::Statement::Atomic { pointer, .. } => {
                if root_local_variable(*pointer, &func.expressions) == Some(counter) {
                    scan.unsafe_mutations += 1;
                }
            }
            naga::Statement::Call { arguments, .. } => {
                for &arg in arguments {
                    if root_local_variable(arg, &func.expressions) == Some(counter) {
                        scan.unsafe_mutations += 1;
                    }
                }
            }
            naga::Statement::If { accept, reject, .. } => {
                let mut dummy = HashSet::new();
                scan_counter_mutations(accept, counter, func, false, &mut dummy, scan);
                scan_counter_mutations(reject, counter, func, false, &mut dummy, scan);
            }
            naga::Statement::Switch { cases, .. } => {
                let mut dummy = HashSet::new();
                for case in cases {
                    scan_counter_mutations(&case.body, counter, func, false, &mut dummy, scan);
                }
            }
            naga::Statement::Loop {
                body, continuing, ..
            } => {
                let mut dummy = HashSet::new();
                scan_counter_mutations(body, counter, func, false, &mut dummy, scan);
                scan_counter_mutations(continuing, counter, func, false, &mut dummy, scan);
            }
            _ => {}
        }
    }
}

/// Checks whether a block contains a `Statement::Continue` targeting the
/// enclosing loop (i.e. not inside an inner `Statement::Loop`).
fn block_contains_outer_continue(block: &naga::Block) -> bool {
    for stmt in block.iter() {
        match stmt {
            naga::Statement::Continue => return true,
            naga::Statement::Block(inner) => {
                if block_contains_outer_continue(inner) {
                    return true;
                }
            }
            naga::Statement::If { accept, reject, .. } => {
                if block_contains_outer_continue(accept) || block_contains_outer_continue(reject) {
                    return true;
                }
            }
            naga::Statement::Switch { cases, .. } => {
                if cases.iter().any(|c| block_contains_outer_continue(&c.body)) {
                    return true;
                }
            }
            naga::Statement::Loop { .. } => {
                // `continue` inside an inner loop targets the inner loop, not this one.
            }
            _ => {}
        }
    }
    false
}

/// Returns expressions emitted in `continuing` strictly after the first
/// unconditional store to `counter` (or all of `continuing` when the update
/// occurred in `body`).
fn emitted_after_counter_update(
    continuing: &naga::Block,
    counter: naga::Handle<naga::LocalVariable>,
    location: UpdateLocation,
    func: &naga::Function,
) -> HashSet<naga::Handle<naga::Expression>> {
    fn collect(
        block: &naga::Block,
        counter: naga::Handle<naga::LocalVariable>,
        func: &naga::Function,
        seen_store: &mut bool,
        out: &mut HashSet<naga::Handle<naga::Expression>>,
    ) {
        for stmt in block.iter() {
            match stmt {
                naga::Statement::Emit(range) if *seen_store => {
                    for h in range.clone() {
                        out.insert(h);
                    }
                }
                naga::Statement::Block(inner) => {
                    collect(inner, counter, func, seen_store, out);
                }
                naga::Statement::Store { pointer, .. }
                    if matches!(
                        func.expressions[*pointer],
                        naga::Expression::LocalVariable(lv) if lv == counter
                    ) =>
                {
                    *seen_store = true;
                }
                _ => {}
            }
        }
    }

    let mut out = HashSet::new();
    let mut seen_store = matches!(location, UpdateLocation::Body);
    collect(continuing, counter, func, &mut seen_store, &mut out);
    out
}

fn find_monotonic_counter_update(
    body: &naga::Block,
    continuing: &naga::Block,
    counter: naga::Handle<naga::LocalVariable>,
    counter_kind: ConstInt,
    break_if_load_expr: Option<naga::Handle<naga::Expression>>,
    func: &naga::Function,
    module: &naga::Module,
) -> Result<CounterUpdate, String> {
    let mut body_emitted = HashSet::new();
    let mut body_scan = CounterMutationScan::default();
    scan_counter_mutations(body, counter, func, true, &mut body_emitted, &mut body_scan);

    let mut cont_emitted = HashSet::new();
    let mut cont_scan = CounterMutationScan::default();
    scan_counter_mutations(
        continuing,
        counter,
        func,
        true,
        &mut cont_emitted,
        &mut cont_scan,
    );

    if body_scan.unsafe_mutations > 0 || cont_scan.unsafe_mutations > 0 {
        return Err("loop counter is conditionally mutated or escapes via pointer".to_string());
    }

    let (location, value_expr, emitted_before_store) = match (
        cont_scan.unconditional_stores.len(),
        body_scan.unconditional_stores.len(),
    ) {
        (1, 0) => {
            let (val, emitted) = cont_scan.unconditional_stores.pop().unwrap();
            (UpdateLocation::Continuing, val, emitted)
        }
        (0, 1) => {
            if block_contains_outer_continue(body) {
                return Err("loop counter update in body can be bypassed by `continue`".to_string());
            }
            let (val, emitted) = body_scan.unconditional_stores.pop().unwrap();
            (UpdateLocation::Body, val, emitted)
        }
        (0, 0) => return Err("loop counter is never updated".to_string()),
        _ => {
            return Err("loop counter is written more than once per iteration".to_string());
        }
    };

    let (load_expr, step) = parse_step_expr(value_expr, counter, counter_kind, func, module)
        .ok_or_else(|| {
            "loop counter update is not a constant non-zero additive step".to_string()
        })?;

    if !emitted_before_store.contains(&load_expr) {
        return Err("loop counter update reads a value captured outside the loop".to_string());
    }

    let emitted_after_update_in_continuing = match break_if_load_expr {
        Some(load_h) => {
            emitted_after_counter_update(continuing, counter, location, func).contains(&load_h)
        }
        None => true,
    };

    Ok(CounterUpdate {
        location,
        step,
        load_expr,
        emitted_after_update_in_continuing,
    })
}

fn parse_step_expr(
    value: naga::Handle<naga::Expression>,
    counter: naga::Handle<naga::LocalVariable>,
    counter_kind: ConstInt,
    func: &naga::Function,
    module: &naga::Module,
) -> Option<(naga::Handle<naga::Expression>, i128)> {
    let naga::Expression::Binary { op, left, right } = func.expressions[value] else {
        return None;
    };
    match op {
        naga::BinaryOperator::Add => {
            if extract_local_load(left, &func.expressions) == Some(counter) {
                let delta = eval_const_int(right, &func.expressions, module)?;
                if !delta.same_kind(counter_kind) {
                    return None;
                }
                let step = delta.as_i128();
                (step != 0).then_some((left, step))
            } else if extract_local_load(right, &func.expressions) == Some(counter) {
                let delta = eval_const_int(left, &func.expressions, module)?;
                if !delta.same_kind(counter_kind) {
                    return None;
                }
                let step = delta.as_i128();
                (step != 0).then_some((right, step))
            } else {
                None
            }
        }
        naga::BinaryOperator::Subtract => {
            if extract_local_load(left, &func.expressions) == Some(counter) {
                let delta = eval_const_int(right, &func.expressions, module)?;
                if !delta.same_kind(counter_kind) {
                    return None;
                }
                let step = -delta.as_i128();
                (step != 0).then_some((left, step))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn prove_loop_trip_count(
    body: &naga::Block,
    continuing: &naga::Block,
    break_if: Option<naga::Handle<naga::Expression>>,
    func: &naga::Function,
    module: &naga::Module,
    local_consts: &HashMap<naga::Handle<naga::LocalVariable>, Option<ConstInt>>,
) -> Result<u32, String> {
    let candidates = extract_loop_conditions(body, break_if, func, module);
    if candidates.is_empty() {
        return Err(
            "loop has no statically constant header or break_if termination condition".to_string(),
        );
    }

    let mut best_trip_count: Option<u32> = None;
    let mut last_error = String::from("could not prove static iteration bound");

    for cond in candidates {
        let Some(Some(init)) = local_consts.get(&cond.counter).copied() else {
            last_error = "loop counter does not have a compile-time constant initial value".into();
            continue;
        };
        if !init.same_kind(cond.bound) {
            last_error = "loop counter and bound types do not match".into();
            continue;
        }

        let break_if_load =
            matches!(cond.timing, CheckTiming::AfterContinuing).then_some(cond.counter_load_expr);
        let update = match find_monotonic_counter_update(
            body,
            continuing,
            cond.counter,
            init,
            break_if_load,
            func,
            module,
        ) {
            Ok(u) => u,
            Err(err) => {
                last_error = err;
                continue;
            }
        };

        // Keep `load_expr` and `location` verified: for `AfterContinuing`, the
        // break_if load must observe the post-update counter value.
        let _ = (update.load_expr, update.location);
        if matches!(cond.timing, CheckTiming::AfterContinuing)
            && !update.emitted_after_update_in_continuing
        {
            last_error = "break_if condition does not inspect the updated loop counter".into();
            continue;
        }

        let (type_min, type_max) = init.type_bounds();
        match compute_proven_trips(
            init.as_i128(),
            update.step,
            cond.continue_op,
            cond.bound.as_i128(),
            cond.timing,
            type_min,
            type_max,
        ) {
            Ok(trips) => {
                best_trip_count = Some(best_trip_count.map_or(trips, |cur| cur.min(trips)));
            }
            Err(err) => {
                last_error = err;
            }
        }
    }

    best_trip_count.ok_or(last_error)
}

fn compute_proven_trips(
    init: i128,
    step: i128,
    continue_op: CmpOp,
    bound: i128,
    timing: CheckTiming,
    type_min: i128,
    type_max: i128,
) -> Result<u32, String> {
    if step == 0 {
        return Err("loop counter step cannot be zero".into());
    }
    match timing {
        CheckTiming::BeforeBody => {
            compute_before_body_trips(init, step, continue_op, bound, type_min, type_max)
        }
        CheckTiming::AfterContinuing => {
            let v1 = init + step;
            if v1 < type_min || v1 > type_max {
                return Err("loop counter wraps around on first iteration".into());
            }
            let remaining =
                compute_before_body_trips(v1, step, continue_op, bound, type_min, type_max)?;
            remaining
                .checked_add(1)
                .ok_or_else(|| "loop trip count overflowed u32".into())
        }
    }
}

fn compute_before_body_trips(
    init: i128,
    step: i128,
    continue_op: CmpOp,
    bound: i128,
    type_min: i128,
    type_max: i128,
) -> Result<u32, String> {
    if !continue_op.holds(init, bound) {
        return Ok(0);
    }

    let trips: i128 = match continue_op {
        CmpOp::Less | CmpOp::LessEqual => {
            if step <= 0 {
                return Err("loop counter moves away from upper bound".into());
            }
            let last = if continue_op == CmpOp::Less {
                bound - 1
            } else {
                bound
            };
            let n = (last - init) / step + 1;
            let exit_val = init + n * step;
            if exit_val > type_max {
                return Err("loop counter overflows before reaching termination bound".into());
            }
            n
        }
        CmpOp::Greater | CmpOp::GreaterEqual => {
            if step >= 0 {
                return Err("loop counter moves away from lower bound".into());
            }
            let abs_step = -step;
            let last = if continue_op == CmpOp::Greater {
                bound + 1
            } else {
                bound
            };
            let n = (init - last) / abs_step + 1;
            let exit_val = init + n * step;
            if exit_val < type_min {
                return Err("loop counter underflows before reaching termination bound".into());
            }
            n
        }
        CmpOp::NotEqual => {
            let diff = bound - init;
            if (diff > 0 && step > 0) || (diff < 0 && step < 0) {
                if diff % step != 0 {
                    return Err("`!=` loop step skips past target bound".into());
                }
                diff / step
            } else {
                return Err("`!=` loop counter moves away from target bound".into());
            }
        }
        CmpOp::Equal => {
            // `init == bound` already verified above, and `step != 0`.
            let exit_val = init + step;
            if exit_val < type_min || exit_val > type_max {
                return Err("loop counter wraps around on single equality iteration".into());
            }
            1
        }
    };

    u32::try_from(trips).map_err(|_| "proven loop trip count exceeds u32".into())
}

pub(crate) fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_and_validate(
        source: &str,
        policy: &ShaderPolicy,
    ) -> Result<ShaderValidationResult, ShaderValidationError> {
        let module = naga::front::wgsl::parse_str(source).expect("valid WGSL test fixture");
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("naga validation passes on test fixture");
        validate_module(&module, &info, policy)
    }

    const GAUSSIAN_BLUR_17: &str = "
        struct BlurParams {
            texel_step: vec2<f32>,
            sigma: f32,
            _pad: f32,
        }
        @group(0) @binding(0) var<uniform> params: BlurParams;
        @group(1) @binding(0) var src_tex: texture_2d<f32>;

        @fragment
        fn fs_blur(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
            var accum = vec4<f32>(0.0);
            var weight_sum = 0.0;
            for (var i: i32 = -8; i <= 8; i += 1) {
                let fi = f32(i);
                let w = exp(-0.5 * (fi * fi) / (params.sigma * params.sigma));
                let sample_uv = uv + params.texel_step * fi;
                accum += textureLoad(src_tex, vec2<i32>(sample_uv * 64.0), 0) * w;
                weight_sum += w;
            }
            return accum / max(weight_sum, 0.0001);
        }
    ";

    #[test]
    fn bounded_17_tap_gaussian_blur_passes_theme_policy() {
        let result = parse_and_validate(GAUSSIAN_BLUR_17, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(result.cost.max_loop_trip_count, 17);
        assert_eq!(result.cost.max_loop_depth, 1);
        assert_eq!(result.cost.estimated_texture_samples, 17);
        assert!(result.cost.estimated_alu_ops > 100);
        assert_eq!(result.bindings.len(), 2);
        assert_eq!(result.bindings[0].kind, ShaderBindingKind::UniformBuffer);
        assert_eq!(result.bindings[1].kind, ShaderBindingKind::SampledTexture);
    }

    #[test]
    fn bounded_for_loop_variants_i32_u32_countdown_nested_and_break_if_pass() {
        // u32 step + continue inside body (continuing block still executes).
        let u32_step = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var sum = 0.0;
                for (var i: u32 = 0u; i < 20u; i += 2u) {
                    if (i == 4u) { continue; }
                    sum += f32(i);
                }
                return vec4<f32>(sum, 0.0, 0.0, 1.0);
            }
        ";
        let res = parse_and_validate(u32_step, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(res.cost.max_loop_trip_count, 10);

        let countdown_i32 = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i: i32 = 7; i >= 0; i--) {
                    acc += f32(i);
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        let res = parse_and_validate(countdown_i32, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(res.cost.max_loop_trip_count, 8);

        // u32 countdown with `>` (no underflow!).
        let countdown_u32 = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i: u32 = 6u; i > 0u; i -= 1u) {
                    acc += f32(i);
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        let res = parse_and_validate(countdown_u32, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(res.cost.max_loop_trip_count, 6);

        let neq_loop = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i: i32 = 0; i != 12; i += 3) {
                    acc += f32(i);
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        let res = parse_and_validate(neq_loop, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(res.cost.max_loop_trip_count, 4);

        // 3-deep nested bounded loops (tests inner loop `Statement::Store` initialization).
        let nested_3 = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var z: i32 = 0; z < 2; z += 1) {
                    for (var y: i32 = 0; y < 3; y += 1) {
                        for (var x: i32 = 0; x < 4; x += 1) {
                            acc += 0.01;
                        }
                    }
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        let res = parse_and_validate(nested_3, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(res.cost.max_loop_depth, 3);
        assert_eq!(res.cost.max_loop_trip_count, 4);

        let break_if_loop = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                var i: i32 = 0;
                loop {
                    acc += f32(i);
                    continuing {
                        i += 1;
                        break if i >= 8;
                    }
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        let res = parse_and_validate(break_if_loop, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(res.cost.max_loop_trip_count, 8);

        let leading_break_loop = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                var i: i32 = 0;
                loop {
                    if (i >= 6) { break; }
                    acc += f32(i);
                    continuing {
                        i += 1;
                    }
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        let res = parse_and_validate(leading_break_loop, &ShaderPolicy::theme_material()).unwrap();
        assert_eq!(res.cost.max_loop_trip_count, 6);
    }

    #[test]
    fn unbounded_and_adversarial_loops_are_rejected() {
        let policy = ShaderPolicy::theme_material();

        let unbounded_loop = "
            struct U { stop: f32 }
            @group(0) @binding(0) var<uniform> u: U;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                loop {
                    acc += 1.0;
                    if (acc > u.stop) { break; }
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(unbounded_loop, &policy),
            Err(ShaderValidationError::UnboundedLoop { .. })
        ));

        let uniform_while = "
            struct U { count: i32 }
            @group(0) @binding(0) var<uniform> u: U;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var i = 0;
                var acc = 0.0;
                while (i < u.count) {
                    acc += 1.0;
                    i += 1;
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(uniform_while, &policy),
            Err(ShaderValidationError::UnboundedLoop { .. })
        ));

        let mutated_counter = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i = 0; i < 10; i += 1) {
                    acc += 1.0;
                    i = 0;
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(mutated_counter, &policy),
            Err(ShaderValidationError::UnboundedLoop { .. })
        ));

        // Unsigned countdown with `>= 0u` wraps around forever.
        let u32_underflow = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i: u32 = 5u; i >= 0u; i -= 1u) {
                    acc += 1.0;
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(u32_underflow, &policy),
            Err(ShaderValidationError::UnboundedLoop { .. })
        ));

        // `!=` step skips past bound.
        let neq_skip = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i: i32 = 0; i != 9; i += 2) {
                    acc += 1.0;
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(neq_skip, &policy),
            Err(ShaderValidationError::UnboundedLoop { .. })
        ));

        // `while` with `continue` bypassing body update.
        let while_continue_bypass = "
            struct U { flag: f32 }
            @group(0) @binding(0) var<uniform> u: U;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var i = 0;
                var acc = 0.0;
                while (i < 10) {
                    if (u.flag > 0.0) { continue; }
                    acc += 1.0;
                    i += 1;
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(while_continue_bypass, &policy),
            Err(ShaderValidationError::UnboundedLoop { .. })
        ));

        // Stale counter load captured before loop.
        let stale_snapshot = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var i = 0;
                let snap = i;
                var acc = 0.0;
                for (; i < 10; i = snap + 1) {
                    acc += 1.0;
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(stale_snapshot, &policy),
            Err(ShaderValidationError::UnboundedLoop { .. })
        ));
    }

    #[test]
    fn excessive_iterations_nesting_samples_private_memory_and_recursion_are_rejected() {
        let policy = ShaderPolicy::theme_material();

        let too_many_iters = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i = 0; i < 65; i += 1) {
                    acc += 0.01;
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(too_many_iters, &policy),
            Err(ShaderValidationError::LoopIterationsExceeded {
                trip_count: 65,
                limit: 64,
                ..
            })
        ));

        let too_deep = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var a = 0; a < 2; a += 1) {
                    for (var b = 0; b < 2; b += 1) {
                        for (var c = 0; c < 2; c += 1) {
                            for (var d = 0; d < 2; d += 1) {
                                acc += 0.01;
                            }
                        }
                    }
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(too_deep, &policy),
            Err(ShaderValidationError::LoopDepthExceeded {
                depth: 4,
                limit: 3,
                ..
            })
        ));

        // Cross-function loop nesting depth (2 + 2 = 4 > 3).
        let too_deep_via_call = "
            fn inner_grid() -> f32 {
                var s = 0.0;
                for (var c = 0; c < 2; c += 1) {
                    for (var d = 0; d < 2; d += 1) {
                        s += 0.01;
                    }
                }
                return s;
            }
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var a = 0; a < 2; a += 1) {
                    for (var b = 0; b < 2; b += 1) {
                        acc += inner_grid();
                    }
                }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(too_deep_via_call, &policy),
            Err(ShaderValidationError::LoopDepthExceeded {
                depth: 4,
                limit: 3,
                ..
            })
        ));

        // 6x6 = 36 texture samples > 32 limit.
        let too_many_samples = "
            @group(1) @binding(0) var tex: texture_2d<f32>;
            @group(1) @binding(1) var samp: sampler;
            @fragment
            fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
                var sum = vec4<f32>(0.0);
                for (var y = 0; y < 6; y += 1) {
                    for (var x = 0; x < 6; x += 1) {
                        sum += textureSample(tex, samp, uv);
                    }
                }
                return sum;
            }
        ";
        assert!(matches!(
            parse_and_validate(too_many_samples, &policy),
            Err(ShaderValidationError::TextureSamplesExceeded {
                samples: 36,
                limit: 32,
                ..
            })
        ));

        // Private memory > 4096 bytes (300 * 16 = 4800 bytes).
        let huge_private = "
            var<private> scratch: array<vec4<f32>, 300>;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                scratch[0] = vec4<f32>(1.0);
                return scratch[0];
            }
        ";
        assert!(matches!(
            parse_and_validate(huge_private, &policy),
            Err(ShaderValidationError::PrivateMemoryExceeded {
                bytes: 4800,
                limit: 4096,
                ..
            })
        ));

        // Synthetic cyclic naga::Module exercises our visited/in-stack DFS recursion guard directly.
        let base_src = "
            fn helper_a() -> f32 { return 1.0; }
            fn helper_b() -> f32 { return helper_a(); }
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                return vec4<f32>(helper_b(), 0.0, 0.0, 1.0);
            }
        ";
        let mut module = naga::front::wgsl::parse_str(base_src).unwrap();
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
        let fn_handles: Vec<_> = module.functions.iter().map(|(h, _)| h).collect();
        let h_a = fn_handles[0];
        let h_b = fn_handles[1];
        module.functions[h_a].body.push(
            naga::Statement::Call {
                function: h_b,
                arguments: Vec::new(),
                result: None,
            },
            naga::Span::UNDEFINED,
        );
        assert!(matches!(
            validate_module(&module, &info, &policy),
            Err(ShaderValidationError::RecursionDetected { .. })
        ));
    }

    #[test]
    fn disallowed_bindings_storage_compute_and_atomics_are_rejected() {
        let policy = ShaderPolicy::theme_material();

        let bad_group = "
            struct U { v: vec4<f32> }
            @group(2) @binding(0) var<uniform> u: U;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> { return u.v; }
        ";
        assert!(matches!(
            parse_and_validate(bad_group, &policy),
            Err(ShaderValidationError::DisallowedBindGroup {
                group: 2,
                binding: 0,
                ..
            })
        ));

        let storage_buf = "
            @group(0) @binding(0) var<storage, read> data: array<vec4<f32>, 4>;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> { return data[0]; }
        ";
        assert!(matches!(
            parse_and_validate(storage_buf, &policy),
            Err(ShaderValidationError::StorageBufferDisallowed {
                group: 0,
                binding: 0
            })
        ));

        let storage_tex = "
            @group(1) @binding(0) var out_tex: texture_storage_2d<rgba8unorm, write>;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                textureStore(out_tex, vec2<i32>(0, 0), vec4<f32>(1.0));
                return vec4<f32>(1.0);
            }
        ";
        assert!(matches!(
            parse_and_validate(storage_tex, &policy),
            Err(ShaderValidationError::StorageTextureDisallowed {
                group: 1,
                binding: 0
            })
        ));

        let compute_shader = "
            @compute @workgroup_size(1)
            fn cs_main() {}
        ";
        assert!(matches!(
            parse_and_validate(compute_shader, &policy),
            Err(ShaderValidationError::ComputeDisallowed { .. })
        ));
        assert!(parse_and_validate(compute_shader, &ShaderPolicy::built_in()).is_ok());

        // Atomic storage buffer rejected when allow_atomics is false (even if storage buffers were allowed).
        let atomic_shader = "
            @group(0) @binding(0) var<storage, read_write> counter: atomic<u32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                atomicAdd(&counter, 1u);
            }
        ";
        let mut no_atomics = ShaderPolicy::built_in();
        no_atomics.allow_atomics = false;
        assert!(matches!(
            parse_and_validate(atomic_shader, &no_atomics),
            Err(ShaderValidationError::AtomicsDisallowed { .. })
        ));
        assert!(parse_and_validate(atomic_shader, &ShaderPolicy::built_in()).is_ok());
    }

    #[test]
    fn static_cost_score_orders_solid_below_gradient_below_17_tap_blur() {
        let policy = ShaderPolicy::theme_material();

        let solid = "
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                return vec4<f32>(0.2, 0.4, 0.8, 1.0);
            }
        ";
        let gradient = "
            struct Grad {
                from_color: vec4<f32>,
                to_color: vec4<f32>,
                axis: vec4<f32>,
            }
            @group(0) @binding(0) var<uniform> grad: Grad;
            @fragment
            fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
                let along = grad.axis.zw - grad.axis.xy;
                let t = clamp(dot(uv - grad.axis.xy, along) / max(dot(along, along), 0.0001), 0.0, 1.0);
                return mix(grad.from_color, grad.to_color, smoothstep(0.0, 1.0, t));
            }
        ";

        let r_solid = parse_and_validate(solid, &policy).unwrap();
        let r_gradient = parse_and_validate(gradient, &policy).unwrap();
        let r_blur = parse_and_validate(GAUSSIAN_BLUR_17, &policy).unwrap();

        assert!(
            r_solid.cost.cost_score < r_gradient.cost.cost_score,
            "solid ({}) must cost less than gradient ({})",
            r_solid.cost.cost_score,
            r_gradient.cost.cost_score
        );
        assert!(
            r_gradient.cost.cost_score < r_blur.cost.cost_score,
            "gradient ({}) must cost less than 17-tap blur ({})",
            r_gradient.cost.cost_score,
            r_blur.cost.cost_score
        );
        assert_eq!(r_solid.cost.quality_tier, ShaderQualityClass::Low);
        assert!(r_blur.cost.quality_tier >= ShaderQualityClass::Medium);
    }
}
