//! Optional hardware rendering. All failures return the same live window to
//! its software canvas; the renderer owns no conversation or interaction state.
pub mod backend;
#[cfg(test)]
mod turn_checkpoint {
    use std::cell::RefCell;

    struct Hooks {
        on_contended: Box<dyn FnMut()>,
        on_acquired: Box<dyn FnMut()>,
    }

    thread_local! {
        static HOOKS: RefCell<Option<Hooks>> = const { RefCell::new(None) };
    }

    pub(super) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            HOOKS.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }

    pub(super) fn install(
        on_contended: impl FnMut() + 'static,
        on_acquired: impl FnMut() + 'static,
    ) -> Guard {
        HOOKS.with(|cell| {
            assert!(cell.borrow().is_none(), "nested Vulkan turn checkpoints");
            *cell.borrow_mut() = Some(Hooks {
                on_contended: Box::new(on_contended),
                on_acquired: Box::new(on_acquired),
            });
        });
        Guard
    }

    pub(super) fn is_installed() -> bool {
        HOOKS.with(|cell| cell.borrow().is_some())
    }

    pub(super) fn contended() {
        HOOKS.with(|cell| {
            if let Some(hooks) = cell.borrow_mut().as_mut() {
                (hooks.on_contended)();
            }
        });
    }

    pub(super) fn acquired() {
        HOOKS.with(|cell| {
            if let Some(hooks) = cell.borrow_mut().as_mut() {
                (hooks.on_acquired)();
            }
        });
    }
}

#[cfg(any(test, feature = "test-support"))]
fn vulkan_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[cfg(test)]
    if turn_checkpoint::is_installed() {
        match TURN.try_lock() {
            Ok(guard) => {
                turn_checkpoint::acquired();
                return guard;
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                turn_checkpoint::acquired();
                return poisoned.into_inner();
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                turn_checkpoint::contended();
            }
        }
        let guard = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        turn_checkpoint::acquired();
        return guard;
    }
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A pixel oracle's device, holding the Vulkan turn for as long as it lives.
#[cfg(any(test, feature = "test-support"))]
pub struct Oracle {
    core: backend::Core,
    _turn: std::sync::MutexGuard<'static, ()>,
}

#[cfg(any(test, feature = "test-support"))]
impl std::ops::Deref for Oracle {
    type Target = backend::Core;

    fn deref(&self) -> &backend::Core {
        &self.core
    }
}

