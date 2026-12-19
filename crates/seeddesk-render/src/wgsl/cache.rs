//! Persistent atomic on-disk shader and GPU pipeline binary cache.
//!
//! Entries are stored at `<root>/<driver_fingerprint>/<cache_key>.sdsc` inside
//! a versioned binary envelope with a magic header and SHA-256 checksum. Every
//! write stages to a sibling temporary file in the same directory, calls
//! `sync_all()`, and atomically renames into place so concurrent writers or
//! sudden termination never leave corrupt files.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::compile::{CompiledShader, GlslEntryPoint};
use super::validate::{
    hex_digest, ShaderBindingInfo, ShaderBindingKind, ShaderCostReport, ShaderEntryPointInfo,
    ShaderQualityClass, ShaderStageKind,
};
use crate::RenderTier;

const CACHE_MAGIC: [u8; 4] = *b"SDSC";
const CACHE_FORMAT_VERSION: u32 = 1;
const HEADER_LEN: usize = 4 + 4 + 4 + 32; // magic + version + payload_len + sha256
const MAX_ENTRY_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;
const CACHE_EXTENSION: &str = "sdsc";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Hardware, driver, and render-engine ABI identity used to isolate cached
/// shader/pipeline binaries across driver or engine upgrades.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DriverIdentity {
    pub tier: RenderTier,
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_info: String,
    pub engine_abi: u32,
}

impl DriverIdentity {
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"seeddesk-driver-identity-v1");
        let tier_tag: u8 = match self.tier {
            RenderTier::Vulkan => 2,
            RenderTier::Gles3 => 1,
            RenderTier::Cpu => 0,
        };
        hasher.update([tier_tag]);
        hasher.update(self.vendor_id.to_le_bytes());
        hasher.update(self.device_id.to_le_bytes());
        hasher.update(self.engine_abi.to_le_bytes());
        hasher.update((self.driver_info.len() as u64).to_le_bytes());
        hasher.update(self.driver_info.as_bytes());
        hex_digest(&hasher.finalize())
    }
}

/// A cached compiled shader together with an optional opaque GPU binary
/// pipeline blob (e.g., Vulkan `VkPipelineCache` or GLES program binary).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedShaderEntry {
    pub shader: CompiledShader,
    pub pipeline_blob: Option<Vec<u8>>,
}

/// Strictly content-free telemetry counters for shader cache activity.
/// Never records shader source text, hashes, or names (`docs/agents/reference/RENDER_ENGINE.md`
/// §7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheTelemetry {
    pub hits: u64,
    pub misses: u64,
    pub compilations: u64,
    pub failures: u64,
    pub total_prepare_us: u64,
}

#[derive(Debug)]
pub struct DiskShaderCache {
    root: PathBuf,
    driver: DriverIdentity,
    driver_fingerprint: String,
    max_bytes: u64,
    hits: AtomicU64,
    misses: AtomicU64,
    compilations: AtomicU64,
    failures: AtomicU64,
    total_prepare_us: AtomicU64,
}

impl DiskShaderCache {
    pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024 * 1024;

    pub fn new(root: impl Into<PathBuf>, driver: DriverIdentity) -> Self {
        Self::with_max_bytes(root, driver, Self::DEFAULT_MAX_BYTES)
    }

