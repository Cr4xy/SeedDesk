//! GPU-first presentation via Vulkan direct swapchain or bounded shared-memory compatibility bridge
//! on a hardware adapter.
//! Production setup never labels a CPU Vulkan implementation as GPU acceleration.

#![deny(unsafe_code)]

mod bridge;
pub mod layer;

use std::{fmt, sync::Arc};

pub use bridge::ReadyFrame;
use bridge::{Bridge, Readback, Wake};
#[cfg(any(test, feature = "test-support"))]
pub use bridge::{BridgeHold, BridgeWorkerCompletion};
pub use seeddesk_app_ui::native::{WindowLease, WindowTarget};
use wayland_client::{protocol::wl_surface::WlSurface, Connection};

/// Re-export of wgpu so application pipelines cannot accidentally resolve a different wgpu release.
pub use wgpu;

const SHARED_MEMORY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// What a presenter answers, for good, once its window's close was accepted:
/// a [`FrameError::Fatal`] that no retry and no software frame follows, for
/// the window takes no frame any more.
pub const WINDOW_CLOSED: &str = "the window was closed";

// A worker opens a presenter on a leased window and may hand it on.
const _: fn() = || {
    fn sendable<T: Send>() {}
    sendable::<Presenter>();
};

#[derive(Clone, Debug)]
pub struct Options {
    label: String,
    required_features: wgpu::Features,
    optional_features: wgpu::Features,
    required_limits: wgpu::Limits,
    adapter_buffer_size: bool,
    memory_hints: wgpu::MemoryHints,
    present_mode: wgpu::PresentMode,
    maximum_frame_latency: u32,
    prefer_srgb: bool,
}

