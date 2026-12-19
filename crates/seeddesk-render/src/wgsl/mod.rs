//! WGSL static safety validation, cost estimation, multi-target translation,
//! persistent atomic shader/pipeline caching, and background compilation.

pub mod cache;
pub mod compile;
mod restrict;
pub mod validate;
pub mod worker;

pub use cache::{CacheTelemetry, CachedShaderEntry, DiskShaderCache, DriverIdentity};
pub use compile::{
    validate_and_compile, validate_and_compile_with_policy, CompiledShader, GlslEntryPoint,
};
pub use validate::{
    validate_module, ShaderBindingInfo, ShaderBindingKind, ShaderCostReport, ShaderEntryPointInfo,
    ShaderPolicy, ShaderQualityClass, ShaderStageKind, ShaderValidationError,
    ShaderValidationResult,
};
pub use worker::{
    CompileBatchHandle, CompileHandle, CompileRequest, CompileWorkerError, ShaderCompileWorker,
    ShaderCompileWorkerConfig, WORKER_THREAD_NAME,
};