#[cfg(any(test, feature = "test-support"))]
impl std::ops::DerefMut for Oracle {
    fn deref_mut(&mut self) -> &mut backend::Core {
        &mut self.core
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn oracle() -> Oracle {
    oracle_format(wgpu::TextureFormat::Rgba8Unorm)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn oracle_format(format: wgpu::TextureFormat) -> Oracle {
    oracle_with_failure(format, Arc::new(AtomicBool::new(false)))
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn oracle_with_failure(format: wgpu::TextureFormat, failed: Arc<AtomicBool>) -> Oracle {
    let turn = vulkan_turn();
    let instance = instance();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver");
    eprintln!("Mutator pixel oracle: {:?}", adapter.get_info());
    Oracle {
        core: backend::Core::new(&adapter, format, failed)
            .expect("an available Vulkan device must initialize"),
        _turn: turn,
    }
}

#[cfg(test)]
pub mod tests;

use crate::paint::gpu_scene::Scene;
use anyhow::{bail, Context, Result};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub struct Renderer {
    // Destroy Vulkan's surface before its Wayland owner or device.
    surface: Option<wgpu::Surface<'static>>,
    core: backend::Core,
    config: wgpu::SurfaceConfiguration,
    configured: bool,
    failed: Arc<AtomicBool>,
    _instance: wgpu::Instance,
}

pub struct Frame {
    surface: wgpu::SurfaceTexture,
    commands: wgpu::CommandBuffer,
}

/// The active window's renderer also retires safely when the window value
/// goes away without an ordinary close turn.
pub struct RendererSlot(Option<Renderer>);
impl From<Option<Renderer>> for RendererSlot {
    fn from(renderer: Option<Renderer>) -> Self {
        Self(renderer)
    }
}
impl RendererSlot {
    pub fn as_ref(&self) -> Option<&Renderer> {
        self.0.as_ref()
    }
    pub fn as_mut(&mut self) -> Option<&mut Renderer> {
        self.0.as_mut()
    }
    pub fn take(&mut self) -> Option<Renderer> {
        self.0.take()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_none(&self) -> bool {
        self.0.is_none()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }
    pub fn put(&mut self, renderer: Renderer) {
        assert!(
            self.0.is_none(),
            "an active renderer is taken before it is returned"
        );
        self.0 = Some(renderer);
    }
}
impl Drop for RendererSlot {
    fn drop(&mut self) {
        if let Some(renderer) = self.take() {
            // Process teardown must not enter a native queue-idle wait.
            drop(RetiredRenderer::new(renderer));
        }
    }
}

enum RetiringRenderer {
    Graphics(Box<Renderer>),
    #[cfg(any(test, feature = "test-support"))]
    Injected(test_readback::Retirement),
}

enum RetirementReadiness {
    Pending,
    Idle,
    Lost,
}

impl RetiringRenderer {
    fn readiness(&self) -> RetirementReadiness {
        match self {
            Self::Graphics(renderer) => renderer.retirement_readiness(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected(renderer) => renderer.readiness(),
        }
    }
}

/// A stopped renderer owns at most one device while software keeps drawing.
/// A live fence-empty queue may still have a Vulkan present in flight, so
/// its destructor runs off the window thread. A lost device retires at once.
pub struct RetiredRenderer {
    renderer: Arc<std::sync::Mutex<Option<RetiringRenderer>>>,
    disposal: Option<std::thread::JoinHandle<()>>,
    disposal_unavailable: bool,
}

impl RetiredRenderer {
    pub fn new(renderer: Renderer) -> Self {
        Self::holding(RetiringRenderer::Graphics(Box::new(renderer)))
    }

    fn holding(renderer: RetiringRenderer) -> Self {
        Self {
            renderer: Arc::new(std::sync::Mutex::new(Some(renderer))),
            disposal: None,
            disposal_unavailable: false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn injected(renderer: test_readback::Retirement) -> Self {
        Self::holding(RetiringRenderer::Injected(renderer))
    }

    /// Poll without waiting; completion never joins a worker. Device loss
    /// releases the renderer immediately, since its native wait cannot block.
    pub fn poll(&mut self) -> bool {
        if let Some(disposal) = &self.disposal {
            return disposal.is_finished();
        }
        {
            let mut renderer = self.renderer.lock().unwrap_or_else(|e| e.into_inner());
            match renderer.as_ref().map(RetiringRenderer::readiness) {
                None => return true,
                Some(RetirementReadiness::Pending) => return false,
                Some(RetirementReadiness::Lost) => {
                    let lost = renderer.take();
                    drop(renderer);
                    drop(lost);
                    return true;
                }
                Some(RetirementReadiness::Idle) => {}
            }
        }
        if self.disposal_unavailable {
            return false;
        }
        let renderer = Arc::clone(&self.renderer);
        match std::thread::Builder::new()
            .name("mutator-gpu-disposal".to_owned())
            .spawn(move || {
                // Release the lock before native destruction: a stalled present
                // must never make the window's teardown wait for this mutex.
                let renderer = { renderer.lock().unwrap_or_else(|e| e.into_inner()).take() };
                drop(renderer);
            }) {
            Ok(disposal) => self.disposal = Some(disposal),
            Err(error) => {
                self.disposal_unavailable = true;
                eprintln!("mutator_gpu_disposal_unavailable reason={error}");
            }
        }
        false
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn is_disposing(&self) -> bool {
        self.disposal.is_some()
    }
}

impl Drop for RetiredRenderer {
    fn drop(&mut self) {
        if self.disposal.is_none() {
            self.poll();
        }
        if self.disposal.is_some() {
            // The detached worker keeps ownership even if it has not started
            // native destruction yet.
            return;
        }
        if let Some(renderer) = self
            .renderer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            // No worker owns it: leaking one device at process exit is the
            // bounded alternative to an unbounded native queue-idle wait.
            std::mem::forget(renderer);
        }
        // Dropping JoinHandle detaches; no worker is joined on this thread.
    }
}

impl Renderer {
    pub fn new_with_target(
        target: impl HasDisplayHandle + HasWindowHandle + Send + Sync + 'static,
    ) -> Result<Self> {
        if std::env::var_os("SEEDDESK_MUTATOR_RENDERER").is_some_and(|value| value == "software") {
            bail!("software rendering was requested");
        }
        Self::connect_with_target(target, false)
    }

    pub fn connect_with_target(
        target: impl HasDisplayHandle + HasWindowHandle + Send + Sync + 'static,
        allow_software: bool,
    ) -> Result<Self> {
        let instance = instance();
        let mut surface = instance
            .create_surface(target)
            .map_err(|error| eprintln!("mutator_direct_presentation_unavailable reason={error}"))
            .ok();
        let adapters = seeddesk_gpu::candidates(&instance, allow_software);
        let (adapter, core, config, failed, direct) =
            seeddesk_gpu::try_in_order(adapters, |adapter| {
                let capabilities = surface
                    .as_ref()
                    .filter(|surface| adapter.is_surface_supported(surface))
                    .map(|surface| surface.get_capabilities(&adapter));
                let direct = capabilities.as_ref().is_some_and(|caps| {
                    !caps.formats.is_empty()
                        && !caps.alpha_modes.is_empty()
                        && caps.present_modes.contains(&wgpu::PresentMode::Fifo)
                        && caps.usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
                });
                let format = capabilities
                    .as_ref()
                    .filter(|_| direct)
                    .and_then(|caps| {
                        caps.formats
                            .iter()
                            .copied()
                            .find(|format| !format.is_srgb())
                            .or_else(|| caps.formats.first().copied())
                    })
                    .unwrap_or(wgpu::TextureFormat::Rgba8Unorm);
                let config = wgpu::SurfaceConfiguration {
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    format,
                    color_space: wgpu::SurfaceColorSpace::Auto,
                    width: 1,
                    height: 1,
                    present_mode: wgpu::PresentMode::Fifo,
                    desired_maximum_frame_latency: 2,
                    alpha_mode: capabilities
                        .as_ref()
                        .and_then(|caps| caps.alpha_modes.first().copied())
                        .unwrap_or(wgpu::CompositeAlphaMode::Opaque),
                    view_formats: vec![],
                };
                let failed = Arc::new(AtomicBool::new(false));
                let core = backend::Core::new(&adapter, format, failed.clone())
                    .map_err(|error| format!("{}: {error:#}", adapter.get_info().name))?;
                Ok((adapter, core, config, failed, direct))
            })
            .map_err(anyhow::Error::msg)?;
        if !direct {
            surface = None;
        }
        eprintln!(
            "mutator_renderer backend=vulkan adapter={} pci={} presentation={}",
            adapter.get_info().name,
            adapter.get_info().device_pci_bus_id,
            if direct { "direct" } else { "shared-memory" }
        );
        Ok(Self {
            surface,
            core,
            config,
            configured: false,
            failed,
            _instance: instance,
        })
    }

    pub fn needs_shared_memory(&self) -> bool {
        self.surface.is_none()
    }

    pub fn use_shared_memory(&mut self) {
        self.surface = None;
        self.configured = false;
    }

    pub fn begin_pixels(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
    ) -> Result<PendingPixels> {
        if self.failed.load(Ordering::Acquire) {
            bail!("the graphics device stopped");
        }
        let commands = self.core.render(scene, width, height, None)?;
        self.core.queue.submit([commands]);
        Ok(PendingPixels::Graphics(self.core.begin_readback()?))
    }

    pub fn failed(&self) -> bool {
        if self.core.device.poll(wgpu::PollType::Poll).is_err() {
            self.failed.store(true, Ordering::Release);
        }
        self.failed.load(Ordering::Acquire)
    }

    fn retirement_readiness(&self) -> RetirementReadiness {
        if self.failed.load(Ordering::Acquire) {
            return RetirementReadiness::Lost;
        }
        match self.core.device.poll(wgpu::PollType::Poll) {
            Err(_) => RetirementReadiness::Lost,
            Ok(status) if status.is_queue_empty() => RetirementReadiness::Idle,
            Ok(_) => RetirementReadiness::Pending,
        }
    }

    pub fn prepare(&mut self, scene: &Scene, width: u32, height: u32) -> Result<Frame> {
        if self.failed() {
            bail!("the graphics device stopped");
        }
        self.core.validate_size(width, height)?;
        if !self.configured || self.config.width != width || self.config.height != height {
            self.config.width = width;
            self.config.height = height;
            self.surface
                .as_ref()
                .context("direct presentation unavailable")?
                .configure(&self.core.device, &self.config);
            self.configured = true;
        }
        let surface = match self
            .surface
            .as_ref()
            .context("direct presentation unavailable")?
            .get_current_texture()
        {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                self.configured = false;
                frame
            }
            other => bail!("the graphics window is unavailable: {other:?}"),
        };
        let view = surface.texture.create_view(&Default::default());
        let commands = self.core.render(scene, width, height, Some(&view))?;
        if self.failed.load(Ordering::Acquire) {
            bail!("the graphics frame could not be drawn");
        }
        Ok(Frame { surface, commands })
    }

    /// Call only after attaching this frame's callback and presentation feedback
    /// to the Wayland surface: Vulkan presents by committing that same surface.
    pub fn present(&self, frame: Frame) {
        self.core.queue.submit([frame.commands]);
        self.core.queue.present(frame.surface);
    }
}

fn instance() -> wgpu::Instance {
    seeddesk_gpu::instance()
}

#[cfg(any(test, feature = "test-support"))]
impl Renderer {
    pub fn test_connect_with_target(
        target: impl HasDisplayHandle + HasWindowHandle + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::connect_with_target(target, true)
    }

    pub fn test_lose_device(&self) {
        self.core.device.destroy();
    }
}

pub enum PendingPixels {
    Graphics(backend::PendingReadback),
    #[cfg(any(test, feature = "test-support"))]
    Injected {
        completion: crate::events::mpsc::Receiver<Result<Vec<u8>, String>>,
        pixels: Option<Vec<u8>>,
    },
}
impl PendingPixels {
    pub fn poll_ready(&mut self) -> Result<bool> {
        match self {
            Self::Graphics(pending) => pending.poll_ready(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected { completion, pixels } => {
                if pixels.is_none() {
                    match completion.try_recv() {
                        Ok(result) => *pixels = Some(result.map_err(anyhow::Error::msg)?),
                        Err(crate::events::mpsc::TryRecvError::Empty) => {}
                        Err(crate::events::mpsc::TryRecvError::Disconnected) => {
                            bail!("injected graphics completion disconnected")
                        }
                    }
                }
                Ok(pixels.is_some())
            }
        }
    }
    pub fn copy_bgra(&self, target: &mut [u8]) -> Result<()> {
        match self {
            Self::Graphics(pending) => pending.copy_bgra(target),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected { pixels, .. } => {
                let pixels = pixels.as_ref().context("injected pixels are not ready")?;
                anyhow::ensure!(
                    pixels.len() == target.len(),
                    "injected graphics dimensions changed"
                );
                target.copy_from_slice(pixels);
                Ok(())
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_readback {
    use super::PendingPixels;
    use crate::events::mpsc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct RetirementState {
        empty: AtomicBool,
        lost: AtomicBool,
        poll_error: AtomicBool,
        polls: AtomicUsize,
        started: AtomicBool,
        drops: AtomicUsize,
        release: Mutex<Option<mpsc::Receiver<()>>>,
    }
    pub struct Retirement(Arc<RetirementState>);
    impl Retirement {
        pub(super) fn readiness(&self) -> super::RetirementReadiness {
            if self.0.lost.load(Ordering::Acquire) {
                return super::RetirementReadiness::Lost;
            }
            self.0.polls.fetch_add(1, Ordering::Relaxed);
            if self.0.poll_error.load(Ordering::Acquire) {
                super::RetirementReadiness::Lost
            } else if self.0.empty.load(Ordering::Acquire) {
                super::RetirementReadiness::Idle
            } else {
                super::RetirementReadiness::Pending
            }
        }
    }
    impl Drop for Retirement {
        fn drop(&mut self) {
            self.0.started.store(true, Ordering::Release);
            let release = { self.0.release.lock().unwrap().take() };
            if let Some(release) = release.filter(|_| {
                !self.0.lost.load(Ordering::Acquire) && !self.0.poll_error.load(Ordering::Acquire)
            }) {
                let _ = release.recv();
            }
            self.0.drops.fetch_add(1, Ordering::Release);
        }
    }
    pub struct RetirementProbe {
        state: Arc<RetirementState>,
        release: Option<mpsc::SyncSender<()>>,
    }
    impl RetirementProbe {
        pub fn lose_device(&self) {
            self.state.lost.store(true, Ordering::Release);
        }
        pub fn fail_poll(&self) {
            self.state.poll_error.store(true, Ordering::Release);
        }
        pub fn polls(&self) -> usize {
            self.state.polls.load(Ordering::Relaxed)
        }
        pub fn empty_queue(&self) {
            self.state.empty.store(true, Ordering::Release);
        }
        pub fn started(&self) -> bool {
            self.state.started.load(Ordering::Acquire)
        }
        pub fn drops(&self) -> usize {
            self.state.drops.load(Ordering::Acquire)
        }
        pub fn release(&mut self) {
            if let Some(release) = self.release.take() {
                let _ = release.try_send(());
            }
        }
    }
    impl Drop for RetirementProbe {
        fn drop(&mut self) {
            self.release();
        }
    }
    pub fn retirement() -> (super::RetiredRenderer, RetirementProbe) {
        let (release, receiver) = mpsc::sync_channel(1);
        let state = Arc::new(RetirementState {
            empty: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            poll_error: AtomicBool::new(false),
            polls: AtomicUsize::new(0),
            started: AtomicBool::new(false),
            drops: AtomicUsize::new(0),
            release: Mutex::new(Some(receiver)),
        });
        (
            super::RetiredRenderer::injected(Retirement(Arc::clone(&state))),
            RetirementProbe {
                state,
                release: Some(release),
            },
        )
    }
    type Completion = mpsc::SyncSender<Result<Vec<u8>, String>>;
    #[derive(Default)]
    struct State {
        begins: usize,
        completion: Option<Completion>,
        width: usize,
        height: usize,
    }
    #[derive(Clone, Default)]
    pub struct Source(Arc<Mutex<State>>);
    impl Source {
        pub fn begin(&self, width: usize, height: usize) -> PendingPixels {
            let (sender, completion) = mpsc::sync_channel(1);
            let mut state = self.0.lock().unwrap();
            state.begins += 1;
            state.completion = Some(sender);
            state.width = width;
            state.height = height;
            PendingPixels::Injected {
                completion,
                pixels: None,
            }
        }
        pub fn begins(&self) -> usize {
            self.0.lock().unwrap().begins
        }
        pub fn ready(&self, pixel: [u8; 4]) {
            let mut state = self.0.lock().unwrap();
            let pixels = pixel.repeat(state.width * state.height);
            let _ = state.completion.take().unwrap().try_send(Ok(pixels));
        }
        pub fn fail(&self) {
            let _ = self
                .0
                .lock()
                .unwrap()
                .completion
                .take()
                .unwrap()
                .try_send(Err("injected map failure".to_owned()));
        }
        pub fn disconnect(&self) {
            self.0.lock().unwrap().completion = None;
        }
    }
}