impl Options {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            required_features: wgpu::Features::empty(),
            optional_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            adapter_buffer_size: false,
            memory_hints: wgpu::MemoryHints::Performance,
            present_mode: wgpu::PresentMode::Fifo,
            maximum_frame_latency: 2,
            prefer_srgb: true,
        }
    }

    pub fn required_features(mut self, features: wgpu::Features) -> Self {
        self.required_features = features;
        self
    }

    /// Enables supported optional features without preventing startup; query Presenter::device
    /// after setup to see which were enabled.
    pub fn optional_features(mut self, features: wgpu::Features) -> Self {
        self.optional_features = features;
        self
    }

    pub fn required_limits(mut self, limits: wgpu::Limits) -> Self {
        self.required_limits = limits;
        self
    }

    /// Requests the adapter's max_buffer_size instead of wgpu's 256 MiB default (without lowering a
    /// larger required_limits).
    /// Making a buffer above the device limit aborts the process, so read Presenter::device's real
    /// limit first and use checked allocation for OOM.
    pub fn adapter_buffer_size(mut self, wanted: bool) -> Self {
        self.adapter_buffer_size = wanted;
        self
    }

    fn limits_for(&self, adapter: &wgpu::Limits) -> wgpu::Limits {
        let mut limits = self.required_limits.clone();
        if self.adapter_buffer_size {
            limits.max_buffer_size = limits.max_buffer_size.max(adapter.max_buffer_size);
        }
        limits
    }

    pub fn memory_hints(mut self, hints: wgpu::MemoryHints) -> Self {
        self.memory_hints = hints;
        self
    }

    /// Prefer this presentation mode when the native window supports it.
    ///
    /// Unsupported modes fall back to FIFO, then to the surface's first mode.
    pub fn present_mode(mut self, mode: wgpu::PresentMode) -> Self {
        self.present_mode = mode;
        self
    }

    pub fn maximum_frame_latency(mut self, frames: u32) -> Self {
        self.maximum_frame_latency = frames.max(1);
        self
    }

    /// Shared-memory path always uses non-sRGB BGRA to match Wayland Xrgb8888.
    pub fn prefer_srgb(mut self, prefer: bool) -> Self {
        self.prefer_srgb = prefer;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitError {
    detail: String,
    adapter_missing: bool,
}

impl InitError {
    fn no_adapter(detail: String) -> Self {
        Self {
            detail,
            adapter_missing: true,
        }
    }

    fn initialization(detail: String) -> Self {
        Self {
            detail,
            adapter_missing: false,
        }
    }

    /// Whether no compatible adapter was found, rather than a device
    /// failing to initialize. Rendering tests require a software Vulkan driver
    /// and treat both outcomes as failures.
    pub fn adapter_missing(&self) -> bool {
        self.adapter_missing
    }
}

impl fmt::Display for InitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for InitError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentationPath {
    Direct,
    SharedMemory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The surface changed or timed out; keep application state and try again.
    Retry,
    Fatal(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retry => formatter.write_str("the GPU surface needs another frame"),
            Self::Fatal(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for FrameError {}

pub struct SharedMemory<'a> {
    bytes: &'a mut [u8],
    stride: usize,
}

impl<'a> SharedMemory<'a> {
    /// Describe a mutable XRGB8888 canvas and its byte stride.
    pub fn new(bytes: &'a mut [u8], stride: usize) -> Self {
        Self { bytes, stride }
    }
}

/// Acquired output image: build render passes against view and pass to Presenter::submit.
/// Dropping an unsubmitted direct frame safely discards its swapchain image.
pub struct Frame {
    view: wgpu::TextureView,
    surface_texture: Option<wgpu::SurfaceTexture>,
    width: u32,
    height: u32,
    /// Drop last: keeps window alive until the swapchain image is dropped.
    _native: Option<WindowTarget>,
}

impl Frame {
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }
}

enum Target {
    Direct {
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
    },
    SharedMemory {
        texture: wgpu::Texture,
        view: wgpu::TextureView,
        readback: wgpu::Buffer,
        padded_stride: u32,
    },
}

pub struct Presenter {
    /// Drop first: bridge worker releases its frame without blocking window close.
    bridge: Option<Bridge<Readback>>,
    wake: Option<Wake>,
    #[cfg(any(test, feature = "test-support"))]
    bridge_gate: Arc<bridge::Gate>,
    target: Target,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    format: wgpu::TextureFormat,
    direct_unavailable: Option<String>,
    label: String,
    width: u32,
    height: u32,
    surface_suboptimal: bool,
    native_target: Option<WindowTarget>,
    // Keep the instance after every surface-backed resource in the drop order.
    _instance: wgpu::Instance,
}

impl Presenter {
    /// Open a Vulkan presenter for an existing Wayland surface.
    ///
    /// Direct presentation is preferred. If the compositor cannot make a
    /// compatible swapchain, a hardware Vulkan adapter still renders through
    /// the shared-memory bridge. CPU Vulkan adapters are always rejected.
    ///
    /// # Safety
    ///
    /// The surface is raw. The caller must uphold the owner lifetime and
    /// serialized close obligations of [`WindowTarget::from_raw_wayland`]
    /// through cleanup of the presenter and every resource made from it.
    /// Prefer [`Presenter::for_leased_window`] for a shell-owned window.
    #[allow(unsafe_code)]
    pub unsafe fn for_wayland(
        connection: &Connection,
        surface: &WlSurface,
        options: Options,
    ) -> Result<Self, InitError> {
        // SAFETY: this function requires the same owner and close contract.
        let target = unsafe { WindowTarget::from_raw_wayland(connection, surface) };
        Self::on_native(target, options)
    }

    pub fn for_window(target: WindowTarget, options: Options) -> Result<Self, InitError> {
        Self::on_native(target, options)
    }

    /// Opens a Send presenter from any thread, keeping the leased window alive until presenter and
    /// frames drop (dropping the lease after its surface).
    /// Errors as for_window, or if the window's close was already accepted.
    pub fn for_leased_window(lease: WindowLease, options: Options) -> Result<Self, InitError> {
        Self::on_native(WindowTarget::from(lease), options)
    }

    /// The one way a presenter is opened on a native window. Nothing is made
    /// on a window whose close was accepted; the target outlives every
    /// surface made of it, on failure too.
    fn on_native(target: WindowTarget, options: Options) -> Result<Self, InitError> {
        if !target.is_open() {
            return Err(InitError::initialization(WINDOW_CLOSED.to_owned()));
        }
        let instance = vulkan_instance();
        let (surface, direct_unavailable) = match instance.create_surface(target.clone()) {
            Ok(surface) => (Some(surface), None),
            Err(error) => (
                None,
                Some(format!(
                    "the native Vulkan surface could not be created: {error}"
                )),
            ),
        };
        let mut presenter = Self::open(instance, surface, direct_unavailable, options, RECORDING)?;
        presenter.native_target = Some(target);
        Ok(presenter)
    }

    fn refuse_closed(&self) -> Result<(), FrameError> {
        match &self.native_target {
            Some(target) if !target.is_open() => Err(FrameError::Fatal(WINDOW_CLOSED.to_owned())),
            _ => Ok(()),
        }
    }

    /// Opens the shared-memory target while allowing a CPU Vulkan adapter for deterministic shader
    /// tests (unavailable in production builds).
    #[cfg(feature = "test-support")]
    pub fn for_test(options: Options) -> Result<Self, InitError> {
        Self::open(
            vulkan_instance(),
            None,
            Some("the test presenter has no Wayland surface".to_owned()),
            options,
            true,
        )
    }

    fn open(
        instance: wgpu::Instance,
        mut surface: Option<wgpu::Surface<'static>>,
        mut direct_unavailable: Option<String>,
        options: Options,
        allow_cpu_adapter: bool,
    ) -> Result<Self, InitError> {
        let (adapter, device, queue) = open_device(&instance, &options, allow_cpu_adapter)?;
        let adapter_info = adapter.get_info();
        // Footage recorder only sends frame callbacks for kept frames, so direct swapchains would
        // stall; force shared memory.
        if RECORDING && surface.take().is_some() {
            direct_unavailable =
                Some("the footage recorder draws every picture through shared memory".to_owned());
        }
        let direct = surface.as_ref().and_then(|surface| {
            if !adapter.is_surface_supported(surface) {
                return None;
            }
            let capabilities = surface.get_capabilities(&adapter);
            if !capabilities
                .usages
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
            {
                return None;
            }
            Some((
                choose_format(&capabilities.formats, options.prefer_srgb)?,
                choose_alpha_mode(&capabilities.alpha_modes)?,
                choose_present_mode(&capabilities.present_modes, options.present_mode)?,
            ))
        });
        let (format, alpha_mode, present_mode) = direct.unwrap_or_else(|| {
            if surface.take().is_some() {
                direct_unavailable = Some(format!(
                    "{} renders through shared memory because direct presentation is incompatible",
                    adapter_info.name
                ));
            }
            (
                SHARED_MEMORY_FORMAT,
                wgpu::CompositeAlphaMode::Opaque,
                wgpu::PresentMode::Fifo,
            )
        });
        eprintln!(
            "application_gpu adapter={} pci={} presentation={}",
            adapter_info.name,
            adapter_info.device_pci_bus_id,
            if surface.is_some() {
                "direct"
            } else {
                "shared-memory"
            }
        );

        #[cfg(any(test, feature = "test-support"))]
        let bridge_gate = Arc::new(bridge::Gate::default());
        let (target, bridge) = if let Some(surface) = surface {
            let direct = Target::Direct {
                surface,
                config: wgpu::SurfaceConfiguration {
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    format,
                    color_space: wgpu::SurfaceColorSpace::Auto,
                    width: 1,
                    height: 1,
                    present_mode,
                    desired_maximum_frame_latency: options.maximum_frame_latency,
                    alpha_mode,
                    view_formats: vec![],
                },
            };
            (direct, None)
        } else {
            // The worker that finishes these frames is started before
            // anything is made for it: a process that cannot start one is
            // answered at once and holds no image for a bridge it cannot run.
            let finish = bridge::finisher(device.clone(), queue.clone(), options.label.clone());
            #[cfg(any(test, feature = "test-support"))]
            let finish = bridge::gated(Arc::clone(&bridge_gate), finish);
            let bridge = Bridge::start(finish).map_err(|error| {
                InitError::initialization(format!(
                    "the worker that finishes {} frames could not be started: {error}",
                    options.label
                ))
            })?;
            let (texture, view, readback, padded_stride) =
                shared_memory_target(&device, options.label.as_str(), 1, 1)
                    .map_err(|error| InitError::initialization(error.to_string()))?;
            let shared_memory = Target::SharedMemory {
                texture,
                view,
                readback,
                padded_stride,
            };
            (shared_memory, Some(bridge))
        };

        Ok(Self {
            bridge,
            wake: None,
            #[cfg(any(test, feature = "test-support"))]
            bridge_gate,
            target,
            device,
            queue,
            adapter_info,
            format,
            direct_unavailable,
            label: options.label,
            width: 0,
            height: 0,
            surface_suboptimal: false,
            native_target: None,
            _instance: instance,
        })
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub fn path(&self) -> PresentationPath {
        match &self.target {
            Target::Direct { .. } => PresentationPath::Direct,
            Target::SharedMemory { .. } => PresentationPath::SharedMemory,
        }
    }

    pub fn direct_unavailable_reason(&self) -> Option<&str> {
        self.direct_unavailable.as_deref()
    }

    pub fn needs_shared_memory(&self) -> bool {
        self.path() == PresentationPath::SharedMemory
    }

    /// Recreates size-dependent resources, returning true if changed (zero-sized surfaces stay
    /// dormant without allocating).
    /// On compatibility OOM, returns FrameError::Fatal keeping existing images; an in-flight bridge
    /// frame keeps and finishes in its old-size images.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<bool, FrameError> {
        self.refuse_closed()?;
        if self.width == width && self.height == height {
            return Ok(false);
        }
        if width == 0 || height == 0 {
            self.width = width;
            self.height = height;
            return Ok(true);
        }
        validate_extent(&self.device, width, height, self.needs_shared_memory())?;
        match &mut self.target {
            Target::Direct { surface, config } => {
                config.width = width;
                config.height = height;
                surface.configure(&self.device, config);
            }
            target @ Target::SharedMemory { .. } => {
                let (texture, view, readback, padded_stride) =
                    shared_memory_target(&self.device, self.label.as_str(), width, height)?;
                *target = Target::SharedMemory {
                    texture,
                    view,
                    readback,
                    padded_stride,
                };
            }
        }
        self.width = width;
        self.height = height;
        Ok(true)
    }

    /// Acquires a frame target; returns Ok(None) for zero-sized windows, or FrameError::Retry
    /// (reconfiguring first when useful) for lost, outdated, or timed-out surfaces.
    pub fn acquire(&mut self, width: u32, height: u32) -> Result<Option<Frame>, FrameError> {
        self.resize(width, height)?;
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let (view, surface_texture) = match &mut self.target {
            Target::Direct { surface, config } => {
                if self.surface_suboptimal {
                    surface.configure(&self.device, config);
                    self.surface_suboptimal = false;
                }
                let frame = match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(frame) => frame,
                    wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                        // Present this usable frame before reconfiguring; configure
                        // cannot run while an acquired texture is still alive.
                        self.surface_suboptimal = true;
                        frame
                    }
                    wgpu::CurrentSurfaceTexture::Outdated => {
                        surface.configure(&self.device, config);
                        return Err(FrameError::Retry);
                    }
                    wgpu::CurrentSurfaceTexture::Lost => {
                        let target = self.native_target.as_ref().ok_or_else(|| {
                            FrameError::Fatal(
                                "the GPU surface has no native window target".to_owned(),
                            )
                        })?;
                        // A closed window gets no new surface: closing wins.
                        if !target.is_open() {
                            return Err(FrameError::Fatal(WINDOW_CLOSED.to_owned()));
                        }
                        *surface =
                            self._instance
                                .create_surface(target.clone())
                                .map_err(|error| {
                                    FrameError::Fatal(format!(
                                        "the GPU surface could not be recreated: {error}"
                                    ))
                                })?;
                        surface.configure(&self.device, config);
                        return Err(FrameError::Retry);
                    }
                    wgpu::CurrentSurfaceTexture::Timeout
                    | wgpu::CurrentSurfaceTexture::Occluded => {
                        return Err(FrameError::Retry);
                    }
                    wgpu::CurrentSurfaceTexture::Validation => {
                        return Err(FrameError::Fatal(format!(
                            "the GPU could not acquire the next {} image",
                            self.label
                        )));
                    }
                };
                let view = frame
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor::default());
                (view, Some(frame))
            }
            Target::SharedMemory { view, .. } => (view.clone(), None),
        };
        Ok(Some(Frame {
            view,
            surface_texture,
            width,
            height,
            _native: self.native_target.clone(),
        }))
    }

    /// Submits commands and presents or fills shared_memory, waiting up to 1 minute for a stalled
    /// GPU on the bridge worker.
    /// Window loops should use non-blocking Presenter::submit_bridge instead.
    pub fn submit(
        &mut self,
        frame: Frame,
        encoder: wgpu::CommandEncoder,
        shared_memory: Option<SharedMemory<'_>>,
    ) -> Result<(), FrameError> {
        // A frame acquired before the window closed is dropped unpresented,
        // with the window it holds.
        self.refuse_closed()?;
        if frame.width != self.width || frame.height != self.height {
            return Err(FrameError::Fatal(
                "the GPU frame no longer matches the window size".to_owned(),
            ));
        }
        match &self.target {
            Target::Direct { .. } => {
                let Some(surface_texture) = frame.surface_texture else {
                    return Err(FrameError::Fatal(
                        "the acquired GPU frame belongs to a different presentation path"
                            .to_owned(),
                    ));
                };
                if shared_memory.is_some() {
                    return Err(FrameError::Fatal(
                        "the direct GPU presenter was given a CPU buffer".to_owned(),
                    ));
                }
                self.queue.submit([encoder.finish()]);
                self.queue.present(surface_texture);
                Ok(())
            }
            Target::SharedMemory { .. } => {
                let canvas = shared_memory.ok_or_else(|| {
                    FrameError::Fatal(
                        "the GPU compatibility presenter received no CPU buffer".to_owned(),
                    )
                })?;
                validate_shared_memory(&canvas, frame.width, frame.height)?;
                // A frame finished earlier and never taken is not this one.
                self.take_ready()?;
                self.submit_bridge(frame, encoder)?;
                let ready = match &mut self.bridge {
                    Some(bridge) => bridge.wait()?,
                    None => None,
                };
                ready
                    .ok_or_else(|| {
                        FrameError::Fatal(format!(
                            "the GPU did not finish copying the {} frame",
                            self.label
                        ))
                    })?
                    .copy_to(canvas)
            }
        }
    }

    /// Hands a compatibility frame to the bridge worker asynchronously (taken via take_ready after
    /// wake_with fires); only one frame may be out at a time.
    /// Do not acquire while bridge_pending is true; returns FrameError::Fatal on direct presenters,
    /// size mismatch, concurrent frame, or prior failure.
    pub fn submit_bridge(
        &mut self,
        frame: Frame,
        mut encoder: wgpu::CommandEncoder,
    ) -> Result<(), FrameError> {
        self.refuse_closed()?;
        if frame.width != self.width || frame.height != self.height {
            return Err(FrameError::Fatal(
                "the GPU frame no longer matches the window size".to_owned(),
            ));
        }
        let (
            Target::SharedMemory {
                texture,
                readback,
                padded_stride,
                ..
            },
            None,
            Some(bridge),
        ) = (&self.target, &frame.surface_texture, &mut self.bridge)
        else {
            return Err(FrameError::Fatal(
                "the acquired GPU frame belongs to a different presentation path".to_owned(),
            ));
        };
        // The readback image may not be written while the worker reads it.
        bridge.admit()?;
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(*padded_stride),
                    rows_per_image: Some(frame.height),
                },
            },
            wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
        );
        bridge.hand_over(
            Readback {
                commands: encoder.finish(),
                buffer: readback.clone(),
                padded_stride: *padded_stride,
            },
            frame.width,
            frame.height,
            self.wake.clone(),
        )
    }

    /// Test support: hold the bridge worker on the next compatibility frame
    /// it is handed, until the hold is released or dropped. Nothing on a
    /// direct presenter, which has no worker.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_next_bridge_frame(&self) -> Option<BridgeHold> {
        self.bridge.as_ref()?;
        Some(self.bridge_gate.hold())
    }

    /// Test support: takes bridge worker completion once before dropping Presenter (None on direct
    /// or already taken); dropping either never blocks.
    /// To verify non-blocking close under a held frame, take this, drop Presenter, release the
    /// hold, then join to observe resource destruction.
    #[cfg(any(test, feature = "test-support"))]
    pub fn take_bridge_worker_completion(&mut self) -> Option<BridgeWorkerCompletion> {
        self.bridge.as_mut()?.take_worker_completion()
    }

    /// Have the bridge worker call `wake` each time it has finished, or
    /// failed to finish, a frame from [`Presenter::submit_bridge`]: a waker
    /// of the window loop, which then draws the window again.
    pub fn wake_with(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.wake = Some(Arc::new(wake));
    }

    pub fn bridge_pending(&mut self) -> bool {
        self.bridge.as_mut().is_some_and(|bridge| bridge.pending())
    }

    /// Whether the bridge worker has finished, or failed, a frame that
    /// [`Presenter::take_ready`] has not taken yet.
    pub fn bridge_finished(&mut self) -> bool {
        self.bridge.as_mut().is_some_and(|bridge| bridge.finished())
    }

    /// Takes the finished compatibility frame once (None while pending or if none submitted).
    /// Returns FrameError::Fatal once if the worker failed; the presenter cannot safely continue.
    pub fn take_ready(&mut self) -> Result<Option<ReadyFrame>, FrameError> {
        match &mut self.bridge {
            Some(bridge) => bridge.take(),
            None => Ok(None),
        }
    }

    /// Keep a frame from [`Presenter::take_ready`] that could not be shown —
    /// no frame of shared memory was free — for the next one, unless a newer
    /// frame has been finished since.
    pub fn keep_ready(&mut self, ready: ReadyFrame) {
        if let Some(bridge) = &mut self.bridge {
            bridge.keep(ready);
        }
    }
}

