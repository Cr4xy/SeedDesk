//! Fuel- and memory-bounded WebAssembly sandbox for Theme Bundles 2.0.
//!
//! Runs untrusted theme `.wasm` modules inside a `wasmi 1.1.0` interpreter with
//! deterministic per-frame fuel caps, strict linear memory and table limits,
//! zero host I/O (only `"seeddesk_theme_v1"` read-only queries and visual-only
//! emitters), automatic quarantine on trap or fuel exhaustion, exclusive-plane
//! lockdown, unbreakable accessibility overrides, and anti-UI-spoofing bounds
//! enforcement.
//!
//! A module exporting `tick` runs once per output ([`runner`]); one exporting
//! `world_step` and `world_render_output` is a single world shared by every
//! output ([`world_vm`]). Both may draw lit triangle meshes of their own
//! ([`mesh3d_buffers`]). A world may also bend windows ([`lattice`]), draw
//! vector paths ([`vector_paths`]) and hand its materials float data
//! ([`data_textures`]).

pub mod anti_spoof;
pub mod chrome_slots;
pub mod data_textures;
pub mod events;
pub mod host_api;
pub mod lattice;
pub mod mesh3d_buffers;
pub mod runner;
pub mod synth;
pub mod text_decor;
pub mod vector_paths;
pub mod world_vm;

#[cfg(test)]
mod chrome_slots_tests;
#[cfg(test)]
mod compiled_module_tests;
#[cfg(test)]
mod letterpress_pilot_tests;
#[cfg(test)]
mod mesh3d_buffers_tests;
#[cfg(test)]
mod phase3_hooks_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod world_vm_tests;

use anyhow::Context;
use seeddesk_scene::ResourceId;

pub use anti_spoof::{
    sanitize_decorations, HostProtectedZone, HostProtectedZones, ProtectedZoneKind,
    SandboxPlanePolicy, SanitizeStats,
};
pub use chrome_slots::{
    ChromeSlot, ChromeSlotKind, CHROME_SLOT_INFO_BYTES, MAX_CHROME_SLOTS, MAX_CHROME_SLOT_CLIPS,
    MAX_CHROME_SLOT_CONTROLS,
};
pub use data_textures::{
    world_data_texture_resource_id, DataTextureSlots, DynamicTextureData, DATA_TEXTURE_TEXEL_BYTES,
    MAX_DATA_TEXTURE_SLOTS, WORLD_DATA_TEXTURE_RESOURCE_TAG,
};
pub use events::{
    EventDeliveryMode, EventModes, WorldEvent, WorldEventQueue, MAX_HELD_BUTTONS, MAX_QUEUED_EVENTS,
};
pub use host_api::{
    measured_quality_cost, AnonymizedWindowRect, DecorationLayer, EmittedDecoration,
    MaterialPassTraits, SandboxFrameInput, SandboxMaterial, COST_SCORE_PER_FILL,
    DEFAULT_FRAME_FUEL, HOST_ERR_BAD_MEMORY, HOST_ERR_BUDGET_EXCEEDED, HOST_ERR_FORBIDDEN,
    HOST_ERR_INVALID_INPUT, HOST_ERR_OUT_OF_RANGE, HOST_ERR_WRONG_PHASE, HOST_MODULE_NAME,
    MAX_FRAME_FUEL, MAX_SANDBOX_MATERIAL_PASSES, MAX_SANDBOX_NODES, MAX_SANDBOX_WINDOWS,
    MAX_TEXT_ASSET_READ_BYTES, SANDBOX_FRAME_FILL_OUTPUTS, SANDBOX_NODE_ID_BASE,
    SANDBOX_WINDOW_RECT_BYTES, THEME_WASM_ABI_VERSION,
};

