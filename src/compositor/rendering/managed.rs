//! Selected source-aware SDR composition. The scoped context describes the
//! domain of native draws; texture owners carry their domain and payload lease.
//! A scope never changes Wayland buffer, release or presentation ownership.
use super::color_encoding::{DestinationEncoder, EncodedAlpha, EncodingPreparation, SourceDecoder};
use super::linear::{
    Budget, Charge, LinearPipeline, LinearPreparation, RendererLifetime, WorkingRole,
    WorkingTexture,
};
use super::*;
use seeddesk_core::color::{
    AlphaMode, SdrImageDescription, SdrPrimaries, SdrTransfer, SourceToWorking,
};
use smithay::backend::renderer::{
    element::surface::WaylandSurfaceTexture,
    gles::{GlesError, GlesFrame},
    Texture,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

#[derive(Debug)]
pub(in crate::compositor) struct FrameUnavailable(String);
impl std::fmt::Display for FrameUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "source-aware frame unavailable: {}", self.0)
    }
}
impl std::error::Error for FrameUnavailable {}
pub(in crate::compositor) fn unavailable(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow::Error::new(FrameUnavailable(error.to_string()))
}
pub(in crate::compositor) fn retained_payload() -> usize {
    process_budget().retained.get()
}

trait ResourceResult<T> {
    fn resource(self) -> Result<T>;
}
impl<T, E: std::fmt::Display> ResourceResult<T> for std::result::Result<T, E> {
    fn resource(self) -> Result<T> {
        self.map_err(|error| anyhow!("{error}"))
    }
}

// Thread-local accounting for retained composition/upload/LUT payloads; excludes Smithay native
// imports (including SHM uploads), foreign client storage, 4-slot KMS swapchains, and
// driver/program/FBO overhead.
thread_local! {
    static PROCESS_BUDGET: RefCell<Weak<Budget>> = const { RefCell::new(Weak::new()) };
    static CURRENT: RefCell<Option<Rc<ManagedContext>>> = const { RefCell::new(None) };
    // Native renderer owners all live on the broker's compositor thread. This
    // latch outlives every device/cache, including a period with zero devices.
    static SOURCE_MANAGEMENT_REQUIRED: Cell<bool> = const { Cell::new(false) };
}
pub(in crate::compositor) fn require_future_renderers() {
    SOURCE_MANAGEMENT_REQUIRED.with(|required| required.set(true));
}
pub(in crate::compositor) fn process_budget() -> Rc<Budget> {
    PROCESS_BUDGET.with(|slot| {
        if let Some(budget) = slot.borrow().upgrade() {
            return budget;
        }
        let budget = Budget::unlimited();
        *slot.borrow_mut() = Rc::downgrade(&budget);
        budget
    })
}
pub(in crate::compositor) fn active() -> bool {
    CURRENT.with(|v| v.borrow().is_some())
}
/// Remember assembly failures until this scene has either rendered or failed.
/// Legacy direct fallbacks keep their existing behavior before publication.
pub(in crate::compositor) fn content_failed(error: impl std::fmt::Display) {
    if let Some(context) = current() {
        *context.failure.borrow_mut() = Some(error.to_string());
    }
}
pub(in crate::compositor) fn check_content() -> Result<()> {
    if let Some(context) = current() {
        if let Some(error) = context.failure.borrow().as_ref() {
            return Err(unavailable(error));
        }
    }
    Ok(())
}
pub(in crate::compositor) fn current() -> Option<Rc<ManagedContext>> {
    CURRENT.with(|v| v.borrow().clone())
}

pub(in crate::compositor) struct ManagedScope(Option<Rc<ManagedContext>>);
impl Drop for ManagedScope {
    fn drop(&mut self) {
        CURRENT.with(|v| *v.borrow_mut() = self.0.take());
    }
}