    pub fn with_max_bytes(
        root: impl Into<PathBuf>,
        driver: DriverIdentity,
        max_bytes: u64,
    ) -> Self {
        let driver_fingerprint = driver.fingerprint();
        Self {
            root: root.into(),
            driver,
            driver_fingerprint,
            max_bytes,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            compilations: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            total_prepare_us: AtomicU64::new(0),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn driver(&self) -> &DriverIdentity {
        &self.driver
    }

    pub fn driver_dir(&self) -> PathBuf {
        self.root.join(&self.driver_fingerprint)
    }

    /// Maximum total bytes retained across cached entries under `root`.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Path `<root>/<driver_fingerprint>/<cache_key>.sdsc` if `cache_key` is a
    /// safe filename token (non-empty ASCII hex/alphanumeric/`_`/`-`, no slashes).
    pub fn entry_path(&self, cache_key: &str) -> Option<PathBuf> {
        if !is_safe_cache_key(cache_key) {
            return None;
        }
        Some(
            self.driver_dir()
                .join(format!("{cache_key}.{CACHE_EXTENSION}")),
        )
    }

    /// Loads a cached shader entry keyed by `CompiledShader::cache_key`.
    /// Corrupt, truncated, mismatched-key, or wrong-version files return `None` and are deleted
    /// best-effort.
    pub fn get(&self, cache_key: &str) -> Option<CachedShaderEntry> {
        self.get_internal(cache_key, true)
    }

    /// Loads a cached shader entry stored under an arbitrary validated storage
    /// key (such as a `(source_hash, policy_hash)` request key).
    pub(crate) fn get_by_storage_key(&self, storage_key: &str) -> Option<CachedShaderEntry> {
        self.get_internal(storage_key, false)
    }

    fn get_internal(
        &self,
        key: &str,
        require_matching_shader_key: bool,
    ) -> Option<CachedShaderEntry> {
        // Measurement-only prepare duration telemetry; `seeddesk-render` is
        // independent of `seeddesk-core` and does not participate in harness clocks.
        #[allow(clippy::disallowed_methods)]
        let started = Instant::now();
        let Some(path) = self.entry_path(key) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };

        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };

        match decode_envelope(&bytes) {
            Ok(entry) if !require_matching_shader_key || entry.shader.cache_key == key => {
                #[allow(clippy::disallowed_methods)]
                let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                self.hits.fetch_add(1, Ordering::Relaxed);
                self.total_prepare_us
                    .fetch_add(elapsed_us, Ordering::Relaxed);
                Some(entry)
            }
            _ => {
                let _ = fs::remove_file(&path);
                self.misses.fetch_add(1, Ordering::Relaxed);
                tracing::debug!("discarded corrupt or incompatible shader cache entry");
                None
            }
        }
    }

    /// Atomically persists `shader` and optional opaque `pipeline_blob` under
    /// `<root>/<driver_fingerprint>/<shader.cache_key>.sdsc`, enforcing `max_bytes`.
    pub fn put(&self, shader: &CompiledShader, pipeline_blob: Option<&[u8]>) -> anyhow::Result<()> {
        self.put_by_storage_key(&shader.cache_key, shader, pipeline_blob)
    }

    pub(crate) fn put_by_storage_key(
        &self,
        storage_key: &str,
        shader: &CompiledShader,
        pipeline_blob: Option<&[u8]>,
    ) -> anyhow::Result<()> {
        let final_path = self
            .entry_path(storage_key)
            .ok_or_else(|| anyhow::anyhow!("invalid shader cache key"))?;
        let dir = self.driver_dir();
        fs::create_dir_all(&dir).with_context(|| {
            format!("failed to create shader cache directory {}", dir.display())
        })?;

        let entry = CachedShaderEntry {
            shader: shader.clone(),
            pipeline_blob: pipeline_blob.map(<[u8]>::to_vec),
        };
        let encoded = encode_envelope(&entry)?;

        atomic_write_file(&dir, storage_key, &final_path, &encoded)?;
        self.evict_if_needed(&final_path);
        Ok(())
    }