/// Only in footage-recorder builds (which run headless on a frame-paced clock) may production
/// constructors fall back to CPU Vulkan and always use shared memory.
/// Hardware adapters still come first.
const RECORDING: bool = cfg!(feature = "footage");

/// Shared adapter policy: hardware first (fastest first), then CPU Vulkan only when
/// allow_cpu_adapter is true.
/// Each candidate is checked against required features and limits, naming every refusal on failure.
fn open_device(
    instance: &wgpu::Instance,
    options: &Options,
    allow_cpu_adapter: bool,
) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), InitError> {
    let adapters = seeddesk_gpu::candidates(instance, allow_cpu_adapter);
    if adapters.is_empty() {
        return Err(InitError::no_adapter(
            if allow_cpu_adapter {
                "no Vulkan GPU was found"
            } else {
                "no hardware GPU was found for Vulkan rendering"
            }
            .to_owned(),
        ));
    }
    seeddesk_gpu::try_in_order(adapters, |adapter| {
        let info = adapter.get_info();
        let features = adapter.features();
        let limits = adapter.limits();
        if !features.contains(options.required_features) {
            return Err(format!("{} lacks required graphics features", info.name));
        }
        if !options.required_limits.check_limits(&limits) {
            return Err(format!(
                "{} does not meet the application's graphics limits",
                info.name
            ));
        }
        let descriptor = wgpu::DeviceDescriptor {
            label: Some(options.label.as_str()),
            required_features: options.required_features | (options.optional_features & features),
            required_limits: options.limits_for(&limits),
            memory_hints: options.memory_hints.clone(),
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&descriptor))
            .map_err(|error| format!("{} could not be opened: {error}", info.name))?;
        Ok((adapter, device, queue))
    })
    .map_err(InitError::initialization)
}

