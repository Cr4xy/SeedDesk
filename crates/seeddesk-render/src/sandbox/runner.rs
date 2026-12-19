//! Running the active theme's WebAssembly module away from the drawing thread.
//!
//! A tick may take its whole fuel, [`super::MAX_FRAME_FUEL`], which is more
//! than one refresh of a fast display can spare on an ordinary machine, so
//! the drawing thread never runs one. It hands each output's newest frame
//! input to [`ThemeModuleRunner::request`] and draws the newest result that
//! output's module finished ([`ThemeModuleRunner::latest`]), waiting for
//! nothing. A request the module has not reached yet is replaced by the next
//! one, so a slow module skips frames instead of falling behind.
//!
//! A render daemon, which draws for one GPU, has one runner for every
//! output it drives. Each output runs its own instance of the module,
//! started on the runner's thread, with its own memory and clock: its
//! `host_dt_ms` is the time between that output's ticks, so displays of
//! different refresh rates each see time advance steadily and no instance
//! steps twice for one moment. A trap or fuel exhaustion in any instance
//! quarantines the module for every output this runner drives: every
//! instance, request and finished result goes with it, so none of its
//! displays keeps drawing what the module drew before it stopped. The
//! runner then calls its waker ([`ThemeModuleRunner::set_waker`]), so every
//! display its render daemon drives, idle or not, draws a frame without the
//! module.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use anyhow::Context;

use crate::pipeline_builder::PipelineWaker;

use super::{
    HostProtectedZones, SandboxFrameInput, SandboxTickResult, ThemeSandbox, ThemeSandboxFactory,
};

pub const THEME_MODULE_THREAD_NAME: &str = "seeddesk-theme-module";

#[derive(Clone, Debug)]
pub struct ModuleTickRequest {
    /// The frame's input; its `dt_ms` is replaced by the time since this
    /// output's instance last ran, and its `frame_seq` by how often it ran
    /// before.
    pub input: SandboxFrameInput,
    pub protected: HostProtectedZones,
}

/// One output's newest finished tick, with the frame input it was drawn
/// for, so a caller can tell whether it still fits the frame it would draw.
#[derive(Clone, Debug)]
pub struct FinishedTick {
    pub input: SandboxFrameInput,
    pub result: SandboxTickResult,
}

struct OutputModule {
    sandbox: ThemeSandbox,
    last_time_ms: Option<f64>,
    ticks: u64,
    #[cfg(test)]
    freed: Option<TestHook>,
}

#[cfg(test)]
impl Drop for OutputModule {
    fn drop(&mut self) {
        if let Some(freed) = &self.freed {
            freed();
        }
    }
}

#[cfg(test)]
type TestHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct RunnerTestHooks {
    /// Called on the runner's thread, with no lock held, before each tick.
    pub(crate) before_tick: Option<TestHook>,
    pub(crate) instance_freed: Option<TestHook>,
}

struct RunningModule {
    factory: ThemeSandboxFactory,
    /// Each output's instance while the thread is not running it.
    instances: BTreeMap<u32, OutputModule>,
    /// Each output's newest frame not run yet, and the order they arrived.
    pending: BTreeMap<u32, ModuleTickRequest>,
    order: VecDeque<u32>,
    results: BTreeMap<u32, FinishedTick>,
}

/// What the runner holds. A quarantined module keeps only its reason: no
/// instance, request or result survives it, so nothing it drew can be drawn
/// again on any output.
#[derive(Default)]
enum ModuleState {
    #[default]
    None,
    Running(RunningModule),
    Quarantined {
        reason: String,
    },
}

#[derive(Default)]
struct RunnerState {
    /// Moves with every [`ThemeModuleRunner::install`]; a tick started under
    /// an older one is discarded.
    generation: u64,
    module: ModuleState,
    /// Called once each time a module is quarantined.
    waker: Option<PipelineWaker>,
    #[cfg(test)]
    hooks: RunnerTestHooks,
    busy: bool,
    shutdown: bool,
}

impl RunnerState {
    fn runnable(&self) -> bool {
        matches!(&self.module, ModuleState::Running(module) if !module.order.is_empty())
    }
}

struct Shared {
    state: Mutex<RunnerState>,
    work: Condvar,
    idle: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, RunnerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct ThemeModuleRunner {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ThemeModuleRunner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.shared.lock();
        let outputs = match &state.module {
            ModuleState::Running(module) => module.instances.len(),
            ModuleState::None | ModuleState::Quarantined { .. } => 0,
        };
        formatter
            .debug_struct("ThemeModuleRunner")
            .field("active", &!matches!(state.module, ModuleState::None))
            .field("outputs", &outputs)
            .field(
                "quarantined",
                &matches!(state.module, ModuleState::Quarantined { .. }),
            )
            .finish()
    }
}

impl ThemeModuleRunner {
    pub fn spawn() -> anyhow::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(RunnerState::default()),
            work: Condvar::new(),
            idle: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name(THEME_MODULE_THREAD_NAME.to_owned())
            .spawn(move || run_worker(&worker_shared))
            .context("start the theme module thread")?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// Makes `factory`'s module the one that runs, or none, dropping every
    /// instance, request and result of the one before.
    pub fn install(&self, factory: Option<ThemeSandboxFactory>) {
        let mut state = self.shared.lock();
        state.generation = state.generation.wrapping_add(1);
        let replaced = std::mem::replace(
            &mut state.module,
            factory.map_or(ModuleState::None, |factory| {
                ModuleState::Running(RunningModule {
                    factory,
                    instances: BTreeMap::new(),
                    pending: BTreeMap::new(),
                    order: VecDeque::new(),
                    results: BTreeMap::new(),
                })
            }),
        );
        self.shared.idle.notify_all();
        // The module before is freed with the lock released.
        drop(state);
        drop(replaced);
    }