pub use lattice::{
    EvaluatedWindowLattice, WindowLatticeMode, WindowLatticeOutcome, WindowLatticeRequest,
    MAX_FRAME_WINDOW_LATTICE_FUEL, MAX_WINDOW_LATTICE_DISPLACEMENT, MAX_WINDOW_LATTICE_EXTENT,
    MAX_WINDOW_LATTICE_FUEL, MAX_WINDOW_LATTICE_SIDE, MAX_WINDOW_LATTICE_TARGET,
    MIN_WINDOW_LATTICE_SIDE, WINDOW_LATTICE_EXPORT, WINDOW_LATTICE_SHADE, WINDOW_LATTICE_SMOOTH,
};
pub use mesh3d_buffers::{
    MAX_SANDBOX_MESH3D_COLORS, MAX_SANDBOX_MESH3D_COORDINATE, MAX_SANDBOX_MESH3D_INDICES_PER_FRAME,
    MAX_SANDBOX_MESH3D_INDICES_PER_NODE, MAX_SANDBOX_MESH3D_LIGHTS,
    MAX_SANDBOX_MESH3D_LIGHT_INTENSITY, MAX_SANDBOX_MESH3D_VERTICES_PER_FRAME,
    MAX_SANDBOX_MESH3D_VERTICES_PER_NODE, MESH3D_CULL_BACK_FACES, MESH3D_LIGHT_DIRECTIONAL,
    MESH3D_LIGHT_POINT, SANDBOX_MESH3D_DESCRIPTOR_BYTES, SANDBOX_MESH3D_INDEX_BYTES,
    SANDBOX_MESH3D_LIGHT_BYTES, SANDBOX_MESH3D_VERTEX_BYTES,
};
pub use runner::{FinishedTick, ModuleTickRequest, ThemeModuleRunner, THEME_MODULE_THREAD_NAME};
pub use synth::{
    EmittedSynthVoice, SynthAnswer, SynthWaveform, MAX_QUEUED_AUDIO_COMMANDS,
    MAX_SYNTH_VOICES_PER_STEP,
};
pub use text_decor::{
    default_background_font_id, ensure_background_glyph_in_atlas, rasterize_background_glyph,
    rasterize_background_text_glyphs, rasterize_evaluated_background_glyphs,
    MeasuredBackgroundText, RasterizedBackgroundGlyph, ShapedBackgroundText, TextDecorError,
    MAX_NEW_BG_GLYPHS_PER_FRAME, MAX_SANDBOX_BG_TEXT_CHARS_PER_FRAME,
    MAX_SANDBOX_BG_TEXT_NODES_PER_FRAME, MAX_SANDBOX_TEXT_FONT_PX, MAX_SANDBOX_TEXT_LINE_BYTES,
    MAX_TEXT_MEASURE_BYTES, MIN_SANDBOX_TEXT_FONT_PX,
};
pub use vector_paths::{
    EmittedVectorPath, MAX_SANDBOX_MITER_LIMIT, MAX_SANDBOX_STROKE_WIDTH,
    MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
    MAX_SANDBOX_VECTOR_PATH_COMMANDS, SANDBOX_VECTOR_COMMAND_BYTES, SANDBOX_VECTOR_SURFACE_MARGIN,
    VECTOR_PATH_CAP_SHIFT, VECTOR_PATH_EVEN_ODD, VECTOR_PATH_FILL, VECTOR_PATH_JOIN_SHIFT,
    VECTOR_PATH_STROKE,
};
pub use world_vm::{
    OutputSnapshot, WorldActivationPolicy, WorldPolicy, WorldRenderRequest, WorldVmCalls,
    WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_NEXT_WAKE_MS, WORLD_VM_THREAD_NAME,
};

use host_api::SandboxHostState;

pub const MEMORY_LIMIT_BYTES: usize =
    seeddesk_appearance::appearance::theme::bundle::MAX_WASM_MEMORY_BYTES as usize;

const MIN_MEMORY_LIMIT_BYTES: usize =
    seeddesk_appearance::appearance::theme::bundle::WASM_PAGE_BYTES as usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Finished { fuel_left: u64 },
    OutOfFuel,
}

struct Limits(wasmi::StoreLimits);