/// Windowless Vulkan device opened under Presenter's adapter policy; clones share one device for
/// concurrent workers.
/// Applies label, features, limits, and memory hints from Options; presentation options are
/// ignored.
#[derive(Clone)]
pub struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    _instance: wgpu::Instance,
}

// Workers open one and share it.
const _: fn() = || {
    fn shareable<T: Send + Sync>() {}
    shareable::<Offscreen>();
};

impl Offscreen {
    pub fn new(options: Options) -> Result<Self, InitError> {
        Self::open(options, RECORDING)
    }

    #[cfg(feature = "test-support")]
    pub fn for_test(options: Options) -> Result<Self, InitError> {
        Self::open(options, true)
    }

    fn open(options: Options, allow_cpu_adapter: bool) -> Result<Self, InitError> {
        let instance = vulkan_instance();
        let (adapter, device, queue) = open_device(&instance, &options, allow_cpu_adapter)?;
        let adapter_info = adapter.get_info();
        eprintln!(
            "application_gpu adapter={} pci={} presentation=offscreen",
            adapter_info.name, adapter_info.device_pci_bus_id,
        );
        Ok(Self {
            device,
            queue,
            adapter_info,
            _instance: instance,
        })
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }
}

/// Catches wgpu validation, internal, and OOM errors during make (which otherwise abort); discard T
/// on Err.
pub fn checked<T>(device: &wgpu::Device, make: impl FnOnce() -> T) -> Result<T, String> {
    let allocation = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let made = make();
    let refused = pollster::block_on(validation.pop());
    let failed = pollster::block_on(internal.pop());
    let exhausted = pollster::block_on(allocation.pop());
    match refused.or(failed).or(exhausted) {
        None => Ok(made),
        Some(error) => Err(error.to_string()),
    }
}

