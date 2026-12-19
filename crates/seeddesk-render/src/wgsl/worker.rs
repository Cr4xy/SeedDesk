//! Off-thread background WGSL compilation worker pool.
//!
//! Moves WGSL parsing, static validation, SPIR-V/GLSL translation, and disk
//! cache I/O off the frame-submit thread so display pacing stays unbroken while
//! themes compile. Deduplicates concurrent identical `(source_hash, policy_hash)`
//! requests, serves fast-path hits from an in-memory LRU cache and optional
//! [`DiskShaderCache`], supports clean cancellation, and joins every worker
//! thread on `Drop`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use sha2::{Digest, Sha256};

use super::cache::{CacheTelemetry, DiskShaderCache};
use super::compile::{source_digest, validate_and_compile_with_policy, CompiledShader};
use super::validate::{hex_digest, ShaderPolicy};

pub const WORKER_THREAD_NAME: &str = "seeddesk-shader-compile";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileRequest {
    pub source: String,
    pub policy: ShaderPolicy,
}

impl CompileRequest {
    pub fn new(source: impl Into<String>, policy: ShaderPolicy) -> Self {
        Self {
            source: source.into(),
            policy,
        }
    }

    pub fn theme_material(source: impl Into<String>) -> Self {
        Self::new(source, ShaderPolicy::theme_material())
    }

    pub fn built_in(source: impl Into<String>) -> Self {
        Self::new(source, ShaderPolicy::built_in())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompileWorkerError {
    Cancelled,
    /// The worker pool shut down before starting this queued request.
    WorkerShutDown,
    CompileFailed(String),
}

impl fmt::Display for CompileWorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "shader compilation request was cancelled"),
            Self::WorkerShutDown => {
                write!(f, "shader compilation worker shut down before completion")
            }
            Self::CompileFailed(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for CompileWorkerError {}

pub struct ShaderCompileWorkerConfig {
    /// Number of background worker threads (defaults to 2; values below 1 clamp to 1).
    pub worker_threads: usize,
    pub memory_cache_capacity: usize,
    pub disk_cache: Option<Arc<DiskShaderCache>>,
    /// Optional hook run once on each worker thread at startup (for example,
    /// to pin the thread to `SCHED_OTHER` with `nice = +10`).
    pub on_thread_start: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for ShaderCompileWorkerConfig {
    fn default() -> Self {
        Self {
            worker_threads: 2,
            memory_cache_capacity: 256,
            disk_cache: None,
            on_thread_start: None,
        }
    }
}

impl fmt::Debug for ShaderCompileWorkerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShaderCompileWorkerConfig")
            .field("worker_threads", &self.worker_threads)
            .field("memory_cache_capacity", &self.memory_cache_capacity)
            .field("disk_cache", &self.disk_cache.is_some())
            .field("on_thread_start", &self.on_thread_start.is_some())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RequestKey {
    source_hash: String,
    policy_hash: String,
}

impl RequestKey {
    fn from_request(req: &CompileRequest) -> Self {
        Self {
            source_hash: source_digest(&req.source),
            policy_hash: req.policy.fingerprint(),
        }
    }

    fn disk_storage_key(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"seeddesk-shader-req-v1");
        hasher.update(self.source_hash.as_bytes());
        hasher.update(self.policy_hash.as_bytes());
        hex_digest(&hasher.finalize())
    }
}

enum SlotState {
    Pending,
    Ready(Result<CompiledShader, CompileWorkerError>),
    Taken,
}

struct HandleSlot {
    state: Mutex<SlotState>,
    ready: Condvar,
}

impl HandleSlot {
    fn new_pending() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SlotState::Pending),
            ready: Condvar::new(),
        })
    }

    fn new_ready(result: Result<CompiledShader, CompileWorkerError>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SlotState::Ready(result)),
            ready: Condvar::new(),
        })
    }

    fn resolve(&self, result: Result<CompiledShader, CompileWorkerError>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*guard, SlotState::Pending) {
            *guard = SlotState::Ready(result);
            self.ready.notify_all();
        }
    }

    fn is_ready(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !matches!(*guard, SlotState::Pending)
    }

    fn try_take(&self) -> Option<Result<CompiledShader, CompileWorkerError>> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(&mut *guard, SlotState::Pending) {
            SlotState::Ready(result) => {
                *guard = SlotState::Taken;
                Some(result)
            }
            other => {
                *guard = other;
                None
            }
        }
    }

    fn wait_take(&self) -> Result<CompiledShader, CompileWorkerError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match std::mem::replace(&mut *guard, SlotState::Pending) {
                SlotState::Pending => {
                    guard = self.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                SlotState::Ready(result) => {
                    *guard = SlotState::Taken;
                    return result;
                }
                SlotState::Taken => {
                    *guard = SlotState::Taken;
                    return Err(CompileWorkerError::Cancelled);
                }
            }
        }
    }
}