/// This owner is dropped with the raster cache before the native renderer.
/// Retained scenes can keep context resources but never prolong live ownership.
pub(in crate::compositor) struct ManagedRenderer {
    context: Option<Rc<ManagedContext>>,
    defaults: Vec<(String, scene::OutputGrid, PreparedColorOutput)>,
    required: bool,
    enabled: bool,
    epoch: Option<Uuid>,
}
impl Default for ManagedRenderer {
    fn default() -> Self {
        Self {
            context: None,
            defaults: Vec::new(),
            required: SOURCE_MANAGEMENT_REQUIRED.with(Cell::get),
            enabled: false,
            epoch: None,
        }
    }
}
impl std::fmt::Debug for ManagedRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedRenderer")
            .field("ready", &self.context.is_some())
            .field("required", &self.required)
            .finish()
    }
}
impl Drop for ManagedRenderer {
    fn drop(&mut self) {
        if let Some(context) = &self.context {
            context.owner.retire();
        }
    }
}
impl ManagedRenderer {
    pub(in crate::compositor) fn prepare(&mut self, renderer: &mut GlesRenderer) -> Result<()> {
        if let Some(context) = &self.context {
            context.pipeline.check_renderer(renderer).resource()?;
            return Ok(());
        }
        let budget = process_budget();
        let owner = RendererLifetime::new(renderer);
        let mut preparation = LinearPreparation::with_budget(budget.clone());
        let pipeline = preparation.prepare_for(renderer, &owner).resource()?;
        let mut encoding = EncodingPreparation::with_budget(budget.clone());
        let srgb = srgb_description();
        let srgb_stage = SourceToWorking::new(&srgb).resource()?;
        let decoder = encoding
            .prepare_source(renderer, &owner, &srgb_stage)
            .resource()?;
        let public_encoder = encoding
            .prepare_public_encoder(renderer, &owner)
            .resource()?;
        self.context = Some(Rc::new(ManagedContext {
            owner,
            pipeline,
            budget,
            encoding: RefCell::new(encoding),
            decoders: RefCell::new(vec![(srgb, decoder)]),
            public_encoder,
            domain: Uuid::new_v4(),
            scratch: RefCell::new(Vec::new()),
            scratch_sizes: RefCell::new(Vec::new()),
            transient_workloads: Cell::new(0),
            shell: RefCell::new(Vec::new()),
            shell_sizes: RefCell::new(Vec::new()),
            sources: RefCell::new(Vec::new()),
            default_scenes: RefCell::new(Vec::new()),
            output_scenes: RefCell::new(Vec::new()),
            solids: RefCell::new(Vec::new()),
            histories: RefCell::new(Vec::new()),
            serial: RefCell::new(CommitCounter::default()),
            failure: RefCell::new(None),
        }));
        Ok(())
    }
    pub(in crate::compositor) fn domain(&self) -> Option<Uuid> {
        self.enabled.then_some(self.epoch).flatten()
    }
    pub(in crate::compositor) fn prepare_grid(
        &mut self,
        renderer: &mut GlesRenderer,
        grid: scene::OutputGrid,
        name: &str,
    ) -> Result<()> {
        if self
            .defaults
            .iter()
            .any(|(n, g, _)| n == name && *g == grid)
        {
            return Ok(());
        }
        let context = self
            .context
            .as_ref()
            .context("source-aware renderer is unavailable")?;
        let stage = seeddesk_core::color::WorkingToDestination::new(
            &srgb_description(),
            seeddesk_core::color::SdrGamutMap::Perceptual,
        )?;
        let prepared = context.prepare_output(renderer, &stage, None, grid, name)?;
        self.defaults.retain(|(n, _, _)| n != name);
        self.defaults
            .push((name.to_owned(), grid, prepared.clone()));
        let mut defaults = context.default_scenes.borrow_mut();
        defaults.retain(|(_, s)| s.strong_count() > 0);
        defaults.push((grid, Rc::downgrade(&prepared.scene)));
        Ok(())
    }
    pub(in crate::compositor) fn prepare_workload(
        &mut self,
        renderer: &mut GlesRenderer,
        grid: scene::OutputGrid,
        scene: &GpuScene,
    ) -> Result<()> {
        self.prepare_workload_counted(renderer, grid, scene, 1)
    }
    pub(in crate::compositor) fn prepare_workload_counted(
        &mut self,
        renderer: &mut GlesRenderer,
        grid: scene::OutputGrid,
        scene: &GpuScene,
        outputs: usize,
    ) -> Result<()> {
        let effect = scene.effect.is_some();
        let blur = scene
            .background
            .iter()
            .chain(&scene.scene)
            .chain(&scene.capture)
            .any(|p| matches!(p, ScenePrimitive::Backdrop(_)))
            || !scene.scene_backdrops.is_empty()
            || !scene.capture_backdrops.is_empty();
        let retained_blurs = scene
            .scene_backdrops
            .len()
            .max(scene.capture_backdrops.len())
            + scene
                .background
                .iter()
                .chain(&scene.scene)
                .chain(&scene.capture)
                .filter(|p| matches!(p, ScenePrimitive::Backdrop(_)))
                .count();
        // Equal-sized outputs share transient targets but every retained blur
        // keeps a unique lease. Include candidate/rollback scenes still alive.
        let context = self
            .context
            .as_ref()
            .context("source-aware renderer is unavailable")?;
        let size: SmithaySize<i32, BufferCoord> = (grid.device_width, grid.device_height).into();
        let mut scenes = Vec::new();
        for (_, scene) in context.default_scenes.borrow().iter() {
            if let Some(scene) = scene.upgrade() {
                if scene.borrow().texture.size() == size && !scenes.contains(&Rc::as_ptr(&scene)) {
                    scenes.push(Rc::as_ptr(&scene));
                }
            }
        }
        let count = retained_blurs * scenes.len().max(outputs).max(1)
            + if effect {
                3
            } else if blur {
                2
            } else {
                0
            };
        let context = self
            .context
            .as_ref()
            .context("source-aware renderer is unavailable")?;
        let size: SmithaySize<i32, BufferCoord> = (grid.device_width, grid.device_height).into();
        let mut scratch = context.scratch.borrow_mut();
        let mut count_existing = scratch.iter().filter(|s| s.size() == size).count();
        let previous = scratch.len();
        let result = (|| {
            while count_existing < count {
                scratch.push(
                    context
                        .pipeline
                        .allocate(renderer, size, WorkingRole::Effect)
                        .resource()?,
                );
                count_existing += 1;
            }
            Ok(())
        })();
        if result.is_err() {
            scratch.truncate(previous);
        } else {
            let mut sizes = context.scratch_sizes.borrow_mut();
            sizes.retain(|(s, _)| *s != size);
            sizes.push((size, count));
            if context.transient_workloads.get() == 0 {
                prune_targets(&mut scratch, &[(size, count)], Some(size));
            }
        }
        result
    }
    /// Capture grids are transient: scratch targets for off-grid capture regions must release their
    /// leases after readback or failure rather than retaining every past region size.
    pub(in crate::compositor) fn transient_workload(&self) -> TransientWorkload {
        if let Some(context) = &self.context {
            context
                .transient_workloads
                .set(context.transient_workloads.get() + 1);
        }
        TransientWorkload {
            context: self.context.clone(),
            scratch: self.context.as_ref().map_or_else(Vec::new, |c| {
                c.scratch
                    .borrow()
                    .iter()
                    .map(|t| t.native().tex_id())
                    .collect()
            }),
            scratch_sizes: self
                .context
                .as_ref()
                .map_or_else(Vec::new, |c| c.scratch_sizes.borrow().clone()),
        }
    }
    pub(super) fn checkpoint(&self) -> ManagedCheckpoint {
        ManagedCheckpoint {
            defaults: self.defaults.clone(),
            scratch: self
                .context
                .as_ref()
                .map_or_else(Vec::new, |c| c.scratch.borrow().clone()),
            scratch_sizes: self
                .context
                .as_ref()
                .map_or_else(Vec::new, |c| c.scratch_sizes.borrow().clone()),
            shell: self
                .context
                .as_ref()
                .map_or_else(Vec::new, |c| c.shell.borrow().clone()),
            shell_sizes: self
                .context
                .as_ref()
                .map_or_else(Vec::new, |c| c.shell_sizes.borrow().clone()),
        }
    }
    pub(super) fn rollback(&mut self, checkpoint: ManagedCheckpoint) {
        self.defaults = checkpoint.defaults;
        if let Some(context) = &self.context {
            *context.scratch.borrow_mut() = checkpoint.scratch;
            *context.scratch_sizes.borrow_mut() = checkpoint.scratch_sizes;
            *context.shell.borrow_mut() = checkpoint.shell;
            *context.shell_sizes.borrow_mut() = checkpoint.shell_sizes;
        }
    }
    pub(super) fn prepare_shell(
        &mut self,
        renderer: &mut GlesRenderer,
        sizes: &[(SmithaySize<i32, BufferCoord>, usize)],
    ) -> Result<()> {
        let context = self
            .context
            .as_ref()
            .context("source-aware renderer unavailable")?;
        let mut shell = context.shell.borrow_mut();
        let previous = shell.len();
        let result = (|| {
            for (size, count) in sizes {
                while shell.iter().filter(|t| t.size() == *size).count() < *count {
                    shell.push(
                        context
                            .pipeline
                            .allocate(renderer, *size, WorkingRole::Scene)
                            .resource()?,
                    );
                }
            }
            Ok(())
        })();
        if result.is_err() {
            shell.truncate(previous);
        } else {
            *context.shell_sizes.borrow_mut() = sizes.to_vec();
        }
        result
    }
    pub(in crate::compositor) fn retain_grids(&mut self, active: &[(String, scene::OutputGrid)]) {
        self.defaults
            .retain(|(name, grid, _)| active.iter().any(|(n, g)| n == name && g == grid));
        if let Some(context) = &self.context {
            let sources = context.shell_sizes.borrow();
            let needed = |size| {
                sources.iter().any(|(s, _)| *s == size)
                    || active
                        .iter()
                        .any(|(_, g)| size == (g.device_width, g.device_height).into())
            };
            context
                .scratch_sizes
                .borrow_mut()
                .retain(|(size, _)| needed(*size));
            context.scratch.borrow_mut().retain(|t| needed(t.size()));
        }
    }
    pub(in crate::compositor) fn output_for_grid(
        &self,
        grid: scene::OutputGrid,
    ) -> Option<PreparedColorOutput> {
        self.context.as_ref()?.default_output(grid).ok()
    }
    pub(in crate::compositor) fn ready(&self) -> bool {
        self.enabled && self.context.is_some()
    }
    pub(super) fn enable(&mut self) {
        if !self.enabled {
            self.epoch = Some(Uuid::new_v4());
        }
        self.enabled = true;
    }
    pub(super) fn preparation_scope(&self, renderer: &GlesRenderer) -> Result<ManagedScope> {
        if let Some(context) = &self.context {
            context.pipeline.check_renderer(renderer).resource()?;
        }
        Ok(ManagedScope(
            CURRENT.with(|v| v.replace(self.context.clone())),
        ))
    }
    pub(in crate::compositor) fn require(&mut self) -> bool {
        require_future_renderers();
        let changed = !self.required;
        self.required = true;
        if changed {
            self.epoch = Some(Uuid::new_v4());
        }
        changed
    }
    pub(in crate::compositor) fn ready_for_grid(&self, grid: scene::OutputGrid) -> bool {
        self.ready() && self.defaults.iter().any(|(_, g, _)| *g == grid)
    }
    pub(in crate::compositor) fn enter(&self, renderer: &GlesRenderer) -> Result<ManagedScope> {
        if let Some(context) = &self.context {
            context.pipeline.check_renderer(renderer).resource()?;
        }
        ensure!(
            !self.required || self.ready(),
            "source-aware rendering is unavailable on this renderer"
        );
        if let Some(context) = &self.context {
            *context.failure.borrow_mut() = None;
            context.prune_shell();
            if context.transient_workloads.get() == 0 {
                prune_targets(
                    &mut context.scratch.borrow_mut(),
                    &context.scratch_sizes.borrow(),
                    None,
                );
            }
            context.sources.borrow_mut().retain(|entry| {
                entry.surface.is_alive()
                    && compositor::with_states(&entry.surface, |states| {
                        let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>()
                        else {
                            return false;
                        };
                        let guard = data
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.current_commit() == entry.native_commit
                            && guard
                                .buffer()
                                .is_some_and(|buffer| buffer.id() == entry.buffer)
                    })
            });
        }
        let previous = CURRENT.with(|v| v.replace(self.context.clone().filter(|_| self.enabled)));
        Ok(ManagedScope(previous))
    }
    pub(in crate::compositor) fn invalidate_content(&mut self) {
        if self.enabled {
            self.epoch = Some(Uuid::new_v4());
        }
        if let Some(context) = &self.context {
            context.sources.borrow_mut().clear();
            context.solids.borrow_mut().clear();
            context.histories.borrow_mut().clear();
            for (_, scene) in context.output_scenes.borrow().iter() {
                if let Some(scene) = scene.upgrade() {
                    scene.borrow_mut().clear = None;
                }
            }
        }
    }
}