    /// Updates an existing cached shader entry with an opaque GPU binary
    /// pipeline blob. Returns `Ok(false)` if no entry currently exists for `cache_key`.
    pub fn put_pipeline_blob(&self, cache_key: &str, pipeline_blob: &[u8]) -> anyhow::Result<bool> {
        let Some(path) = self.entry_path(cache_key) else {
            return Ok(false);
        };
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => {
                return Err(err).context("failed to read existing shader cache entry");
            }
        };
        let Ok(entry) = decode_envelope(&bytes) else {
            let _ = fs::remove_file(&path);
            return Ok(false);
        };
        if entry.shader.cache_key != cache_key {
            let _ = fs::remove_file(&path);
            return Ok(false);
        }
        self.put(&entry.shader, Some(pipeline_blob))?;
        Ok(true)
    }

    pub fn record_compilation(&self, elapsed_us: u64) {
        self.compilations.fetch_add(1, Ordering::Relaxed);
        self.total_prepare_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
    }

    pub fn record_failure(&self, elapsed_us: u64) {
        self.failures.fetch_add(1, Ordering::Relaxed);
        self.total_prepare_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
    }

    pub fn telemetry(&self) -> CacheTelemetry {
        CacheTelemetry {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            compilations: self.compilations.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            total_prepare_us: self.total_prepare_us.load(Ordering::Relaxed),
        }
    }

    pub fn current_bytes(&self) -> u64 {
        collect_cache_entries(&self.root)
            .into_iter()
            .map(|item| item.size)
            .sum()
    }

    fn evict_if_needed(&self, protected_path: &Path) {
        let mut entries = collect_cache_entries(&self.root);
        let mut total: u64 = entries.iter().map(|e| e.size).sum();
        if total <= self.max_bytes {
            return;
        }

        // Oldest mtime first; keep the entry we just wrote last so it is
        // preserved unless it alone exceeds the cap.
        entries.sort_by(|a, b| {
            let a_protected = a.path == protected_path;
            let b_protected = b.path == protected_path;
            a_protected
                .cmp(&b_protected)
                .then_with(|| a.modified.cmp(&b.modified))
                .then_with(|| a.path.cmp(&b.path))
        });

        for item in entries {
            if total <= self.max_bytes {
                break;
            }
            if item.path == protected_path {
                continue;
            }
            if fs::remove_file(&item.path).is_ok() {
                total = total.saturating_sub(item.size);
            }
        }
    }
}

struct StoredFileMeta {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

fn collect_cache_entries(root: &Path) -> Vec<StoredFileMeta> {
    let mut out = Vec::new();
    let Ok(drivers) = fs::read_dir(root) else {
        return out;
    };
    for driver_entry in drivers.flatten() {
        let driver_path = driver_entry.path();
        if !driver_path.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&driver_path) else {
            continue;
        };
        for file_entry in files.flatten() {
            let path = file_entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some(CACHE_EXTENSION) {
                continue;
            }
            let Ok(meta) = file_entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push(StoredFileMeta {
                path,
                size: meta.len(),
                modified,
            });
        }
    }
    out
}

fn is_safe_cache_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn atomic_write_file(dir: &Path, key: &str, final_path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let pid = std::process::id();
    let mut last_err = None;
    let mut tmp_path = None;
    let mut file = None;

    for _ in 0..16 {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".tmp.{key}.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(opened) => {
                tmp_path = Some(candidate);
                file = Some(opened);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to create temporary shader cache file {}",
                        candidate.display()
                    )
                });
            }
        }
    }

    let Some(mut file) = file else {
        return Err(anyhow::anyhow!(
            "failed to allocate unique temporary shader cache file: {:?}",
            last_err
        ));
    };
    let tmp_path = tmp_path.expect("tmp_path set alongside file");

    let write_result = (|| -> anyhow::Result<()> {
        file.write_all(bytes)
            .context("failed to write shader cache entry")?;
        file.sync_all()
            .context("failed to sync shader cache entry to disk")?;
        Ok(())
    })();

    drop(file);

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "failed to atomically rename shader cache entry into {}",
                final_path.display()
            )
        });
    }

    Ok(())
}

fn encode_envelope(entry: &CachedShaderEntry) -> anyhow::Result<Vec<u8>> {
    let mut payload = Vec::new();
    encode_entry(entry, &mut payload)?;
    if payload.len() > MAX_ENTRY_PAYLOAD_BYTES {
        anyhow::bail!(
            "shader cache entry payload ({} bytes) exceeds cap ({MAX_ENTRY_PAYLOAD_BYTES} bytes)",
            payload.len()
        );
    }

    let payload_len = u32::try_from(payload.len()).context("shader cache payload too large")?;
    let mut hasher = Sha256::new();
    hasher.update(CACHE_MAGIC);
    hasher.update(CACHE_FORMAT_VERSION.to_le_bytes());
    hasher.update(payload_len.to_le_bytes());
    hasher.update(&payload);
    let checksum = hasher.finalize();

    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&CACHE_MAGIC);
    out.extend_from_slice(&CACHE_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(&checksum);
    out.extend_from_slice(&payload);
    Ok(out)
}