struct LruCache {
    capacity: usize,
    tick: u64,
    entries: HashMap<RequestKey, (u64, CompiledShader)>,
}

impl LruCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            tick: 0,
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &RequestKey) -> Option<CompiledShader> {
        if self.capacity == 0 {
            return None;
        }
        let entry = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        entry.0 = self.tick;
        Some(entry.1.clone())
    }

    fn insert(&mut self, key: RequestKey, shader: CompiledShader) {
        if self.capacity == 0 {
            return;
        }
        self.tick = self.tick.wrapping_add(1);
        if self.entries.contains_key(&key) {
            self.entries.insert(key, (self.tick, shader));
            return;
        }
        if self.entries.len() >= self.capacity {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(key, (self.tick, shader));
    }
}

struct InFlightJob {
    request: CompileRequest,
    waiters: Vec<Arc<HandleSlot>>,
    started: bool,
}

struct SharedState {
    queue: VecDeque<RequestKey>,
    in_flight: HashMap<RequestKey, InFlightJob>,
    memory_cache: LruCache,
    shutdown: bool,
    telemetry: CacheTelemetry,
    deduplicated_requests: u64,
}

struct WorkerShared {
    state: Mutex<SharedState>,
    wakeup: Condvar,
    disk_cache: Option<Arc<DiskShaderCache>>,
}

pub struct CompileHandle {
    key: RequestKey,
    slot: Arc<HandleSlot>,
    shared: Arc<WorkerShared>,
}

impl CompileHandle {
    pub fn is_ready(&self) -> bool {
        self.slot.is_ready()
    }

    pub fn try_take(&mut self) -> Option<Result<CompiledShader, CompileWorkerError>> {
        self.slot.try_take()
    }

    pub fn wait(self) -> Result<CompiledShader, CompileWorkerError> {
        self.slot.wait_take()
    }

    /// Cancels this handle. If this handle was the last waiter on an unstarted
    /// queued request, the job is dropped before compilation begins.
    pub fn cancel(&mut self) {
        self.slot.resolve(Err(CompileWorkerError::Cancelled));
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let remove_job = if let Some(job) = state.in_flight.get_mut(&self.key) {
            job.waiters.retain(|w| !Arc::ptr_eq(w, &self.slot));
            job.waiters.is_empty() && !job.started
        } else {
            false
        };
        if remove_job {
            state.in_flight.remove(&self.key);
        }
    }
}

pub struct CompileBatchHandle {
    handles: Vec<CompileHandle>,
}