fn validate_shared_memory(
    canvas: &SharedMemory<'_>,
    width: u32,
    height: u32,
) -> Result<usize, FrameError> {
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|value| value.checked_mul(4))
        .ok_or_else(|| FrameError::Fatal("the GPU image is too wide".to_owned()))?;
    let needed = canvas
        .stride
        .checked_mul(height as usize)
        .ok_or_else(|| FrameError::Fatal("the CPU buffer is too large".to_owned()))?;
    if canvas.stride < row_bytes || canvas.bytes.len() < needed {
        return Err(FrameError::Fatal(
            "the CPU buffer is smaller than the GPU frame".to_owned(),
        ));
    }
    Ok(row_bytes)
}

fn vulkan_instance() -> wgpu::Instance {
    seeddesk_gpu::instance()
}

fn choose_format(
    formats: &[wgpu::TextureFormat],
    prefer_srgb: bool,
) -> Option<wgpu::TextureFormat> {
    formats
        .iter()
        .copied()
        .find(|format| format.is_srgb() == prefer_srgb)
        .or_else(|| formats.first().copied())
}

fn choose_alpha_mode(modes: &[wgpu::CompositeAlphaMode]) -> Option<wgpu::CompositeAlphaMode> {
    modes
        .iter()
        .copied()
        .find(|mode| *mode == wgpu::CompositeAlphaMode::Opaque)
        .or_else(|| modes.first().copied())
}