fn decode_envelope(bytes: &[u8]) -> Result<CachedShaderEntry, ()> {
    if bytes.len() < HEADER_LEN {
        return Err(());
    }
    if bytes[0..4] != CACHE_MAGIC {
        return Err(());
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().map_err(|_| ())?);
    if version != CACHE_FORMAT_VERSION {
        return Err(());
    }
    let payload_len = u32::from_le_bytes(bytes[8..12].try_into().map_err(|_| ())?) as usize;
    if payload_len > MAX_ENTRY_PAYLOAD_BYTES || bytes.len() != HEADER_LEN + payload_len {
        return Err(());
    }
    let expected_checksum = &bytes[12..44];
    let payload = &bytes[HEADER_LEN..];

    let mut hasher = Sha256::new();
    hasher.update(&bytes[0..12]);
    hasher.update(payload);
    let actual_checksum = hasher.finalize();
    if actual_checksum.as_slice() != expected_checksum {
        return Err(());
    }

    let mut cursor = BinaryReader::new(payload);
    let entry = decode_entry(&mut cursor)?;
    if !cursor.is_eof() {
        return Err(());
    }
    Ok(entry)
}

fn encode_u32(val: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&val.to_le_bytes());
}

fn encode_str(s: &str, out: &mut Vec<u8>) -> anyhow::Result<()> {
    let len = u32::try_from(s.len()).context("string exceeds u32 length")?;
    encode_u32(len, out);
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn encode_opt_str(s: Option<&str>, out: &mut Vec<u8>) -> anyhow::Result<()> {
    match s {
        Some(text) => {
            out.push(1);
            encode_str(text, out)?;
        }
        None => out.push(0),
    }
    Ok(())
}

fn encode_entry(entry: &CachedShaderEntry, out: &mut Vec<u8>) -> anyhow::Result<()> {
    let shader = &entry.shader;
    encode_str(&shader.cache_key, out)?;
    encode_str(&shader.normalized_wgsl, out)?;

    let spirv_len = u32::try_from(shader.spirv.len()).context("SPIR-V exceeds u32 length")?;
    encode_u32(spirv_len, out);
    for &word in &shader.spirv {
        encode_u32(word, out);
    }

    let glsl_len = u32::try_from(shader.glsl_es.len()).context("GLSL entries exceed u32")?;
    encode_u32(glsl_len, out);
    for ep in &shader.glsl_es {
        encode_str(&ep.name, out)?;
        encode_u32(ep.gl_shader_kind, out);
        encode_str(&ep.source, out)?;
    }

    encode_u32(shader.cost.estimated_alu_ops, out);
    encode_u32(shader.cost.estimated_texture_samples, out);
    encode_u32(shader.cost.max_loop_depth, out);
    encode_u32(shader.cost.max_loop_trip_count, out);
    encode_u32(shader.cost.statement_count, out);
    encode_u32(shader.cost.private_memory_bytes, out);
    encode_u32(shader.cost.cost_score, out);
    out.push(match shader.cost.quality_tier {
        ShaderQualityClass::Low => 0,
        ShaderQualityClass::Medium => 1,
        ShaderQualityClass::High => 2,
        ShaderQualityClass::Excessive => 3,
    });

    let bindings_len = u32::try_from(shader.bindings.len()).context("bindings exceed u32")?;
    encode_u32(bindings_len, out);
    for b in &shader.bindings {
        encode_u32(b.group, out);
        encode_u32(b.binding, out);
        out.push(match b.kind {
            ShaderBindingKind::UniformBuffer => 0,
            ShaderBindingKind::StorageBufferReadOnly => 1,
            ShaderBindingKind::StorageBufferReadWrite => 2,
            ShaderBindingKind::SampledTexture => 3,
            ShaderBindingKind::DepthTexture => 4,
            ShaderBindingKind::ExternalTexture => 5,
            ShaderBindingKind::StorageTexture => 6,
            ShaderBindingKind::Sampler => 7,
            ShaderBindingKind::ComparisonSampler => 8,
            ShaderBindingKind::Other => 9,
        });
        encode_opt_str(b.name.as_deref(), out)?;
    }

    let eps_len = u32::try_from(shader.entry_points.len()).context("entry points exceed u32")?;
    encode_u32(eps_len, out);
    for ep in &shader.entry_points {
        encode_str(&ep.name, out)?;
        out.push(match ep.stage {
            ShaderStageKind::Vertex => 0,
            ShaderStageKind::Fragment => 1,
            ShaderStageKind::Compute => 2,
            ShaderStageKind::Other => 3,
        });
    }

    match &entry.pipeline_blob {
        Some(blob) => {
            out.push(1);
            let blob_len = u32::try_from(blob.len()).context("pipeline blob exceeds u32")?;
            encode_u32(blob_len, out);
            out.extend_from_slice(blob);
        }
        None => out.push(0),
    }

    Ok(())
}

struct BinaryReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinaryReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos == self.data.len()
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], ()> {
        let end = self.pos.checked_add(len).ok_or(())?;
        if end > self.data.len() {
            return Err(());
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, ()> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, ()> {
        let slice = self.read_bytes(4)?;
        Ok(u32::from_le_bytes(slice.try_into().map_err(|_| ())?))
    }

    fn read_string(&mut self) -> Result<String, ()> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| ())
    }

    fn read_opt_string(&mut self) -> Result<Option<String>, ()> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_string()?)),
            _ => Err(()),
        }
    }
}