impl CompileBatchHandle {
    pub fn len(&self) -> usize {
        self.handles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    pub fn completed_count(&self) -> usize {
        self.handles.iter().filter(|h| h.is_ready()).count()
    }

    pub fn is_ready(&self) -> bool {
        self.handles.iter().all(CompileHandle::is_ready)
    }

    pub fn try_take(&mut self) -> Option<Vec<Result<CompiledShader, CompileWorkerError>>> {
        if !self.is_ready() {
            return None;
        }
        let mut results = Vec::with_capacity(self.handles.len());
        for handle in &mut self.handles {
            results.push(
                handle
                    .try_take()
                    .unwrap_or(Err(CompileWorkerError::Cancelled)),
            );
        }
        Some(results)
    }

    pub fn wait(self) -> Vec<Result<CompiledShader, CompileWorkerError>> {
        self.handles.into_iter().map(CompileHandle::wait).collect()
    }

    pub fn cancel(&mut self) {
        for handle in &mut self.handles {
            handle.cancel();
        }
    }
}

/// Background multi-threaded WGSL shader compilation pool with deduplication
/// and two-tier (in-memory LRU + persistent disk) caching.
pub struct ShaderCompileWorker {
    shared: Arc<WorkerShared>,
    threads: Vec<JoinHandle<()>>,
}

impl ShaderCompileWorker {
    pub fn new(config: ShaderCompileWorkerConfig) -> anyhow::Result<Self> {
        let worker_count = config.worker_threads.max(1);
        let shared = Arc::new(WorkerShared {
            state: Mutex::new(SharedState {
                queue: VecDeque::new(),
                in_flight: HashMap::new(),
                memory_cache: LruCache::new(config.memory_cache_capacity),
                shutdown: false,
                telemetry: CacheTelemetry::default(),
                deduplicated_requests: 0,
            }),
            wakeup: Condvar::new(),
            disk_cache: config.disk_cache,
        });

        let mut threads = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let shared_clone = Arc::clone(&shared);
            let on_start = config.on_thread_start.clone();
            let handle = thread::Builder::new()
                .name(WORKER_THREAD_NAME.to_string())
                .spawn(move || worker_loop(shared_clone, on_start))?;
            threads.push(handle);
        }

        Ok(Self { shared, threads })
    }

    pub fn worker_count(&self) -> usize {
        self.threads.len()
    }

    pub fn disk_cache(&self) -> Option<&Arc<DiskShaderCache>> {
        self.shared.disk_cache.as_ref()
    }

    pub fn compile_async(&self, request: CompileRequest) -> CompileHandle {
        let key = RequestKey::from_request(&request);
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(cached) = state.memory_cache.get(&key) {
            state.telemetry.hits = state.telemetry.hits.saturating_add(1);
            return CompileHandle {
                key,
                slot: HandleSlot::new_ready(Ok(cached)),
                shared: Arc::clone(&self.shared),
            };
        }

        let slot = HandleSlot::new_pending();

        if let Some(job) = state.in_flight.get_mut(&key) {
            job.waiters.push(Arc::clone(&slot));
            state.deduplicated_requests = state.deduplicated_requests.saturating_add(1);
            return CompileHandle {
                key,
                slot,
                shared: Arc::clone(&self.shared),
            };
        }

        state.in_flight.insert(
            key.clone(),
            InFlightJob {
                request,
                waiters: vec![Arc::clone(&slot)],
                started: false,
            },
        );
        state.queue.push_back(key.clone());
        self.shared.wakeup.notify_one();

        CompileHandle {
            key,
            slot,
            shared: Arc::clone(&self.shared),
        }
    }

    pub fn compile_batch(&self, requests: Vec<CompileRequest>) -> CompileBatchHandle {
        let handles = requests
            .into_iter()
            .map(|req| self.compile_async(req))
            .collect();
        CompileBatchHandle { handles }
    }

    /// Content-free telemetry counters observed by this worker pool (covering
    /// both in-memory and disk cache fast-path hits plus compilations/failures).
    pub fn telemetry(&self) -> CacheTelemetry {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.telemetry
    }

    pub fn deduplicated_count(&self) -> u64 {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.deduplicated_requests
    }
}

impl Drop for ShaderCompileWorker {
    fn drop(&mut self) {
        let dropped_waiters = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            state.queue.clear();
            let mut waiters = Vec::new();
            state.in_flight.retain(|_, job| {
                if !job.started {
                    waiters.append(&mut job.waiters);
                    false
                } else {
                    true
                }
            });
            self.shared.wakeup.notify_all();
            waiters
        };