fn choose_present_mode(
    modes: &[wgpu::PresentMode],
    preferred: wgpu::PresentMode,
) -> Option<wgpu::PresentMode> {
    if modes.contains(&preferred) {
        Some(preferred)
    } else if modes.contains(&wgpu::PresentMode::Fifo) {
        Some(wgpu::PresentMode::Fifo)
    } else {
        modes.first().copied()
    }
}

fn validate_extent(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    shared_memory: bool,
) -> Result<(), FrameError> {
    validate_extent_limits(&device.limits(), width, height, shared_memory)
}

fn validate_extent_limits(
    limits: &wgpu::Limits,
    width: u32,
    height: u32,
    shared_memory: bool,
) -> Result<(), FrameError> {
    let maximum = limits.max_texture_dimension_2d;
    if width > maximum || height > maximum {
        return Err(FrameError::Fatal(format!(
            "the requested GPU image is {width} by {height}, but this device supports at most {maximum} pixels per side"
        )));
    }
    let (_, buffer_size) = shared_memory_layout(width, height)?;
    if shared_memory && buffer_size > limits.max_buffer_size {
        return Err(FrameError::Fatal(format!(
            "the shared-memory GPU image needs {buffer_size} bytes, but this device supports buffers up to {} bytes",
            limits.max_buffer_size
        )));
    }
    Ok(())
}

fn shared_memory_layout(width: u32, height: u32) -> Result<(u32, u64), FrameError> {
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| FrameError::Fatal("the GPU image is too wide".to_owned()))?;
    let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_stride = row_bytes
        .checked_add(alignment - 1)
        .map(|value| value / alignment * alignment)
        .ok_or_else(|| FrameError::Fatal("the GPU image row is too large".to_owned()))?;
    let buffer_size = u64::from(padded_stride)
        .checked_mul(u64::from(height))
        .ok_or_else(|| FrameError::Fatal("the GPU image is too large".to_owned()))?;
    Ok((padded_stride, buffer_size))
}