#[must_use = "keep the capture workload guard until readback or failure"]
pub(in crate::compositor) struct TransientWorkload {
    context: Option<Rc<ManagedContext>>,
    // Store tex_ids instead of cloning WorkingTexture so standing targets aren't marked busy via
    // refcount.
    scratch: Vec<u32>,
    scratch_sizes: Vec<(SmithaySize<i32, BufferCoord>, usize)>,
}
impl Drop for TransientWorkload {
    fn drop(&mut self) {
        if let Some(context) = &self.context {
            context
                .scratch
                .borrow_mut()
                .retain(|t| self.scratch.contains(&t.native().tex_id()));
            *context.scratch_sizes.borrow_mut() = std::mem::take(&mut self.scratch_sizes);
            context
                .transient_workloads
                .set(context.transient_workloads.get() - 1);
        }
    }
}

pub(super) struct ManagedCheckpoint {
    defaults: Vec<(String, scene::OutputGrid, PreparedColorOutput)>,
    scratch: Vec<WorkingTexture>,
    scratch_sizes: Vec<(SmithaySize<i32, BufferCoord>, usize)>,
    shell: Vec<WorkingTexture>,
    shell_sizes: Vec<(SmithaySize<i32, BufferCoord>, usize)>,
}

pub(in crate::compositor) struct ManagedContext {
    pub(in crate::compositor) domain: Uuid,
    default_scenes: RefCell<Vec<(scene::OutputGrid, Weak<RefCell<ManagedScene>>)>>,
    pub(in crate::compositor) owner: RendererLifetime,
    pub(in crate::compositor) pipeline: Rc<LinearPipeline>,
    pub(in crate::compositor) budget: Rc<Budget>,
    scratch: RefCell<Vec<WorkingTexture>>,
    scratch_sizes: RefCell<Vec<(SmithaySize<i32, BufferCoord>, usize)>>,
    transient_workloads: Cell<usize>,
    shell: RefCell<Vec<WorkingTexture>>,
    shell_sizes: RefCell<Vec<(SmithaySize<i32, BufferCoord>, usize)>>,
    pub(in crate::compositor) encoding: RefCell<EncodingPreparation>,
    decoders: RefCell<Vec<(SdrImageDescription, Rc<SourceDecoder>)>>,
    pub(in crate::compositor) public_encoder: Rc<DestinationEncoder>,
    sources: RefCell<Vec<SourceEntry>>,
    output_scenes: RefCell<Vec<(String, Weak<RefCell<ManagedScene>>)>>,
    solids: RefCell<Vec<SolidEntry>>,
    histories: RefCell<Vec<(Id, Vec<ManagedCommit>)>>,
    serial: RefCell<CommitCounter>,
    failure: RefCell<Option<String>>,
}
impl std::fmt::Debug for ManagedContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedContext")
            .field("retained_payload", &self.budget.retained.get())
            .finish()
    }
}
#[derive(Clone, Debug)]
pub(in crate::compositor) enum SceneTexture {
    Encoded {
        native: GlesTexture,
        _charge: Rc<Charge>,
    },
    EffectEncoded {
        storage: WorkingTexture,
    },
    Linear {
        working: WorkingTexture,
        context: Rc<ManagedContext>,
    },
}
impl SceneTexture {
    pub(in crate::compositor) fn native(&self) -> &GlesTexture {
        match self {
            Self::Encoded { native, .. } => native,
            Self::EffectEncoded { storage } => storage.native(),
            Self::Linear { working, .. } => working.native(),
        }
    }
    pub(in crate::compositor) fn native_mut(&mut self) -> &mut GlesTexture {
        match self {
            Self::Encoded { native, .. } => native,
            Self::EffectEncoded { storage } => storage.native_mut(),
            Self::Linear { working, .. } => working.native_mut(),
        }
    }
    pub(in crate::compositor) fn size(&self) -> SmithaySize<i32, BufferCoord> {
        self.native().size()
    }
    pub(in crate::compositor) fn bytes(&self) -> usize {
        let s = self.size();
        s.w as usize
            * s.h as usize
            * if matches!(self, Self::Encoded { .. }) {
                4
            } else {
                8
            }
    }
    pub(in crate::compositor) fn matches_current_domain(&self) -> bool {
        match (self, current()) {
            (Self::Linear { context, .. }, Some(current)) => Rc::ptr_eq(context, &current),
            (Self::Encoded { .. }, None) => true,
            _ => false,
        }
    }
    #[allow(clippy::too_many_arguments)] // Preserve Smithay's native draw geometry and opacity.
    pub(in crate::compositor) fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
        opaque: &[SmithayRectangle<i32, Physical>],
        transform: Transform,
        opacity: f32,
        filter: Option<TextureFilter>,
    ) -> Result<(), GlesError> {
        match self {
            Self::Encoded { native, .. } => frame.render_texture_from_to(
                native,
                src,
                dst,
                damage,
                opaque,
                transform,
                opacity,
                None,
                &[],
            ),
            Self::EffectEncoded { storage } => frame.render_texture_from_to(
                storage.native(),
                src,
                dst,
                damage,
                opaque,
                transform,
                opacity,
                None,
                &[],
            ),
            Self::Linear { working, context } => context.pipeline.draw_working(
                working, frame, src, dst, damage, opaque, transform, opacity, filter,
            ),
        }
    }
}
/// Drop only unleased shell targets beyond the accepted preparation. Live
/// output art still holds its leases; offscreen capture temporaries do not.
pub(in crate::compositor) fn release_unused_shell_targets() {
    if let Some(context) = current() {
        context.prune_shell();
    }
}