        for slot in dropped_waiters {
            slot.resolve(Err(CompileWorkerError::WorkerShutDown));
        }

        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(shared: Arc<WorkerShared>, on_thread_start: Option<Arc<dyn Fn() + Send + Sync>>) {
    if let Some(hook) = on_thread_start {
        hook();
    }

    loop {
        let next_job = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(key) = state.queue.pop_front() {
                    if let Some(job) = state.in_flight.get_mut(&key) {
                        if job.waiters.is_empty() {
                            state.in_flight.remove(&key);
                            continue;
                        }
                        job.started = true;
                        break (key, job.request.clone());
                    }
                    // All waiters cancelled before dequeue.
                    continue;
                }
                state = shared.wakeup.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };

        let (key, request) = next_job;
        // Measurement-only compilation duration telemetry; `seeddesk-render` is
        // independent of `seeddesk-core` and does not participate in harness clocks.
        #[allow(clippy::disallowed_methods)]
        let started = Instant::now();
        let disk_key = key.disk_storage_key();

        let (result, from_disk_cache) = if let Some(ref disk_cache) = shared.disk_cache {
            if let Some(entry) = disk_cache.get_by_storage_key(&disk_key) {
                (Ok(entry.shader), true)
            } else {
                match validate_and_compile_with_policy(&request.source, &request.policy) {
                    Ok(compiled) => {
                        #[allow(clippy::disallowed_methods)]
                        let elapsed_us =
                            started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                        let _ = disk_cache.put_by_storage_key(&disk_key, &compiled, None);
                        disk_cache.record_compilation(elapsed_us);
                        (Ok(compiled), false)
                    }
                    Err(err) => {
                        #[allow(clippy::disallowed_methods)]
                        let elapsed_us =
                            started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                        disk_cache.record_failure(elapsed_us);
                        (
                            Err(CompileWorkerError::CompileFailed(format!("{err:#}"))),
                            false,
                        )
                    }
                }
            }
        } else {
            match validate_and_compile_with_policy(&request.source, &request.policy) {
                Ok(compiled) => (Ok(compiled), false),
                Err(err) => (
                    Err(CompileWorkerError::CompileFailed(format!("{err:#}"))),
                    false,
                ),
            }
        };

        #[allow(clippy::disallowed_methods)]
        let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        let waiters = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.telemetry.total_prepare_us =
                state.telemetry.total_prepare_us.saturating_add(elapsed_us);
            if from_disk_cache {
                state.telemetry.hits = state.telemetry.hits.saturating_add(1);
            } else {
                state.telemetry.misses = state.telemetry.misses.saturating_add(1);
                if result.is_ok() {
                    state.telemetry.compilations = state.telemetry.compilations.saturating_add(1);
                } else {
                    state.telemetry.failures = state.telemetry.failures.saturating_add(1);
                }
            }
            if let Ok(ref compiled) = result {
                state.memory_cache.insert(key.clone(), compiled.clone());
            }
            state
                .in_flight
                .remove(&key)
                .map(|job| job.waiters)
                .unwrap_or_default()
        };