    /// Called on the runner's thread with no lock held when a module is quarantined.
    pub fn set_waker(&self, waker: Option<PipelineWaker>) {
        self.shared.lock().waker = waker;
    }

    #[cfg(test)]
    pub(crate) fn set_test_hooks(&self, hooks: RunnerTestHooks) {
        self.shared.lock().hooks = hooks;
    }

    /// Whether a module is installed, quarantined or not.
    pub fn is_active(&self) -> bool {
        !matches!(self.shared.lock().module, ModuleState::None)
    }

    pub fn is_quarantined(&self) -> bool {
        matches!(self.shared.lock().module, ModuleState::Quarantined { .. })
    }

    pub fn quarantine_reason(&self) -> Option<String> {
        match &self.shared.lock().module {
            ModuleState::Quarantined { reason } => Some(reason.clone()),
            ModuleState::None | ModuleState::Running(_) => None,
        }
    }

    /// Asks `output_id`'s instance to draw `request`, replacing any request
    /// of that output it has not reached yet. Never waits.
    pub fn request(&self, output_id: u32, request: ModuleTickRequest) {
        let mut state = self.shared.lock();
        let ModuleState::Running(module) = &mut state.module else {
            return;
        };
        if module.pending.insert(output_id, request).is_none() {
            module.order.push_back(output_id);
        }
        self.shared.work.notify_one();
    }

    /// The newest tick `output_id`'s instance finished, with the input it
    /// was drawn for; none once the module is quarantined, on any output.
    /// Never waits.
    pub fn latest(&self, output_id: u32) -> Option<FinishedTick> {
        match &self.shared.lock().module {
            ModuleState::Running(module) => module.results.get(&output_id).cloned(),
            ModuleState::None | ModuleState::Quarantined { .. } => None,
        }
    }

    /// Blocks until idle; for tests and shutdown only, never call on the drawing thread.
    pub fn wait_idle(&self) {
        let mut state = self.shared.lock();
        while state.busy || state.runnable() {
            state = self
                .shared
                .idle
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for ThemeModuleRunner {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.shared.work.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_worker(shared: &Shared) {
    let mut state = shared.lock();
    loop {
        while !state.shutdown && !state.runnable() {
            state.busy = false;
            shared.idle.notify_all();
            state = shared.work.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.shutdown {
            state.busy = false;
            shared.idle.notify_all();
            return;
        }
        let generation = state.generation;
        let ModuleState::Running(module) = &mut state.module else {
            continue;
        };
        let Some(output_id) = module.order.pop_front() else {
            continue;
        };
        let Some(mut request) = module.pending.remove(&output_id) else {
            continue;
        };
        let factory = module.factory.clone();
        let instance = module.instances.remove(&output_id);
        state.busy = true;
        #[cfg(test)]
        let hooks = state.hooks.clone();
        drop(state);
        #[cfg(test)]
        if let Some(before_tick) = &hooks.before_tick {
            before_tick();
        }

        // Runs WASM start function here on the worker thread, never on the drawing thread.
        let outcome = match instance {
            Some(instance) => Ok(instance),
            None => factory
                .instantiate()
                .map(|sandbox| OutputModule {
                    sandbox,
                    last_time_ms: None,
                    ticks: 0,
                    #[cfg(test)]
                    freed: hooks.instance_freed.clone(),
                })
                .map_err(|error| format!("the theme module cannot start: {error:#}")),
        };
        let ran = outcome.map(|mut instance| {
            let now = request.input.time_ms;
            request.input.dt_ms = instance
                .last_time_ms
                .map_or(0.0, |last| (now - last).max(0.0) as f32);
            instance.last_time_ms = Some(now);
            request.input.frame_seq = instance.ticks;
            instance.ticks = instance.ticks.wrapping_add(1);
            let result = instance.sandbox.tick(&request.input, &request.protected);
            (instance, result)
        });

        state = shared.lock();
        if state.generation != generation || !matches!(state.module, ModuleState::Running(_)) {
            // Installed anew meanwhile: the tick, and the instance it ran
            // on, belong to a module no longer installed, and are freed with
            // the lock released.
            drop(state);
            drop(ran);
            state = shared.lock();
            continue;
        }
        let ModuleState::Running(module) = &mut state.module else {
            continue;
        };
        let stopped = match ran {
            Ok((instance, result)) if result.quarantined => {
                let reason = match instance.sandbox.status() {
                    super::SandboxStatus::Quarantined { reason } => reason.clone(),
                    super::SandboxStatus::Ready => "the theme module stopped".to_owned(),
                };
                Some((reason, Some(instance)))
            }
            Ok((instance, result)) => {
                module.instances.insert(output_id, instance);
                module.results.insert(
                    output_id,
                    FinishedTick {
                        input: request.input,
                        result,
                    },
                );
                None
            }
            Err(reason) => Some((reason, None)),
        };
        if let Some((reason, trapped)) = stopped {
            let waker = state.waker.clone();
            let stopped_module =
                std::mem::replace(&mut state.module, ModuleState::Quarantined { reason });
            // Free instances and wake owner unlocked; keep busy=true until waker returns so
            // wait_idle waits for it.
            drop(state);
            drop(trapped);
            drop(stopped_module);
            if let Some(waker) = waker {
                waker();
            }
            state = shared.lock();
        }
    }
}