/// Instantiates a binary WebAssembly module with no imports and runs its
/// exported `run` function with at most `fuel` units of fuel.
pub fn run_fuel_bounded_noop(wasm_bytes: &[u8], fuel: u64) -> anyhow::Result<Outcome> {
    let mut config = wasmi::Config::default();
    config.consume_fuel(true);
    let engine = wasmi::Engine::new(&config);
    let module = wasmi::Module::new(&engine, wasm_bytes)
        .context("the theme module is not valid WebAssembly")?;
    let limits = wasmi::StoreLimitsBuilder::new()
        .memory_size(MEMORY_LIMIT_BYTES)
        .instances(1)
        .memories(1)
        .build();
    let mut store = wasmi::Store::new(&engine, Limits(limits));
    store.limiter(|limits: &mut Limits| &mut limits.0);
    store
        .set_fuel(fuel)
        .context("the sandbox cannot meter fuel")?;
    let instance = wasmi::Linker::<Limits>::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .context("the theme module cannot be instantiated")?;
    let run = instance
        .get_typed_func::<(), ()>(&store, "run")
        .context("the theme module exports no `run` function")?;
    match run.call(&mut store, ()) {
        Ok(()) => Ok(Outcome::Finished {
            fuel_left: store.get_fuel().context("the sandbox cannot meter fuel")?,
        }),
        Err(error) if error.as_trap_code() == Some(wasmi::TrapCode::OutOfFuel) => {
            Ok(Outcome::OutOfFuel)
        }
        Err(error) => Err(error).context("the theme module trapped"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThemeSandboxConfig {
    /// Fuel budget refilled before each `tick` or `dispatch_event` call
    /// (clamped to `1..=MAX_FRAME_FUEL`).
    pub max_fuel_per_frame: u64,
    /// Linear memory ceiling in bytes (clamped to `65_536..=MEMORY_LIMIT_BYTES`).
    pub max_memory_bytes: usize,
    pub allowed_layers: Vec<DecorationLayer>,
    /// The materials `emit_material_pass` may draw, each with the one
    /// simulation it may step and its declared and measured cost. Any
    /// other shader is refused, so an empty list allows none.
    pub allowed_materials: Vec<SandboxMaterial>,
    /// The pictures `emit_image_asset` may draw. Any other resource is
    /// refused, so an empty list allows none.
    pub allowed_resource_ids: Vec<ResourceId>,
}

impl Default for ThemeSandboxConfig {
    fn default() -> Self {
        Self {
            max_fuel_per_frame: DEFAULT_FRAME_FUEL,
            max_memory_bytes: MEMORY_LIMIT_BYTES,
            allowed_layers: DecorationLayer::ALL.to_vec(),
            allowed_materials: Vec::new(),
            allowed_resource_ids: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxStatus {
    Ready,
    /// Permanently halted after fuel exhaustion or a WebAssembly trap.
    Quarantined {
        reason: String,
    },
}

#[derive(Clone, Debug)]
pub struct SandboxTickResult {
    pub decorations: Vec<EmittedDecoration>,
    pub fuel_used: u64,
    pub fuel_remaining: u64,
    pub stats: SanitizeStats,
    pub quarantined: bool,
}

type OnEventParams = (i32, f32, f32, f32, f32);

type OnEventFunc = wasmi::TypedFunc<OnEventParams, ()>;

/// A validated Theme Bundle 2.0 WebAssembly module, ready to start as many
/// independent [`ThemeSandbox`] instances as there are outputs to draw.
#[derive(Clone)]
pub struct ThemeSandboxFactory {
    engine: wasmi::Engine,
    module: wasmi::Module,
    config: ThemeSandboxConfig,
}

impl std::fmt::Debug for ThemeSandboxFactory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ThemeSandboxFactory")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl ThemeSandboxFactory {
    /// Validates a binary WebAssembly theme module and its
    /// `"seeddesk_theme_v1"`-only imports, clamping `config` to the
    /// sandbox's limits. Nothing runs until [`Self::instantiate`].
    pub fn new(wasm_bytes: &[u8], mut config: ThemeSandboxConfig) -> anyhow::Result<Self> {
        config.max_fuel_per_frame = config.max_fuel_per_frame.clamp(1, MAX_FRAME_FUEL);
        config.max_memory_bytes = config
            .max_memory_bytes
            .clamp(MIN_MEMORY_LIMIT_BYTES, MEMORY_LIMIT_BYTES);

        let mut wasmi_config = wasmi::Config::default();
        wasmi_config.consume_fuel(true);
        // Translated here, on the thread that prepares a theme. Translated as it is first called,
        // a function would charge that to the frame it runs in.
        wasmi_config.compilation_mode(wasmi::CompilationMode::Eager);
        let engine = wasmi::Engine::new(&wasmi_config);
        let module = wasmi::Module::new(&engine, wasm_bytes)
            .context("the theme module is not valid WebAssembly")?;

        for import in module.imports() {
            if import.module() != HOST_MODULE_NAME {
                anyhow::bail!(
                    "the theme module requested a disallowed import `{}::{}`; only `{HOST_MODULE_NAME}` is permitted",
                    import.module(),
                    import.name()
                );
            }
        }
        Ok(Self {
            engine,
            module,
            config,
        })
    }

    pub fn config(&self) -> &ThemeSandboxConfig {
        &self.config
    }

    /// A store within the sandbox's limits, holding one frame's fuel, and a
    /// linker offering what every theme module may import.
    fn prepare_store(
        &self,
    ) -> anyhow::Result<(
        wasmi::Store<SandboxHostState>,
        wasmi::Linker<SandboxHostState>,
    )> {
        let config = &self.config;
        let limits = wasmi::StoreLimitsBuilder::new()
            .memory_size(config.max_memory_bytes)
            .instances(1)
            .memories(1)
            .tables(4)
            .table_elements(4096)
            .build();

        let host_state = SandboxHostState::new(
            limits,
            config.allowed_layers.clone(),
            config.allowed_materials.clone(),
            config.allowed_resource_ids.clone(),
        );

        let mut store = wasmi::Store::new(&self.engine, host_state);
        store.limiter(|state: &mut SandboxHostState| state.limits_mut());
        store
            .set_fuel(config.max_fuel_per_frame)
            .context("the sandbox cannot meter fuel")?;

        let mut linker = wasmi::Linker::<SandboxHostState>::new(&self.engine);
        host_api::register_host_functions(&mut linker)?;
        Ok((store, linker))
    }

    /// Starts a fresh instance with its own memory and state, running the
    /// module's start function under one frame's fuel.
    pub fn instantiate(&self) -> anyhow::Result<ThemeSandbox> {
        let (mut store, linker) = self.prepare_store()?;

        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .context("the theme module cannot be instantiated")?;

        let tick_fn = instance
            .get_typed_func::<(), ()>(&store, "tick")
            .context("the theme module exports no `tick: () -> ()` function")?;

        let on_event_fn = if instance.get_export(&store, "on_event").is_some() {
            Some(
                instance
                    .get_typed_func::<OnEventParams, ()>(&store, "on_event")
                    .context(
                        "the theme module's `on_event` export does not match `(i32, f32, f32, f32, f32) -> ()`",
                    )?,
            )
        } else {
            None
        };

        Ok(ThemeSandbox {
            store,
            tick_fn,
            on_event_fn,
            factory: self.clone(),
            status: SandboxStatus::Ready,
        })
    }
}

/// Why a module that ran on `budget` fuel stopped with `error`.
fn stop_reason(error: &wasmi::Error, budget: u64) -> String {
    if error.as_trap_code() == Some(wasmi::TrapCode::OutOfFuel) {
        format!("theme module exceeded per-frame fuel limit ({budget})")
    } else {
        format!("theme module trapped: {error}")
    }
}

pub struct ThemeSandbox {
    store: wasmi::Store<SandboxHostState>,
    tick_fn: wasmi::TypedFunc<(), ()>,
    on_event_fn: Option<OnEventFunc>,
    factory: ThemeSandboxFactory,
    status: SandboxStatus,
}

impl ThemeSandbox {
    pub fn new(wasm_bytes: &[u8], config: ThemeSandboxConfig) -> anyhow::Result<Self> {
        ThemeSandboxFactory::new(wasm_bytes, config)?.instantiate()
    }

    pub fn status(&self) -> &SandboxStatus {
        &self.status
    }

    pub fn config(&self) -> &ThemeSandboxConfig {
        &self.factory.config
    }

    /// Executes one theme frame via the module's exported `tick()` function,
    /// enforcing exclusive-plane lockdown, accessibility overrides, fuel
    /// limits, trap quarantine, and anti-UI-spoofing sanitization.
    pub fn tick(
        &mut self,
        input: &SandboxFrameInput,
        protected: &HostProtectedZones,
    ) -> SandboxTickResult {
        if let Some(short_circuit) = self.preflight_guard(input) {
            return short_circuit;
        }
        let tick_fn = self.tick_fn;
        self.run_guarded(input, protected, |store| tick_fn.call(store, ()))
    }

    /// Dispatches an interaction event via the module's optional `on_event`
    /// export under the exact same fuel, quarantine, exclusive-plane,
    /// accessibility, and anti-UI-spoofing rules as [`Self::tick`].
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_event(
        &mut self,
        kind: i32,
        x: f32,
        y: f32,
        p0: f32,
        p1: f32,
        input: &SandboxFrameInput,
        protected: &HostProtectedZones,
    ) -> SandboxTickResult {
        if let Some(short_circuit) = self.preflight_guard(input) {
            return short_circuit;
        }
        let Some(on_event_fn) = self.on_event_fn else {
            return SandboxTickResult {
                decorations: Vec::new(),
                fuel_used: 0,
                fuel_remaining: self.factory.config.max_fuel_per_frame,
                stats: SanitizeStats::default(),
                quarantined: false,
            };
        };
        let sx = if x.is_finite() { x } else { 0.0 };
        let sy = if y.is_finite() { y } else { 0.0 };
        let sp0 = if p0.is_finite() { p0 } else { 0.0 };
        let sp1 = if p1.is_finite() { p1 } else { 0.0 };
        self.run_guarded(input, protected, |store| {
            on_event_fn.call(store, (kind, sx, sy, sp0, sp1))
        })
    }

    fn preflight_guard(&self, input: &SandboxFrameInput) -> Option<SandboxTickResult> {
        if matches!(self.status, SandboxStatus::Quarantined { .. }) {
            return Some(SandboxTickResult {
                decorations: Vec::new(),
                fuel_used: 0,
                fuel_remaining: 0,
                stats: SanitizeStats::default(),
                quarantined: true,
            });
        }
        if input.plane_policy == SandboxPlanePolicy::ExclusiveLock {
            return Some(SandboxTickResult {
                decorations: Vec::new(),
                fuel_used: 0,
                fuel_remaining: self.factory.config.max_fuel_per_frame,
                stats: SanitizeStats {
                    suppressed_by_exclusive_plane: true,
                    ..SanitizeStats::default()
                },
                quarantined: false,
            });
        }
        if input.accessibility.high_contrast {
            return Some(SandboxTickResult {
                decorations: Vec::new(),
                fuel_used: 0,
                fuel_remaining: self.factory.config.max_fuel_per_frame,
                stats: SanitizeStats {
                    suppressed_by_accessibility: 1,
                    ..SanitizeStats::default()
                },
                quarantined: false,
            });
        }
        None
    }

    fn run_guarded<F>(
        &mut self,
        input: &SandboxFrameInput,
        protected: &HostProtectedZones,
        invoke: F,
    ) -> SandboxTickResult
    where
        F: FnOnce(&mut wasmi::Store<SandboxHostState>) -> Result<(), wasmi::Error>,
    {
        let budget = self.factory.config.max_fuel_per_frame;
        if let Err(error) = self.store.set_fuel(budget) {
            self.status = SandboxStatus::Quarantined {
                reason: format!("failed to meter sandbox fuel: {error}"),
            };
            return SandboxTickResult {
                decorations: Vec::new(),
                fuel_used: 0,
                fuel_remaining: 0,
                stats: SanitizeStats::default(),
                quarantined: true,
            };
        }

        self.store.data_mut().begin_frame(input.clone());
        let outcome = invoke(&mut self.store);
        let emitted = self.store.data_mut().finish_frame();

        let fuel_remaining = self.store.get_fuel().unwrap_or(0);
        let fuel_used = budget.saturating_sub(fuel_remaining);

        match outcome {
            Ok(()) => {
                let (decorations, stats) = sanitize_decorations(
                    emitted,
                    &self.factory.config.allowed_layers,
                    protected,
                    input.accessibility,
                    input.plane_policy,
                    input.viewport_size,
                );
                SandboxTickResult {
                    decorations,
                    fuel_used,
                    fuel_remaining,
                    stats,
                    quarantined: false,
                }
            }
            Err(error) => {
                self.status = SandboxStatus::Quarantined {
                    reason: stop_reason(&error, budget),
                };
                // Discard any partial output emitted before the trap or timeout.
                drop(emitted);
                SandboxTickResult {
                    decorations: Vec::new(),
                    fuel_used,
                    fuel_remaining,
                    stats: SanitizeStats::default(),
                    quarantined: true,
                }
            }
        }
    }
}