fn decode_entry(reader: &mut BinaryReader<'_>) -> Result<CachedShaderEntry, ()> {
    let cache_key = reader.read_string()?;
    let normalized_wgsl = reader.read_string()?;

    let spirv_len = reader.read_u32()? as usize;
    let spirv_bytes = reader.read_bytes(spirv_len.checked_mul(4).ok_or(())?)?;
    let mut spirv = Vec::with_capacity(spirv_len);
    let (chunks, _) = spirv_bytes.as_chunks::<4>();
    for chunk in chunks {
        spirv.push(u32::from_le_bytes(*chunk));
    }

    let glsl_len = reader.read_u32()? as usize;
    if glsl_len > 1024 {
        return Err(());
    }
    let mut glsl_es = Vec::with_capacity(glsl_len);
    for _ in 0..glsl_len {
        let name = reader.read_string()?;
        let gl_shader_kind = reader.read_u32()?;
        let source = reader.read_string()?;
        glsl_es.push(GlslEntryPoint {
            name,
            gl_shader_kind,
            source,
        });
    }

    let estimated_alu_ops = reader.read_u32()?;
    let estimated_texture_samples = reader.read_u32()?;
    let max_loop_depth = reader.read_u32()?;
    let max_loop_trip_count = reader.read_u32()?;
    let statement_count = reader.read_u32()?;
    let private_memory_bytes = reader.read_u32()?;
    let cost_score = reader.read_u32()?;
    let quality_tier = match reader.read_u8()? {
        0 => ShaderQualityClass::Low,
        1 => ShaderQualityClass::Medium,
        2 => ShaderQualityClass::High,
        3 => ShaderQualityClass::Excessive,
        _ => return Err(()),
    };
    let cost = ShaderCostReport {
        estimated_alu_ops,
        estimated_texture_samples,
        max_loop_depth,
        max_loop_trip_count,
        statement_count,
        private_memory_bytes,
        cost_score,
        quality_tier,
    };

    let bindings_len = reader.read_u32()? as usize;
    if bindings_len > 1024 {
        return Err(());
    }
    let mut bindings = Vec::with_capacity(bindings_len);
    for _ in 0..bindings_len {
        let group = reader.read_u32()?;
        let binding = reader.read_u32()?;
        let kind = match reader.read_u8()? {
            0 => ShaderBindingKind::UniformBuffer,
            1 => ShaderBindingKind::StorageBufferReadOnly,
            2 => ShaderBindingKind::StorageBufferReadWrite,
            3 => ShaderBindingKind::SampledTexture,
            4 => ShaderBindingKind::DepthTexture,
            5 => ShaderBindingKind::ExternalTexture,
            6 => ShaderBindingKind::StorageTexture,
            7 => ShaderBindingKind::Sampler,
            8 => ShaderBindingKind::ComparisonSampler,
            9 => ShaderBindingKind::Other,
            _ => return Err(()),
        };
        let name = reader.read_opt_string()?;
        bindings.push(ShaderBindingInfo {
            group,
            binding,
            kind,
            name,
        });
    }

    let eps_len = reader.read_u32()? as usize;
    if eps_len > 1024 {
        return Err(());
    }
    let mut entry_points = Vec::with_capacity(eps_len);
    for _ in 0..eps_len {
        let name = reader.read_string()?;
        let stage = match reader.read_u8()? {
            0 => ShaderStageKind::Vertex,
            1 => ShaderStageKind::Fragment,
            2 => ShaderStageKind::Compute,
            3 => ShaderStageKind::Other,
            _ => return Err(()),
        };
        entry_points.push(ShaderEntryPointInfo { name, stage });
    }

    let pipeline_blob = match reader.read_u8()? {
        0 => None,
        1 => {
            let blob_len = reader.read_u32()? as usize;
            Some(reader.read_bytes(blob_len)?.to_vec())
        }
        _ => return Err(()),
    };

    Ok(CachedShaderEntry {
        shader: CompiledShader {
            cache_key,
            normalized_wgsl,
            spirv,
            glsl_es,
            cost,
            bindings,
            entry_points,
        },
        pipeline_blob,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::wgsl::compile::validate_and_compile_with_policy;
    use crate::wgsl::validate::ShaderPolicy;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "seeddesk-render-wgsl-cache-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_driver(driver_info: &str) -> DriverIdentity {
        DriverIdentity {
            tier: RenderTier::Vulkan,
            vendor_id: 0x1002,
            device_id: 0x744c,
            driver_info: driver_info.to_string(),
            engine_abi: 1,
        }
    }

    fn compile_solid(r: f32) -> CompiledShader {
        let src = format!(
            "@fragment fn fs_main() -> @location(0) vec4<f32> {{ return vec4<f32>({r:.3}, 0.2, 0.3, 1.0); }}"
        );
        validate_and_compile_with_policy(&src, &ShaderPolicy::theme_material()).unwrap()
    }

    #[test]
    fn save_load_round_trip_with_and_without_pipeline_blob_and_telemetry() {
        let dir = TempDir::new("roundtrip");
        let cache = DiskShaderCache::new(&dir.path, sample_driver("radv 25.0"));
        let shader = compile_solid(0.5);

        assert!(cache.get(&shader.cache_key).is_none());
        assert_eq!(cache.telemetry().misses, 1);
        assert_eq!(cache.telemetry().hits, 0);

        let blob = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03];
        cache.put(&shader, Some(&blob)).unwrap();
        let loaded = cache.get(&shader.cache_key).unwrap();
        assert_eq!(loaded.shader, shader);
        assert_eq!(loaded.pipeline_blob.as_deref(), Some(blob.as_slice()));
        assert_eq!(cache.telemetry().hits, 1);

        let new_blob = vec![0xCA, 0xFE, 0xBA, 0xBE];
        assert!(cache
            .put_pipeline_blob(&shader.cache_key, &new_blob)
            .unwrap());
        let updated = cache.get(&shader.cache_key).unwrap();
        assert_eq!(updated.pipeline_blob.as_deref(), Some(new_blob.as_slice()));
        assert_eq!(cache.telemetry().hits, 2);

        assert!(cache.entry_path("../escape").is_none());
        assert!(cache.get("../escape").is_none());
    }

    #[test]
    fn driver_identity_isolates_cached_entries() {
        let dir = TempDir::new("driver-iso");
        let d1 = sample_driver("radv 25.0");
        let d2 = sample_driver("radv 25.1");
        let mut d3 = d1.clone();
        d3.engine_abi = 2;
        assert_ne!(d1.fingerprint(), d2.fingerprint());
        assert_ne!(d1.fingerprint(), d3.fingerprint());

        let c1 = DiskShaderCache::new(&dir.path, d1);
        let c2 = DiskShaderCache::new(&dir.path, d2);
        let shader = compile_solid(0.25);

        c1.put(&shader, Some(b"vk-pipeline-v1")).unwrap();
        assert!(c1.get(&shader.cache_key).is_some());
        assert!(c2.get(&shader.cache_key).is_none());
    }

    fn overwrite_file_in_place(path: &Path, bytes: &[u8]) {
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .unwrap();
        file.write_all(bytes).unwrap();
    }

    #[test]
    fn corrupt_truncated_and_wrong_version_files_self_heal_as_clean_misses() {
        let dir = TempDir::new("corrupt");
        let cache = DiskShaderCache::new(&dir.path, sample_driver("mesa 25"));
        let shader = compile_solid(0.75);

        cache.put(&shader, Some(b"blob")).unwrap();
        let path = cache.entry_path(&shader.cache_key).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        overwrite_file_in_place(&path, &bytes);
        assert!(cache.get(&shader.cache_key).is_none());
        assert!(!path.exists(), "corrupt file should be removed best-effort");

        cache.put(&shader, None).unwrap();
        let bytes = fs::read(&path).unwrap();
        overwrite_file_in_place(&path, &bytes[..HEADER_LEN / 2]);
        assert!(cache.get(&shader.cache_key).is_none());
        assert!(!path.exists());

        cache.put(&shader, None).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        bytes[4..8].copy_from_slice(&(CACHE_FORMAT_VERSION + 99).to_le_bytes());
        overwrite_file_in_place(&path, &bytes);
        assert!(cache.get(&shader.cache_key).is_none());
        assert!(!path.exists());

        assert_eq!(cache.telemetry().misses, 3);
        assert_eq!(cache.telemetry().hits, 0);
    }

    #[test]
    fn oldest_mtime_eviction_enforces_max_bytes_cap_deterministically() {
        let dir = TempDir::new("evict");
        let s1 = compile_solid(0.1);
        let s2 = compile_solid(0.2);
        let s3 = compile_solid(0.3);

        // Measure one entry's exact serialized size, then cap at 2.5 entries so
        // inserting a 3rd entry must evict exactly the oldest entry (`s1`).
        let probe = DiskShaderCache::new(&dir.path, sample_driver("evict-test"));
        probe.put(&s1, Some(&vec![7u8; 512])).unwrap();
        let p1 = probe.entry_path(&s1.cache_key).unwrap();
        let one_size = fs::metadata(&p1).unwrap().len();
        fs::remove_file(&p1).unwrap();

        let cap = one_size * 2 + one_size / 2;
        let cache = DiskShaderCache::with_max_bytes(&dir.path, sample_driver("evict-test"), cap);

        cache.put(&s1, Some(&vec![1u8; 512])).unwrap();
        let p1 = cache.entry_path(&s1.cache_key).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&p1)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001))
            .unwrap();

        cache.put(&s2, Some(&vec![2u8; 512])).unwrap();
        let p2 = cache.entry_path(&s2.cache_key).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&p2)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_002))
            .unwrap();

        cache.put(&s3, Some(&vec![3u8; 512])).unwrap();
        assert!(cache.current_bytes() <= cap);
        assert!(
            cache.get(&s1.cache_key).is_none(),
            "oldest entry should be evicted"
        );
        assert!(
            cache.get(&s2.cache_key).is_some(),
            "newer entry should stay"
        );
        assert!(
            cache.get(&s3.cache_key).is_some(),
            "newest entry should stay"
        );
    }

    #[test]
    fn concurrent_atomic_writes_leave_valid_files_and_no_temp_leftovers() {
        let dir = TempDir::new("atomic");
        let cache = Arc::new(DiskShaderCache::new(&dir.path, sample_driver("atomic")));
        let shader = Arc::new(compile_solid(0.42));

        let mut threads = Vec::new();
        for idx in 0..8u8 {
            let cache = Arc::clone(&cache);
            let shader = Arc::clone(&shader);
            threads.push(thread::spawn(move || {
                let blob = vec![idx; 128];
                for _ in 0..8 {
                    cache.put(&shader, Some(&blob)).unwrap();
                    let loaded = cache.get(&shader.cache_key).unwrap();
                    assert_eq!(loaded.shader.cache_key, shader.cache_key);
                    assert_eq!(loaded.pipeline_blob.as_ref().unwrap().len(), 128);
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }

        let leftovers: Vec<_> = fs::read_dir(cache.driver_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temp files should remain after atomic rename"
        );
    }
}