/// Creates the compatibility image and readback buffer with checked allocation since fitting device
/// limits does not guarantee memory.
/// Refusal returns FrameError::Fatal and retains nothing.
fn shared_memory_target(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
) -> Result<(wgpu::Texture, wgpu::TextureView, wgpu::Buffer, u32), FrameError> {
    let (padded_stride, buffer_size) = shared_memory_layout(width, height)?;
    let texture_label = format!("{label} shared-memory colour");
    let readback_label = format!("{label} shared-memory readback");
    let (texture, view, readback) = checked(device, || {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(texture_label.as_str()),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SHARED_MEMORY_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(readback_label.as_str()),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        (texture, view, readback)
    })
    .map_err(|refusal| {
        FrameError::Fatal(format!(
            "the GPU could not make room for a {width} by {height} {label} frame: {refusal}"
        ))
    })?;
    Ok((texture, view, readback, padded_stride))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_choices_respect_preferences_and_have_safe_fallbacks() {
        let formats = [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ];
        assert_eq!(
            choose_format(&formats, true),
            Some(wgpu::TextureFormat::Bgra8UnormSrgb)
        );
        assert_eq!(
            choose_format(&formats, false),
            Some(wgpu::TextureFormat::Rgba8Unorm)
        );
        assert_eq!(choose_format(&formats[..1], true), Some(formats[0]));
        assert_eq!(
            choose_alpha_mode(&[wgpu::CompositeAlphaMode::PreMultiplied]),
            Some(wgpu::CompositeAlphaMode::PreMultiplied)
        );
        assert_eq!(
            choose_present_mode(&[wgpu::PresentMode::Fifo], wgpu::PresentMode::Mailbox),
            Some(wgpu::PresentMode::Fifo)
        );
    }

    #[test]
    fn shared_memory_rows_are_aligned_and_overflow_is_rejected() {
        assert_eq!(shared_memory_layout(1, 3), Ok((256, 768)));
        assert!(shared_memory_layout(u32::MAX, 1).is_err());
        assert!(shared_memory_layout(1, u32::MAX).is_ok());

        let mut short_row = [0; 8];
        let canvas = SharedMemory::new(&mut short_row, 8);
        assert_eq!(
            validate_shared_memory(&canvas, 3, 1),
            Err(FrameError::Fatal(
                "the CPU buffer is smaller than the GPU frame".to_owned()
            ))
        );
        let mut short_canvas = [0; 11];
        let canvas = SharedMemory::new(&mut short_canvas, 12);
        assert!(validate_shared_memory(&canvas, 3, 1).is_err());

        let limits = wgpu::Limits {
            max_texture_dimension_2d: 8,
            max_buffer_size: 511,
            ..wgpu::Limits::default()
        };
        assert!(validate_extent_limits(&limits, 9, 1, false).is_err());
        assert!(validate_extent_limits(&limits, 2, 2, false).is_ok());
        assert!(validate_extent_limits(&limits, 2, 2, true).is_err());
    }

    #[test]
    fn the_adapter_buffer_size_is_asked_for_only_when_wanted_and_never_lowers_a_limit() {
        let adapter = wgpu::Limits {
            max_buffer_size: i32::MAX as u64,
            ..wgpu::Limits::default()
        };
        let plain = Options::new("plain");
        assert_eq!(plain.limits_for(&adapter), wgpu::Limits::default());
        let large = Options::new("large").adapter_buffer_size(true);
        assert_eq!(
            large.limits_for(&adapter),
            wgpu::Limits {
                max_buffer_size: i32::MAX as u64,
                ..wgpu::Limits::default()
            }
        );
        let asked = wgpu::Limits {
            max_buffer_size: u64::MAX,
            ..wgpu::Limits::default()
        };
        let higher = Options::new("higher")
            .required_limits(asked.clone())
            .adapter_buffer_size(true);
        assert_eq!(higher.limits_for(&adapter), asked);
    }

    #[test]
    fn a_refused_shader_is_answered_rather_than_ending_the_process() {
        let presenter = match Presenter::open(
            vulkan_instance(),
            None,
            Some("unit test has no Wayland surface".to_owned()),
            Options::new("GPU checked test"),
            true,
        ) {
            Ok(presenter) => presenter,
            Err(error) => panic!("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver: {error}"),
        };
        let device = presenter.device();
        let shader = |source: &'static str| {
            checked(device, || {
                device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("checked test"),
                    source: wgpu::ShaderSource::Wgsl(source.into()),
                })
            })
        };
        assert!(
            shader("@fragment fn main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }")
                .is_ok()
        );
        let refused = shader("fn main() -> u32 { return 1.5; }")
            .expect_err("a shader that returns a float as a whole number is refused");
        assert!(!refused.is_empty());
        // And the device goes on working afterwards.
        assert!(shader("fn main() -> u32 { return 1u; }").is_ok());
    }

    /// Uses an over-wide image to stand in for OOM and verify the refusal returns FrameError::Fatal
    /// (for software fallback) without aborting the process or breaking the device.
    #[test]
    fn a_compatibility_image_the_device_refuses_is_answered_as_fatal() {
        let presenter = match Presenter::open(
            vulkan_instance(),
            None,
            Some("unit test has no Wayland surface".to_owned()),
            Options::new("GPU refusal test"),
            true,
        ) {
            Ok(presenter) => presenter,
            Err(error) => panic!("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver: {error}"),
        };
        let device = presenter.device();
        let too_wide = device.limits().max_texture_dimension_2d.saturating_add(1);
        match shared_memory_target(device, "refusal test", too_wide, 1) {
            Err(FrameError::Fatal(refusal)) => {
                assert!(refusal.contains("could not make room"), "{refusal}");
            }
            Err(FrameError::Retry) => panic!("a refused image is not retried"),
            Ok(_) => panic!("an image wider than the device allows was made"),
        }
        assert!(shared_memory_target(device, "refusal test", 4, 4).is_ok());
    }

    #[test]
    fn a_vulkan_target_clears_and_reads_back_when_one_is_available() {
        let mut presenter = match Presenter::open(
            vulkan_instance(),
            None,
            Some("unit test has no Wayland surface".to_owned()),
            Options::new("GPU presenter test"),
            true,
        ) {
            Ok(presenter) => presenter,
            Err(error) => panic!("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver: {error}"),
        };
        let frame = presenter.acquire(3, 2).expect("acquire").expect("frame");
        let mut encoder =
            presenter
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("GPU presenter test clear"),
                });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("GPU presenter test clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: frame.view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 1.0,
                            g: 0.0,
                            b: 0.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        let mut pixels = vec![0; 3 * 2 * 4];
        presenter
            .submit(frame, encoder, Some(SharedMemory::new(&mut pixels, 12)))
            .expect("submit");
        assert_eq!(&pixels[..4], &[0, 0, 255, 255]);
        assert_eq!(&pixels[20..24], &[0, 0, 255, 255]);
        drop(presenter);
        let reported: Vec<(wgpu::AdapterInfo, u64)> =
            seeddesk_gpu::candidates(&vulkan_instance(), true)
                .iter()
                .map(|adapter| (adapter.get_info(), adapter.limits().max_buffer_size))
                .collect();
        let large = match Presenter::open(
            vulkan_instance(),
            None,
            Some("unit test has no Wayland surface".to_owned()),
            Options::new("GPU buffer limit test").adapter_buffer_size(true),
            true,
        ) {
            Ok(presenter) => presenter,
            Err(error) => panic!("the available GPU could not be initialized: {error}"),
        };
        let (_, own) = reported
            .iter()
            .find(|(info, _)| info == large.adapter_info())
            .expect("the chosen adapter is a candidate");
        assert_eq!(
            large.device().limits().max_buffer_size,
            (*own).max(wgpu::Limits::default().max_buffer_size)
        );
        drop(large);
        let impossible = Options::new("GPU limit refusal test").required_limits(wgpu::Limits {
            max_texture_dimension_2d: u32::MAX,
            ..wgpu::Limits::default()
        });
        let error = match Presenter::open(vulkan_instance(), None, None, impossible, true) {
            Ok(_) => panic!("an impossible texture limit was accepted"),
            Err(error) => error,
        };
        assert!(
            !error.adapter_missing(),
            "an available adapter's refusal must fail the fixture: {error}"
        );
    }

    /// An off-screen device draws and reads back like a presenter's, and
    /// refuses options no adapter meets in the presenter's words.
    #[test]
    fn an_offscreen_device_draws_and_reads_back() {
        let offscreen = match Offscreen::open(Options::new("GPU offscreen test"), true) {
            Ok(offscreen) => offscreen,
            Err(error) => panic!("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver: {error}"),
        };
        let shared = offscreen.clone();
        let worker = std::thread::spawn(move || {
            let device = shared.device();
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("GPU offscreen test"),
                size: wgpu::Extent3d {
                    width: 2,
                    height: 2,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("GPU offscreen test readback"),
                size: u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * 2,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("GPU offscreen test"),
            });
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("GPU offscreen test clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.0,
                                g: 1.0,
                                b: 0.0,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
                        rows_per_image: Some(2),
                    },
                },
                texture.size(),
            );
            shared.queue().submit([encoder.finish()]);
            let slice = readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |mapped| {
                mapped.expect("the readback maps");
            });
            device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("the device finishes");
            let bytes = slice.get_mapped_range().expect("the readback is mapped");
            let row = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
            [bytes[..4].to_vec(), bytes[row + 4..row + 8].to_vec()]
        });
        let pixels = worker.join().expect("a worker renders on a shared device");
        assert_eq!(pixels, [vec![0, 255, 0, 255], vec![0, 255, 0, 255]]);

        let impossible = Options::new("GPU offscreen limit test").required_limits(wgpu::Limits {
            max_texture_dimension_2d: u32::MAX,
            ..wgpu::Limits::default()
        });
        let error = match Offscreen::open(impossible, true) {
            Ok(_) => panic!("an impossible texture limit was accepted"),
            Err(error) => error,
        };
        assert!(!error.adapter_missing(), "{error}");
        assert!(error.to_string().contains("graphics limits"), "{error}");
    }

    #[test]
    fn a_production_offscreen_device_is_never_cpu_vulkan() {
        let hardware = seeddesk_gpu::candidates(&vulkan_instance(), false);
        match Offscreen::new(Options::new("GPU offscreen policy test")) {
            Ok(offscreen) => assert_ne!(
                offscreen.adapter_info().device_type,
                wgpu::DeviceType::Cpu,
                "production opened CPU Vulkan"
            ),
            Err(error) if hardware.is_empty() => {
                assert!(error.adapter_missing(), "{error}");
                assert_eq!(
                    error.to_string(),
                    "no hardware GPU was found for Vulkan rendering"
                );
            }
            Err(error) => assert!(!error.adapter_missing(), "{error}"),
        }
    }
}