pub(in crate::compositor) fn allocate(
    renderer: &mut GlesRenderer,
    size: SmithaySize<i32, BufferCoord>,
    role: WorkingRole,
) -> Result<SceneTexture> {
    check_content()?;
    if let Some(context) = current() {
        let kept = if matches!(role, WorkingRole::Scene) {
            context.shell.borrow_mut().iter_mut().find_map(|t| {
                (t.size() == size && t.native_mut().is_unique_reference()).then(|| t.clone())
            })
        } else {
            None
        };
        let working = match kept {
            Some(kept) => kept,
            None => context.pipeline.allocate(renderer, size, role).resource()?,
        };
        return Ok(SceneTexture::Linear { working, context });
    }
    allocate_encoded(renderer, size, SUPPORTED_CAPTURE_FORMAT)
}
pub(super) fn allocate_shell(
    renderer: &mut GlesRenderer,
    size: SmithaySize<i32, BufferCoord>,
) -> Result<SceneTexture> {
    let texture = allocate(renderer, size, WorkingRole::Scene)?;
    if let SceneTexture::Linear { working, context } = &texture {
        let mut pool = context.shell.borrow_mut();
        if !pool
            .iter()
            .any(|t| t.native().tex_id() == working.native().tex_id())
        {
            pool.push(working.clone());
        }
    }
    Ok(texture)
}
pub(super) fn scratch(
    renderer: &mut GlesRenderer,
    size: SmithaySize<i32, BufferCoord>,
) -> Result<SceneTexture> {
    check_content()?;
    if let Some(context) = current() {
        return Ok(SceneTexture::Linear {
            working: context.scratch(size)?,
            context,
        });
    }
    allocate_encoded(renderer, size, SUPPORTED_CAPTURE_FORMAT)
}
pub(in crate::compositor) fn allocate_encoded(
    renderer: &mut GlesRenderer,
    size: SmithaySize<i32, BufferCoord>,
    format: Fourcc,
) -> Result<SceneTexture> {
    ensure!(size.w > 0 && size.h > 0, "invalid encoded texture size");
    let bytes = (size.w as usize)
        .checked_mul(size.h as usize)
        .and_then(|v| v.checked_mul(4))
        .context("encoded texture size overflow")
        .resource()?;
    let charge = process_budget().charge(bytes).resource()?;
    renderer.cleanup_texture_cache().resource()?;
    let native = renderer.create_buffer(format, size).resource()?;
    Ok(SceneTexture::Encoded {
        native,
        _charge: charge,
    })
}
pub(in crate::compositor) fn upload_srgb(
    renderer: &mut GlesRenderer,
    bytes: &[u8],
    size: SmithaySize<i32, BufferCoord>,
) -> Result<SceneTexture> {
    let charge = process_budget().charge(bytes.len()).resource()?;
    let native = renderer
        .import_memory(bytes, SUPPORTED_CAPTURE_FORMAT, size, false)
        .resource()?;
    let Some(context) = current() else {
        return Ok(SceneTexture::Encoded {
            native,
            _charge: charge,
        });
    };
    let working = context
        .decode(renderer, &native, &srgb_description())
        .resource()?;
    Ok(SceneTexture::Linear { working, context })
}
/// An encoded premultiplied sRGB `source` in the frame's blend domain, or
/// `None` where the frame blends encoded colours and draws it as it is.
pub(super) fn decode_srgb_texture(
    renderer: &mut GlesRenderer,
    source: &GlesTexture,
) -> Result<Option<SceneTexture>> {
    let Some(context) = current() else {
        return Ok(None);
    };
    let working = context
        .decode(renderer, source, &srgb_description())
        .resource()?;
    Ok(Some(SceneTexture::Linear { working, context }))
}
pub(in crate::compositor) fn srgb_description() -> SdrImageDescription {
    SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24)
}