        for slot in waiters {
            slot.resolve(result.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{mpsc, Barrier, Weak};

    use super::*;
    use crate::wgsl::cache::DriverIdentity;
    use crate::RenderTier;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "seeddesk-render-wgsl-worker-{label}-{}-{seq}",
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

    fn make_solid(r: f32) -> String {
        format!(
            "@fragment fn fs_main() -> @location(0) vec4<f32> {{ return vec4<f32>({r:.3}, 0.5, 0.25, 1.0); }}"
        )
    }

    fn test_driver() -> DriverIdentity {
        DriverIdentity {
            tier: RenderTier::Vulkan,
            vendor_id: 0x8086,
            device_id: 0x46a6,
            driver_info: "anv 25.0".to_string(),
            engine_abi: 1,
        }
    }

    #[test]
    fn worker_runs_start_hook_with_expected_thread_name_and_compiles_batches() {
        let dir = TempDir::new("batch");
        let disk = Arc::new(DiskShaderCache::new(&dir.path, test_driver()));
        let hook_count = Arc::new(AtomicUsize::new(0));
        let hook_names = Arc::new(Mutex::new(Vec::new()));
        let hook_barrier = Arc::new(Barrier::new(3));

        let hc = Arc::clone(&hook_count);
        let hn = Arc::clone(&hook_names);
        let hb = Arc::clone(&hook_barrier);
        let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 2,
            memory_cache_capacity: 64,
            disk_cache: Some(Arc::clone(&disk)),
            on_thread_start: Some(Arc::new(move || {
                hc.fetch_add(1, Ordering::SeqCst);
                hn.lock()
                    .unwrap()
                    .push(thread::current().name().unwrap_or_default().to_string());
                hb.wait();
            })),
        })
        .unwrap();

        hook_barrier.wait();
        assert_eq!(worker.worker_count(), 2);
        assert_eq!(hook_count.load(Ordering::SeqCst), 2);
        assert_eq!(
            *hook_names.lock().unwrap(),
            vec![
                WORKER_THREAD_NAME.to_string(),
                WORKER_THREAD_NAME.to_string()
            ]
        );

        let batch = worker.compile_batch(vec![
            CompileRequest::theme_material(make_solid(0.1)),
            CompileRequest::theme_material(make_solid(0.2)),
            CompileRequest::theme_material("fn broken( {"),
            CompileRequest::theme_material(make_solid(0.3)),
        ]);
        assert_eq!(batch.len(), 4);
        let results = batch.wait();
        assert_eq!(results.len(), 4);
        assert!(results[0].is_ok());
        assert!(results[1].is_ok());
        assert!(matches!(
            results[2],
            Err(CompileWorkerError::CompileFailed(_))
        ));
        assert!(results[3].is_ok());

        let telem = worker.telemetry();
        assert_eq!(telem.compilations, 3);
        assert_eq!(telem.failures, 1);
    }