/// Shell declarations are straight encoded sRGB. A premultiplied shell raster
/// uses the same canonical decoder as clients; a run is decoded before blending.
pub(in crate::compositor) fn shell_rgba(rgba: [u8; 4]) -> [f32; 4] {
    let electrical = rgba.map(|v| f32::from(v) / 255.0);
    if !active() {
        return electrical;
    }
    shell_straight(electrical)
}
/// Converts straight encoded sRGB to the frame's blend domain, clamping NaN/out-of-range theme
/// colours to [0, 1] instead of failing so theme arithmetic cannot end the desktop.
pub(in crate::compositor) fn shell_straight(rgba: [f32; 4]) -> [f32; 4] {
    let mut rgba = rgba.map(|channel| {
        if channel.is_finite() {
            channel.clamp(0.0, 1.0)
        } else {
            0.0
        }
    });
    if active() {
        static SRGB: std::sync::OnceLock<SourceToWorking> = std::sync::OnceLock::new();
        let source = SRGB.get_or_init(|| {
            SourceToWorking::new(&srgb_description()).expect("canonical shell sRGB")
        });
        let rgb = source
            .decode_rgb([rgba[0] as f64, rgba[1] as f64, rgba[2] as f64])
            .expect("a sample within 0 and 1 decodes");
        for (v, linear) in rgba[..3].iter_mut().zip(rgb) {
            *v = linear as f32;
        }
    }
    rgba
}

/// Converts premultiplied encoded sRGB to the frame's blend domain, capping RGB above `alpha` so
/// unvalidated inputs cannot decode as more light than a sample holds (adopted answers are refused
/// via `is_premultiplied`).
pub(in crate::compositor) fn shell_premultiplied(rgba: [u8; 4]) -> [f32; 4] {
    let [red, green, blue, alpha] = rgba;
    let mut v =
        [red.min(alpha), green.min(alpha), blue.min(alpha), alpha].map(|c| f32::from(c) / 255.0);
    if active() {
        if v[3] == 0.0 {
            return [0.0; 4];
        }
        let a = v[3];
        v[..3].iter_mut().for_each(|c| *c /= a);
        v = shell_straight(v);
        v[..3].iter_mut().for_each(|c| *c *= a);
    }
    v
}

#[derive(Clone)]
struct SourceEntry {
    surface: WlSurface,
    id: Id,
    native_commit: CommitCounter,
    working_revision: u64,
    renderer_incarnation: Uuid,
    buffer: smithay::reexports::wayland_server::backend::ObjectId,
    texture_id: u32,
    description: SdrImageDescription,
    revision: u64,
    texture: std::result::Result<WorkingTexture, String>,
    retained_at: usize,
    commit: ManagedCommit,
}
struct SolidEntry {
    id: Id,
    native_commit: CommitCounter,
    revision: u64,
    commit: CommitCounter,
    decoded: [f32; 4],
}
#[derive(Clone, Debug)]
pub(in crate::compositor) struct ManagedCommit {
    commit: CommitCounter,
    native: CommitCounter,
    revision: u64,
    history: Arc<[(CommitCounter, CommitCounter, u64)]>,
}
#[derive(Clone, Debug)]
pub(in crate::compositor) enum ManagedSurface {
    Texture(SceneTexture, ManagedCommit),
    Solid([f32; 4], ManagedCommit),
    Unavailable,
}
impl ManagedSurface {
    pub(in crate::compositor) fn commit(&self) -> Option<CommitCounter> {
        match self {
            Self::Texture(_, c) | Self::Solid(_, c) => Some(c.commit),
            Self::Unavailable => None,
        }
    }
    pub(in crate::compositor) fn native_damage_commit(
        &self,
        previous: Option<CommitCounter>,
    ) -> Option<CommitCounter> {
        let c = match self {
            Self::Texture(_, c) | Self::Solid(_, c) => c,
            Self::Unavailable => return None,
        };
        c.history.iter().find_map(|(serial, native, revision)| {
            (Some(*serial) == previous && *revision == c.revision).then_some(*native)
        })
    }
}
// Prune cache ownership only. A live scene, candidate or rollback lease keeps
// its allocation even when the next workload needs fewer targets.
fn prune_targets(
    pool: &mut Vec<WorkingTexture>,
    sizes: &[(SmithaySize<i32, BufferCoord>, usize)],
    only_size: Option<SmithaySize<i32, BufferCoord>>,
) {
    let mut counts: Vec<(SmithaySize<i32, BufferCoord>, usize)> = Vec::new();
    // Keep externally leased allocations first, including rollback frames.
    pool.sort_by_key(|t| t.native().tex_id());
    let mut leased = Vec::new();
    for target in pool.iter_mut() {
        if !target.native_mut().is_unique_reference() {
            leased.push(target.native().tex_id());
        }
    }
    pool.sort_by_key(|t| !leased.contains(&t.native().tex_id()));
    pool.retain(|target| {
        let size = target.size();
        if only_size.is_some_and(|only| only != size) {
            return true;
        }
        let count = if let Some((_, count)) = counts.iter_mut().find(|(s, _)| *s == size) {
            count
        } else {
            counts.push((size, 0));
            &mut counts.last_mut().unwrap().1
        };
        *count += 1;
        leased.contains(&target.native().tex_id())
            || *count
                <= sizes
                    .iter()
                    .find(|(s, _)| *s == size)
                    .map_or(0, |(_, count)| *count)
    });
}
impl ManagedContext {
    fn record_commit(
        &self,
        element: &WaylandSurfaceRenderElement<GlesRenderer>,
        revision: u64,
        commit: CommitCounter,
    ) -> ManagedCommit {
        let mut histories = self.histories.borrow_mut();
        let index = histories
            .iter()
            .position(|(id, _)| id == element.id())
            .unwrap_or_else(|| {
                if histories.len() == 128 {
                    histories.remove(0);
                }
                histories.push((element.id().clone(), Vec::new()));
                histories.len() - 1
            });
        let history = &mut histories[index].1;
        let previous: Arc<[_]> = history
            .iter()
            .map(|c| (c.commit, c.native, c.revision))
            .collect();
        let value = ManagedCommit {
            commit,
            native: element.current_commit(),
            revision,
            history: previous,
        };
        if history.last().is_none_or(|last| last.commit != commit) {
            if history.len() == 32 {
                history.remove(0);
            }
            history.push(ManagedCommit {
                history: Arc::from([]),
                ..value.clone()
            });
        }
        value
    }
    fn prune_shell(&self) {
        let sizes = self.shell_sizes.borrow();
        prune_targets(&mut self.shell.borrow_mut(), &sizes, None);
    }
    fn scratch(&self, size: SmithaySize<i32, BufferCoord>) -> Result<WorkingTexture> {
        for texture in self.scratch.borrow_mut().iter_mut() {
            if texture.size() == size && texture.native_mut().is_unique_reference() {
                return Ok(texture.clone());
            }
        }
        bail!("prepared linear scratch targets are still in use or were not admitted")
    }
    pub(in crate::compositor) fn default_output(
        self: &Rc<Self>,
        grid: scene::OutputGrid,
    ) -> Result<PreparedColorOutput> {
        let scene = self
            .default_scenes
            .borrow()
            .iter()
            .find_map(|(g, s)| (*g == grid).then(|| s.upgrade()).flatten())
            .context("linear output grid was not prepared before adoption")?;
        let id = scene.borrow().id.clone();
        Ok(PreparedColorOutput {
            id,
            context: self.clone(),
            encoder: self.public_encoder.clone(),
            scene,
        })
    }
    fn decoder(
        &self,
        renderer: &mut GlesRenderer,
        description: &SdrImageDescription,
    ) -> Result<Rc<SourceDecoder>> {
        if let Some((_, decoder)) = self
            .decoders
            .borrow()
            .iter()
            .find(|(d, _)| d == description)
        {
            return Ok(decoder.clone());
        }
        let stage = SourceToWorking::new(description).resource()?;
        let decoder = self
            .encoding
            .borrow_mut()
            .prepare_source(renderer, &self.owner, &stage)
            .resource()?;
        let mut decoders = self.decoders.borrow_mut();
        if decoders.len() >= 64 {
            decoders.remove(1);
        }
        decoders.push((description.clone(), decoder.clone()));
        Ok(decoder)
    }
    fn decode(
        &self,
        renderer: &mut GlesRenderer,
        native: &GlesTexture,
        description: &SdrImageDescription,
    ) -> Result<WorkingTexture> {
        let decoder = self.decoder(renderer, description).resource()?;
        let mut texture = self
            .pipeline
            .allocate(renderer, native.size(), WorkingRole::Source)
            .resource()?;
        let context = renderer.context_id();
        // Native import/read/write synchronization and the returned write fence
        // remain Smithay's. Later same-stream sampling is ordered by TextureSync.
        drop(
            decoder
                .decode_into(
                    &self.pipeline,
                    renderer,
                    &self.owner,
                    native,
                    context,
                    &mut texture,
                    AlphaMode::Premultiplied,
                )
                .resource()?,
        );
        Ok(texture)
    }
    pub(in crate::compositor) fn surface(
        self: &Rc<Self>,
        renderer: &mut GlesRenderer,
        surface: &WlSurface,
        states: &compositor::SurfaceData,
        element: &WaylandSurfaceRenderElement<GlesRenderer>,
    ) -> Result<ManagedSurface> {
        let nominal =
            crate::compositor::wayland_color_management::committed_surface_color_from_states(
                states,
            );
        let description = nominal
            .description
            .as_ref()
            .map_or_else(srgb_description, |r| r.description().clone());
        let data = states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .context("surface renderer state missing")
            .resource()?
            .lock()
            .unwrap();
        let native_commit = data.current_commit();
        let buffer = data
            .buffer()
            .context("surface buffer missing")
            .resource()?
            .id();
        drop(data);
        match element.texture() {
            WaylandSurfaceTexture::Texture(native) => {
                let mut sources = self.sources.borrow_mut();
                if let Some(entry) = sources.iter().find(|e| {
                    e.id == *element.id()
                        && e.native_commit == native_commit
                        && e.working_revision == 1 // signed linear sRGB/D65 decoder contract
                        && e.renderer_incarnation == self.domain
                        && e.buffer == buffer
                        && e.texture_id == native.tex_id()
                        && e.description == description
                        && e.revision == nominal.revision
                }) {
                    match &entry.texture {
                        Ok(texture) => {
                            return Ok(ManagedSurface::Texture(
                                SceneTexture::Linear {
                                    working: texture.clone(),
                                    context: self.clone(),
                                },
                                entry.commit.clone(),
                            ))
                        }
                        Err(error) if self.budget.retained.get() >= entry.retained_at => {
                            bail!("{error}")
                        }
                        Err(_) => {}
                    }
                }
                sources.retain(|e| e.id != *element.id());
                if sources.len() >= 128 {
                    sources.remove(0);
                }
                let mut result = self.decode(renderer, native, &description);
                // Reclaim evictable content before denying admission. References
                // already assembled for this frame remain charged and usable.
                while result.is_err() && !sources.is_empty() {
                    let before = self.budget.retained.get();
                    sources.remove(0);
                    if self.budget.retained.get() < before {
                        result = self.decode(renderer, native, &description);
                    }
                }
                let mut serial = self.serial.borrow_mut();
                serial.increment();
                let commit = self.record_commit(element, nominal.revision, *serial);
                sources.push(SourceEntry {
                    surface: surface.clone(),
                    id: element.id().clone(),
                    native_commit,
                    working_revision: 1,
                    renderer_incarnation: self.domain,
                    buffer,
                    texture_id: native.tex_id(),
                    description,
                    revision: nominal.revision,
                    texture: result.as_ref().cloned().map_err(ToString::to_string),
                    retained_at: self.budget.retained.get(),
                    commit: commit.clone(),
                });
                let texture = result?;
                Ok(ManagedSurface::Texture(
                    SceneTexture::Linear {
                        working: texture,
                        context: self.clone(),
                    },
                    commit,
                ))
            }
            WaylandSurfaceTexture::SolidColor(color) => {
                // Include the committed nominal revision even with no new pixels.
                let mut solids = self.solids.borrow_mut();
                let (commit, decoded) = if let Some(entry) = solids.iter().find(|entry| {
                    entry.id == *element.id()
                        && entry.native_commit == native_commit
                        && entry.revision == nominal.revision
                }) {
                    (entry.commit, entry.decoded)
                } else {
                    let decoded = SourceToWorking::new(&description)
                        .resource()?
                        .decode_to_working(
                            color.components().map(f64::from),
                            AlphaMode::Premultiplied,
                        )
                        .resource()?
                        .rgba()
                        .map(|v| v as f32);
                    solids.retain(|entry| entry.id != *element.id());
                    if solids.len() >= 128 {
                        solids.remove(0);
                    }
                    let mut serial = self.serial.borrow_mut();
                    serial.increment();
                    let commit = *serial;
                    solids.push(SolidEntry {
                        id: element.id().clone(),
                        native_commit,
                        revision: nominal.revision,
                        commit,
                        decoded,
                    });
                    (commit, decoded)
                };
                Ok(ManagedSurface::Solid(
                    decoded,
                    self.record_commit(element, nominal.revision, commit),
                ))
            }
        }
    }
}