    #[test]
    fn disk_and_memory_cache_hits_bypass_recompilation_and_isolate_policies() {
        let dir = TempDir::new("cache-fastpath");
        let shader_src = make_solid(0.8);

        let disk1 = Arc::new(DiskShaderCache::new(&dir.path, test_driver()));
        let worker1 = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 1,
            memory_cache_capacity: 16,
            disk_cache: Some(Arc::clone(&disk1)),
            on_thread_start: None,
        })
        .unwrap();
        let compiled1 = worker1
            .compile_async(CompileRequest::theme_material(shader_src.clone()))
            .wait()
            .unwrap();
        assert_eq!(disk1.telemetry().compilations, 1);
        assert_eq!(disk1.telemetry().hits, 0);
        drop(worker1);

        // Second worker (cold in-memory LRU, fresh DiskShaderCache handle on same dir)
        // must hit disk without invoking Naga compilation.
        let disk2 = Arc::new(DiskShaderCache::new(&dir.path, test_driver()));
        let worker2 = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 1,
            memory_cache_capacity: 16,
            disk_cache: Some(Arc::clone(&disk2)),
            on_thread_start: None,
        })
        .unwrap();
        let compiled2 = worker2
            .compile_async(CompileRequest::theme_material(shader_src.clone()))
            .wait()
            .unwrap();
        assert_eq!(compiled2, compiled1);
        assert_eq!(disk2.telemetry().hits, 1);
        assert_eq!(disk2.telemetry().compilations, 0);

        let mut mem_handle =
            worker2.compile_async(CompileRequest::theme_material(shader_src.clone()));
        assert!(mem_handle.is_ready());
        assert_eq!(mem_handle.try_take().unwrap().unwrap(), compiled1);
        assert_eq!(
            disk2.telemetry().hits,
            1,
            "memory hit should not re-read disk"
        );

        // Policy isolation: a dynamic-loop shader compiled under built_in() must NOT
        // return a cache hit under theme_material().
        let dynamic_loop = "
            struct U { n: i32 }
            @group(0) @binding(0) var<uniform> u: U;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                var acc = 0.0;
                for (var i = 0; i < u.n; i += 1) { acc += 1.0; }
                return vec4<f32>(acc, 0.0, 0.0, 1.0);
            }
        ";
        assert!(worker2
            .compile_async(CompileRequest::built_in(dynamic_loop))
            .wait()
            .is_ok());
        assert!(matches!(
            worker2
                .compile_async(CompileRequest::theme_material(dynamic_loop))
                .wait(),
            Err(CompileWorkerError::CompileFailed(_))
        ));
    }

    #[test]
    fn deduplication_cancellation_and_clean_shutdown_are_deterministic() {
        let dir = TempDir::new("dedup-cancel");
        let disk = Arc::new(DiskShaderCache::new(&dir.path, test_driver()));

        // Gate the single worker thread in its startup hook so submissions queue
        // deterministically with zero sleeps.
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let thread_token = Arc::new(());
        let weak_token: Weak<()> = Arc::downgrade(&thread_token);

        let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 1,
            memory_cache_capacity: 16,
            disk_cache: Some(Arc::clone(&disk)),
            on_thread_start: Some(Arc::new(move || {
                let _hold_token = Arc::clone(&thread_token);
                let _ = started_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            })),
        })
        .unwrap();

        started_rx.recv().unwrap();

        let req_shared = CompileRequest::theme_material(make_solid(0.33));
        let req_cancelled = CompileRequest::theme_material(make_solid(0.66));

        let h1 = worker.compile_async(req_shared.clone());
        let h2 = worker.compile_async(req_shared.clone());
        let mut h3 = worker.compile_async(req_shared);
        let mut h_cancel_only = worker.compile_async(req_cancelled);

        assert_eq!(worker.deduplicated_count(), 2);
        assert!(!h1.is_ready());
        assert!(!h2.is_ready());

        h3.cancel();
        assert!(h3.is_ready());
        assert_eq!(h3.try_take(), Some(Err(CompileWorkerError::Cancelled)));

        h_cancel_only.cancel();
        assert!(h_cancel_only.is_ready());
        assert_eq!(
            h_cancel_only.try_take(),
            Some(Err(CompileWorkerError::Cancelled))
        );

        release_tx.send(()).unwrap();
        let r1 = h1.wait().unwrap();
        let r2 = h2.wait().unwrap();
        assert_eq!(r1, r2);
        assert_eq!(disk.telemetry().compilations, 1);

        // Dropping worker joins all worker threads cleanly (token Arc dropped).
        drop(worker);
        assert_eq!(
            weak_token.strong_count(),
            0,
            "worker thread should exit and drop owned state on Drop"
        );
    }

    #[test]
    fn drop_shuts_down_cleanly_and_wakes_unstarted_waiters() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let worker_alive = Arc::new(());
        let weak_alive: Weak<()> = Arc::downgrade(&worker_alive);

        let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 1,
            memory_cache_capacity: 8,
            disk_cache: None,
            on_thread_start: Some(Arc::new(move || {
                let _guard = Arc::clone(&worker_alive);
                let _ = started_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            })),
        })
        .unwrap();

        started_rx.recv().unwrap();
        let h_queued = worker.compile_async(CompileRequest::theme_material(make_solid(0.9)));

        // Drop the worker on a helper thread: Drop immediately signals shutdown
        // and wakes unstarted queued waiters, then blocks until the worker joins.
        let dropper = thread::spawn(move || drop(worker));
        assert_eq!(h_queued.wait(), Err(CompileWorkerError::WorkerShutDown));
        assert!(
            weak_alive.strong_count() >= 1,
            "worker thread is still gated until released"
        );

        release_tx.send(()).unwrap();
        dropper.join().unwrap();
        assert_eq!(
            weak_alive.strong_count(),
            0,
            "worker thread must be joined before Drop returns"
        );
    }
}