/// Opaque capture readback encodes directly without un-premultiplying; FP16 blending can round
/// alpha below 1.0.
pub(in crate::compositor) fn encode_public(
    renderer: &mut GlesRenderer,
    source: SceneTexture,
) -> Result<SceneTexture> {
    check_content()?;
    let SceneTexture::Linear { working, context } = source else {
        return Ok(source);
    };
    let size = working.size();
    let mut encoded = allocate_encoded(renderer, size, SUPPORTED_CAPTURE_FORMAT).resource()?;
    let mut target = renderer.bind(encoded.native_mut()).resource()?;
    let mut frame = renderer
        .render(&mut target, (size.w, size.h).into(), Transform::Normal)
        .resource()?;
    context
        .public_encoder
        .draw(
            &working,
            &mut frame,
            &context.owner,
            SmithayRectangle::from_size(size.to_f64()),
            SmithayRectangle::from_size((size.w, size.h).into()),
            &[SmithayRectangle::from_size((size.w, size.h).into())],
            EncodedAlpha::OpaqueOverBlack,
        )
        .resource()?;
    drop(frame.finish().resource()?);
    drop(target);
    Ok(encoded)
}

#[derive(Clone)]
pub(in crate::compositor) struct PreparedColorOutput {
    // Destination math changes must damage the physical picture even when
    // the retained linear scene has no changed source pixels.
    id: Id,
    pub(in crate::compositor) context: Rc<ManagedContext>,
    pub(in crate::compositor) encoder: Rc<DestinationEncoder>,
    scene: Rc<RefCell<ManagedScene>>,
}
impl std::fmt::Debug for PreparedColorOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedColorOutput")
            .finish_non_exhaustive()
    }
}
struct ManagedScene {
    id: Id,
    texture: SceneTexture,
    tracker: OutputDamageTracker,
    grid: Option<scene::OutputGrid>,
    damage: DamageBag<i32, Physical>,
    clear: Option<[u32; 4]>,
}
impl ManagedContext {
    pub(in crate::compositor) fn prepare_output(
        self: &Rc<Self>,
        renderer: &mut GlesRenderer,
        stage: &seeddesk_core::color::WorkingToDestination,
        calibration: Option<&[seeddesk_core::color::TransferCurve; 3]>,
        grid: scene::OutputGrid,
        name: &str,
    ) -> Result<PreparedColorOutput> {
        self.pipeline.check_renderer(renderer).resource()?;
        let encoder = self
            .encoding
            .borrow_mut()
            .prepare_destination(renderer, &self.owner, stage, calibration)
            .resource()?;
        let mut scenes = self.output_scenes.borrow_mut();
        scenes.retain(|(_, s)| s.strong_count() > 0);
        let size: SmithaySize<i32, BufferCoord> = (grid.device_width, grid.device_height).into();
        let kept = scenes.iter().find_map(|(n, s)| {
            let s = s.upgrade()?;
            (n == name && s.borrow().texture.size() == size).then_some(s)
        });
        let scene = if let Some(kept) = kept {
            kept
        } else {
            let texture = SceneTexture::Linear {
                working: self
                    .pipeline
                    .allocate(renderer, size, WorkingRole::Scene)
                    .resource()?,
                context: self.clone(),
            };
            let scene = Rc::new(RefCell::new(ManagedScene {
                id: Id::new(),
                texture,
                tracker: OutputDamageTracker::new(
                    (size.w, size.h),
                    grid.scale_percent as f64 / 100.0,
                    Transform::Normal,
                ),
                grid: None,
                damage: DamageBag::default(),
                clear: None,
            }));
            scenes.push((name.to_owned(), Rc::downgrade(&scene)));
            scene
        };
        Ok(PreparedColorOutput {
            id: Id::new(),
            context: self.clone(),
            encoder,
            scene,
        })
    }
}
impl PreparedColorOutput {
    pub(in crate::compositor) fn compose<E: RenderElement<GlesRenderer>>(
        &self,
        renderer: &mut GlesRenderer,
        grid: scene::OutputGrid,
        elements: &[E],
        clear: [f32; 4],
    ) -> Result<(
        GpuRenderElement,
        smithay::backend::renderer::element::RenderElementStates,
    )> {
        check_content()?;
        self.context.pipeline.check_renderer(renderer).resource()?;
        let mut scene = self.scene.borrow_mut();
        if scene.grid != Some(grid) {
            scene.tracker = OutputDamageTracker::new(
                (grid.device_width, grid.device_height),
                grid.scale_percent as f64 / 100.0,
                Transform::Normal,
            );
            scene.grid = Some(grid);
            scene.clear = None;
        }
        let bits = clear.map(f32::to_bits);
        let age = usize::from(scene.clear == Some(bits));
        let ManagedScene {
            texture,
            tracker,
            damage,
            ..
        } = &mut *scene;
        let mut target = renderer.bind(texture.native_mut()).resource()?;
        let result = tracker
            .render_output(renderer, &mut target, age, elements, clear)
            .resource()?;
        let states = result.states.clone();
        if let Some(changed) = result.damage {
            damage.add(changed.iter().copied());
        }
        drop(target);
        scene.clear = Some(bits);
        let SceneTexture::Linear { working, .. } = &scene.texture else {
            bail!("managed output lost its linear scene");
        };
        Ok((
            gpu::destination_element(
                self.id.clone(),
                working.clone(),
                self.clone(),
                grid,
                scene.damage.snapshot(),
            ),
            states,
        ))
    }
    pub(in crate::compositor) fn draw(
        &self,
        working: &WorkingTexture,
        frame: &mut GlesFrame<'_, '_>,
        src: SmithayRectangle<f64, BufferCoord>,
        dst: SmithayRectangle<i32, Physical>,
        damage: &[SmithayRectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        self.encoder
            .draw(
                working,
                frame,
                &self.context.owner,
                src,
                dst,
                damage,
                EncodedAlpha::OpaqueOverBlack,
            )
            .map_err(|_| GlesError::FramebufferBindingError)
    }
}

/// The user effect retains its encoded premultiplied sRGB sampling contract.
/// Both adapter targets are FP16; encoding to this API's sRGB gamut is explicit.
pub(in crate::compositor) fn effect_input(
    renderer: &mut GlesRenderer,
    source: SceneTexture,
) -> Result<SceneTexture> {
    let SceneTexture::Linear { working, context } = source else {
        bail!("effect adapter requires a linear picture");
    };
    let size = working.size();
    let mut storage = context.scratch(size)?;
    let mut target = renderer.bind(storage.native_mut()).resource()?;
    let mut frame = renderer
        .render(&mut target, (size.w, size.h).into(), Transform::Normal)
        .resource()?;
    context
        .public_encoder
        .draw(
            &working,
            &mut frame,
            &context.owner,
            SmithayRectangle::from_size(size.to_f64()),
            SmithayRectangle::from_size((size.w, size.h).into()),
            &[SmithayRectangle::from_size((size.w, size.h).into())],
            EncodedAlpha::Premultiplied,
        )
        .resource()?;
    drop(frame.finish().resource()?);
    drop(target);
    Ok(SceneTexture::EffectEncoded { storage })
}
pub(in crate::compositor) fn effect_target(
    _renderer: &mut GlesRenderer,
    size: SmithaySize<i32, BufferCoord>,
) -> Result<SceneTexture> {
    let context = current()
        .context("encoded effect has no renderer owner")
        .resource()?;
    Ok(SceneTexture::EffectEncoded {
        storage: context.scratch(size)?,
    })
}
pub(in crate::compositor) fn effect_result(
    renderer: &mut GlesRenderer,
    source: SceneTexture,
) -> Result<SceneTexture> {
    ensure!(
        matches!(source, SceneTexture::EffectEncoded { .. }),
        "effect result lost its encoded domain"
    );
    let context = current()
        .context("encoded effect has no renderer owner")
        .resource()?;
    let decoder = context.decoder(renderer, &srgb_description())?;
    let mut working = context.scratch(source.size())?;
    let provenance = renderer.context_id();
    drop(
        decoder
            .decode_into(
                &context.pipeline,
                renderer,
                &context.owner,
                source.native(),
                provenance,
                &mut working,
                AlphaMode::Premultiplied,
            )
            .resource()?,
    );
    Ok(SceneTexture::Linear { working, context })
}

#[cfg(test)]
#[path = "managed_tests.rs"]
mod tests;
