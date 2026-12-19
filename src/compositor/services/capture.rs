use super::*;

/// Bound concurrent still encoders independently of admitted capture streams.
pub(super) const MAX_PENDING_CAPTURE_IMAGES: usize = 4;

#[path = "capture_sampling.rs"]
mod sampling;

/// Check the actual RGBA allocation representation before asking a renderer
/// for storage. Multiplication must remain safe even for a refused request.
pub(super) fn capture_rgba_bytes(width: i32, height: i32) -> Result<usize> {
    let bytes = usize::try_from(width)
        .ok()
        .filter(|width| *width != 0)
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .filter(|height| *height != 0)
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|bytes| *bytes <= isize::MAX as usize)
        .context("capture RGBA allocation is not representable")?;
    Ok(bytes)
}

/// Resolves a fixed-shape window stream's current position: movement is accepted because window
/// identity is the source, whereas size changes are refused since a raw stream cannot announce a
/// new shape mid-stream.
pub(super) fn fixed_window_capture_region(current: Rect, initial: Rect) -> Result<Rect> {
    if current.width != initial.width || current.height != initial.height {
        bail!(
            "window shape changed from {}x{} to {}x{}",
            initial.width,
            initial.height,
            current.width,
            current.height
        );
    }
    Ok(current)
}

pub(super) fn overlapping_area(region: Rect, output: Rect) -> i64 {
    let width = i64::from(region.right().min(output.right())) - i64::from(region.x.max(output.x));
    let height =
        i64::from(region.bottom().min(output.bottom())) - i64::from(region.y.max(output.y));
    if width <= 0 || height <= 0 {
        0
    } else {
        width * height
    }
}

/// Clamp edges to scanout bounds and keep >=1px; dividing/multiplying by fractional render scale
/// can overshoot or collapse.
pub(super) fn capture_crop(
    region: Rect,
    origin: Rect,
    scanout: SmithaySize<i32, BufferCoord>,
    scale: f64,
) -> SmithayRectangle<i32, BufferCoord> {
    let physical = |value: i32| (f64::from(value) * scale).round() as i32;
    let left = physical(region.x - origin.x).clamp(0, scanout.w - 1);
    let top = physical(region.y - origin.y).clamp(0, scanout.h - 1);
    SmithayRectangle::new(
        SmithayPoint::from((left, top)),
        SmithaySize::from((
            physical(region.width).clamp(1, scanout.w - left),
            physical(region.height).clamp(1, scanout.h - top),
        )),
    )
}

/// One desktop rectangle composed onto its own grid; readback copies once from the renderer mapping
/// straight into `P` (`Vec<u8>` or shared bytes for a held frame, avoiding a second copy).
pub(super) struct ComposedRegion<P = Vec<u8>> {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) displays: usize,
    /// Top-down 8-bit RGBA, 4 bytes per pixel.
    pub(super) pixels: P,
}

pub(super) trait ReadbackPixels: From<Vec<u8>> + for<'a> From<&'a [u8]> {}

impl<P: From<Vec<u8>> + for<'a> From<&'a [u8]>> ReadbackPixels for P {}

fn held_desktop_image(id: String, composed: ComposedRegion<Arc<[u8]>>) -> Arc<RasterImage> {
    Arc::new(RasterImage {
        id,
        width: composed.width,
        height: composed.height,
        pixels: composed.pixels,
    })
}

/// Fit the entire current source on the negotiated canvas, preserving aspect
/// ratio. The padding is opaque black and never samples outside that source.
pub(super) fn capture_canvas_picture(source: (i32, i32), canvas: (i32, i32)) -> Rect {
    let factor =
        (f64::from(canvas.0) / f64::from(source.0)).min(f64::from(canvas.1) / f64::from(source.1));
    let width = (f64::from(source.0) * factor).round() as i32;
    let height = (f64::from(source.1) * factor).round() as i32;
    let width = width.clamp(1, canvas.0);
    let height = height.clamp(1, canvas.1);
    Rect {
        x: (canvas.0 - width) / 2,
        y: (canvas.1 - height) / 2,
        width,
        height,
    }
}

fn fit_capture_target(
    renderer: &mut GlesRenderer,
    source: rendering::managed::SceneTexture,
    canvas: (i32, i32),
) -> Result<rendering::managed::SceneTexture> {
    let size = source.size();
    if (size.w, size.h) == canvas {
        return Ok(source);
    }
    let picture = capture_canvas_picture((size.w, size.h), canvas);
    let mut target = rendering::managed::allocate(
        renderer,
        SmithaySize::from(canvas),
        rendering::linear::WorkingRole::Scene,
    )
    .context("allocate the negotiated capture canvas")?;
    let mut framebuffer = renderer.bind(target.native_mut())?;
    let mut frame = renderer.render(&mut framebuffer, canvas.into(), Transform::Normal)?;
    let full = SmithayRectangle::from_size(canvas.into());
    frame.clear([0.0, 0.0, 0.0, 1.0].into(), &[full])?;
    source.draw(
        &mut frame,
        SmithayRectangle::from_size(size.to_f64()),
        SmithayRectangle::new(
            (picture.x, picture.y).into(),
            (picture.width, picture.height).into(),
        ),
        &[full],
        &[],
        Transform::Normal,
        1.0,
        Some(TextureFilter::Linear),
    )?;
    drop(frame.finish()?);
    drop(framebuffer);
    Ok(target)
}

fn remap_capture_chrome(
    chrome: &[SolidSceneElement],
    initial: Rect,
    current: Rect,
) -> Result<Vec<SolidSceneElement>> {
    let unit = i64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    let coordinate = |value: i32, before: i32, after: i32, old_extent: i32, new_extent: i32| {
        i32::try_from(
            (i128::from(value) - i128::from(before) * i128::from(unit)) * i128::from(new_extent)
                / i128::from(old_extent)
                + i128::from(after) * i128::from(unit),
        )
        .context("the resized window decoration exceeds scene precision")
    };
    chrome
        .iter()
        .map(|element| {
            let mut element = element.clone();
            let r = &mut element.rectangle;
            r.x = coordinate(r.x, initial.x, current.x, initial.width, current.width)?;
            r.y = coordinate(r.y, initial.y, current.y, initial.height, current.height)?;
            r.width = i32::try_from(
                i64::from(r.width) * i64::from(current.width) / i64::from(initial.width),
            )
            .context("the resized decoration width exceeds scene precision")?
            .max(1);
            r.height = i32::try_from(
                i64::from(r.height) * i64::from(current.height) / i64::from(initial.height),
            )
            .context("the resized decoration height exceeds scene precision")?
            .max(1);
            Ok(element)
        })
        .collect()
}

struct RegisteredCaptureStart {
    monitor_output: Option<Output>,
    capture: u64,
    application_id: String,
    source: DesktopCaptureSource,
    cursor_mode: DesktopCaptureCursorMode,
    scale_percent: u32,
    frames_per_second: u32,
    first: ComposedRegion,
    serial: u64,
    announce: bool,
}

/// Admission remains owned while its account program is being prepared.
/// Cancelling also closes an outstanding root request in the launch worker.
pub(super) struct PendingCaptureStart {
    cancel: Arc<seeddesk_wait::Flag>,
}
impl PendingCaptureStart {
    pub(super) fn new(cancel: Arc<seeddesk_wait::Flag>) -> Self {
        Self { cancel }
    }
}

#[derive(Clone, Debug)]
pub(super) struct HeldDesktopOutput {
    display: String,
    rectangle: Rect,
    scale_percent: u32,
    grid: scene::OutputGrid,
    orientation: DisplayOrientation,
    incarnation: u64,
}

/// Immutable per-display scanout pixels backing a declarative [`HeldDesktopFrame`], decoupling the
/// generation from framebuffer memory while `outputs` preserves the scale rules for later crops.
#[derive(Debug)]
pub(super) struct HeldDesktopPixels {
    pub(super) frame: u64,
    pub(super) revision: u64,
    outputs: Vec<HeldDesktopOutput>,
    pub(super) rasters: Vec<RasterSceneElement>,
    background_rgba: [u8; 4],
}

/// Policy which varies between a local client-area capture and an
/// application-approved whole-window capture while both use the same isolated
/// compositor path.
struct WindowCaptureOptions<'a> {
    controlled: bool,
    include_popups: bool,
    chrome: &'a [SolidSceneElement],
    cursor_mode: DesktopCaptureCursorMode,
    application_capture: bool,
    continuous: bool,
}

/// Small queue depth (3 uncompressed frames) to absorb brief encoder stalls without letting
/// recordings accumulate stale frames; slower streams repeat a frame instead.
const CAPTURE_QUEUE_FRAMES: usize = 3;
/// A live application's descriptor may stall off-thread only briefly. The
/// queue absorbs shorter pauses; after this the stream ends rather than
/// retaining an indefinitely blocked capability.
const CAPTURE_DESCRIPTOR_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Pipe write poll interval: long enough that recording is paced by the encoder rather than this
/// wait, short enough that Stop and the lock curtain do not stall noticeably.
const CAPTURE_SINK_WAIT: Duration = Duration::from_millis(20);
/// Stop a finalizer only after this long without reported progress. Total
/// finishing time follows the recording's content, with no fixed deadline.
pub(super) const CAPTURE_SINK_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Total time Lock waits for capture helpers to close sound sources before forcing exit; normal
/// recorders report closed within tens of ms and finish writing their file afterward.
pub(super) const CAPTURE_EXCLUSIVE_FINALIZATION_TIMEOUT: Duration = Duration::from_secs(10);
/// Kept under systemd TimeoutStopSec so the broker stops encoders cleanly before cgroup kill.
pub(super) const CAPTURE_SESSION_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const CAPTURE_DESTINATION_WRITE: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.capture_destination_write");
const BACKGROUND_JOB_EXIT: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.background_job_exit");
const CAPTURE_SINK_EXIT: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.capture_sink_exit");
/// Capture writers closing their sources before the session is protected.
pub(super) const CAPTURE_FINALIZATION: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.capture_finalization");
const CAPTURE_SESSION_SHUTDOWN: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.capture_session_shutdown");

pub(super) struct CaptureFrame {
    /// Wall-clock frame index from stream start: fixed-rate recorders repeat across gaps without
    /// broker bursts, while live portal sinks use it for accounting and timestamp only arriving
    /// frames.
    index: u64,
    pixels: Arc<Vec<u8>>,
}

pub(super) struct FinishedCapture {
    capture: u64,
    frames: u64,
    outcome: DesktopCaptureOutcome,
    audio_lost: Vec<DesktopCaptureAudioLoss>,
    complete: bool,
}

pub(super) struct FinishedBackgroundJob {
    pub(super) job: u64,
    pub(super) outcome: BackgroundJobOutcome,
}

pub(super) struct BackgroundJob {
    pub(super) job: u64,
    pub(super) application_id: String,
    pub(super) cancel: Arc<seeddesk_wait::Flag>,
    pub(super) worker: Option<seeddesk_wait::Thread<()>>,
}

/// Tracks restart backoff and consecutive immediate exits for an app's session-scoped background
/// half, preventing an infinite restart spin when startup repeatedly fails.
pub(super) struct BackgroundHalfHistory {
    /// When the last one was started. It is both what the delay before the
    /// next start is measured from and what says how long the standing one
    /// has lasted when it ends.
    pub(super) started: Instant,
    pub(super) running: bool,
    /// Consecutive premature exits; reset once a half outlasts the settled threshold because a late
    /// crash is not a startup failure.
    pub(super) brief_endings: u32,
    pub(super) abandoned: Option<&'static str>,
    pub(super) repository: Option<String>,
    /// The broker ended the standing one on purpose, because its repository
    /// is no longer listed: its ending is no failure.
    pub(super) stopping: bool,
    /// The broker ended the standing one on purpose, because the HID devices
    /// its sandbox was given are no longer the ones plugged in: its ending is
    /// no failure, and another is started at once with what is there now.
    pub(super) replacing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackgroundHalfNext {
    Again,
    Stop(&'static str),
}

impl BackgroundHalfHistory {
    pub(super) fn started(now: Instant) -> Self {
        Self {
            started: now,
            running: false,
            brief_endings: 0,
            abandoned: None,
            repository: None,
            stopping: false,
            replacing: false,
        }
    }

    /// Records that the one the broker ended on purpose is over. It counts as
    /// no ending of its own: nothing about it says the program cannot run, so
    /// it is started again once registered again, after the ordinary delay.
    pub(super) fn stopped(&mut self) {
        self.running = false;
        self.stopping = false;
        self.replacing = false;
    }

    /// Records a half ending and returns the restart decision; `status = None` means waiting failed
    /// and counts as a non-clean failure.
    pub(super) fn ended(
        &mut self,
        status: Option<ExitStatus>,
        lasted: Duration,
    ) -> BackgroundHalfNext {
        self.running = false;
        if lasted >= BACKGROUND_HALF_SETTLED {
            self.brief_endings = 0;
        } else {
            self.brief_endings = self.brief_endings.saturating_add(1);
        }
        // Clean exit (0) means work is done (e.g., an `apps/` measurement singleton finding another
        // instance already running), so do not restart.
        let next = if status.is_some_and(|status| status.success()) {
            BackgroundHalfNext::Stop("it ended successfully, which is a program saying it is done")
        } else if self.brief_endings >= MAX_BRIEF_BACKGROUND_HALF_ENDINGS {
            BackgroundHalfNext::Stop("it ended almost at once, attempt after attempt")
        } else {
            BackgroundHalfNext::Again
        };
        if let BackgroundHalfNext::Stop(reason) = next {
            self.abandoned = Some(reason);
        }
        next
    }

    pub(super) fn could_not_start(&mut self) -> BackgroundHalfNext {
        self.ended(None, Duration::ZERO)
    }

    pub(super) fn next_start(&self) -> Option<Instant> {
        (!self.running && self.abandoned.is_none())
            .then(|| self.started + BACKGROUND_HALF_RESTART_DELAY)
    }

    pub(super) fn due(&self, now: Instant) -> bool {
        !self.running
            && self.abandoned.is_none()
            && now.saturating_duration_since(self.started) >= BACKGROUND_HALF_RESTART_DELAY
    }
}

/// Launched job not yet owned by a waiter thread; dropping it kills/reaps the process and reclaims
/// its runtime directory so thread-creation failure cannot orphan a media helper.
pub(super) struct PendingBackgroundJob {
    pub(super) child: Option<crate::spawner::LaunchChild>,
    pub(super) socket_guard: Option<ApplicationSocketGuard>,
    pub(super) runtime_directory: Option<PathBuf>,
    pub(super) _sandbox_guard: Option<application_sandbox::AppSandboxGuard>,
}

/// A capture helper not yet owned by its writer thread. If thread creation
/// fails, dropping the closure stops the private process group instead of
/// orphaning an encoder which still has audio inputs open.
struct PendingCaptureSink {
    sink: Option<ChildStdin>,
    child: Option<crate::spawner::LaunchChild>,
}

impl Drop for PendingCaptureSink {
    fn drop(&mut self) {
        self.sink = None;
        if let Some(child) = self.child.take() {
            terminate_child_process_group(child, "unstarted capture writer");
        }
    }
}

impl Drop for PendingBackgroundJob {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            terminate_child_process_group(child, "unstarted background job");
        }
        self.socket_guard = None;
        if let Some(runtime_directory) = self.runtime_directory.take() {
            remove_application_runtime_directory(&runtime_directory);
        }
    }
}

pub(super) struct FinishedImageCapture {
    capture: u64,
    width: u32,
    height: u32,
    outcome: DesktopCaptureOutcome,
}

pub(super) struct ActiveImageCapture {
    request: u64,
    application_instance: DesktopApplicationInstance,
    cancelled: Arc<AtomicBool>,
    /// Reuses the retained source's sole output-lifetime authority. Live stills
    /// have no retained source; native crops revalidate this at completion.
    held_source: Option<HeldDesktopOutput>,
}

pub(super) struct CaptureStream {
    pub(super) capture: u64,
    pub(super) application_id: String,
    /// Present only for a service-descriptor destination, so the broker can
    /// close it at the exact launch boundary without confusing two instances
    /// of the same registered application.
    pub(super) service_instance: Option<DesktopApplicationInstance>,
    pub(super) source: DesktopCaptureSource,
    /// The exact native output lifetime. Reusing its connector name after
    /// destruction never transfers an existing approval to the replacement.
    pub(super) monitor_output: Option<Output>,
    pub(super) cursor_mode: DesktopCaptureCursorMode,
    pub(super) scale_percent: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) frames_per_second: u32,
    pub(super) interval: Duration,
    pub(super) composed_in: Duration,
    /// Wall-clock start and blackout duration: local recordings retain wall-clock time by repeating
    /// the last frame, whereas live portal streams pause instead of sending stale pixels while
    /// their VT is hidden.
    pub(super) started: Instant,
    pub(super) blackout: Duration,
    /// Frames the stream has accounted for, which is the index its next
    /// composed frame takes at the earliest.
    pub(super) frames: u64,
    pub(super) timer: Option<RegistrationToken>,
    /// Dropped to end the stream, which is what closes the consuming
    /// program's standard input and lets it finish its file.
    pub(super) frames_out: Option<mpsc::SyncSender<CaptureFrame>>,
    /// Set before dropping `frames_out`; the writer checks it between short nonblocking pipe writes
    /// so stopping never drains queued frames behind a stalled encoder holding audio open.
    pub(super) stopping: Arc<AtomicBool>,
    /// The thread handing frames over, kept so that a session stopping while
    /// a recording runs can wait a bounded moment for the file to be finished
    /// rather than exiting out from under it.
    pub(super) writer: Option<seeddesk_wait::Thread<()>>,
    /// Shared status reported by the recorder while the writer thread finishes
    /// its file off the event loop, including confirmation that every sound
    /// source has exited.
    pub(super) progress: Option<Arc<CaptureProgress>>,
    pub(super) runtime_directory: Option<PathBuf>,
    /// Kept for exactly as long as the encoder process whose child handle the
    /// writer owns. Capture sinks normally make no X connection, but they are
    /// registered launches and receive the same fail-closed boundary.
    pub(super) _socket_guard: Option<ApplicationSocketGuard>,
    /// The newest pixels successfully composed, retained once so a temporary
    /// scanout blackout can carry time without reading any hidden/new frame.
    pub(super) last_frame: Arc<Vec<u8>>,
    /// The registered helper leads a private process group, inherited by its
    /// encoder. Lock and timeout can therefore stop every audio connection,
    /// including a child the helper has not yet reaped.
    pub(super) process_group: Option<u32>,
    /// Set before closing the frame queue when the source itself disappeared
    /// or changed shape.  A deliberate generation stop leaves it clear.
    pub(super) failed: Arc<AtomicBool>,
    /// Portal descriptor sinks discard queued frames when consent is revoked;
    /// file-producing local recorders still drain what they already accepted.
    pub(super) discard_queued: Arc<seeddesk_wait::Flag>,
}

impl CaptureStream {
    fn reported(&self) -> DesktopCapture {
        DesktopCapture {
            capture: self.capture,
            width: self.width,
            height: self.height,
            frames_per_second: self.frames_per_second,
            source: self.source.identity(),
            cursor_mode: self.cursor_mode,
            scale_percent: self.scale_percent,
            application_instance: self.service_instance,
            frames: self.frames,
        }
    }

    /// Nonblocking offer to the stream writer so a stalled encoder never blocks the compositor
    /// event loop; dropped frames are repeated by file encoders or omitted by live portal
    /// producers.
    fn hand_over(&mut self, frame: CaptureFrame) -> bool {
        let Some(frames_out) = self.frames_out.as_ref() else {
            return false;
        };
        match frames_out.try_send(frame) {
            Ok(()) => {
                performance::recorder().increment(Counter::CaptureFramesStreamed);
                true
            }
            Err(mpsc::TrySendError::Full(_)) => {
                performance::recorder().increment(Counter::CaptureFramesDropped);
                true
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }

    /// Returns the frame index at `now` minus paused blackout time, clamped at `self.frames` so a
    /// clock step never rewrites already-handed-over indices.
    pub(super) fn frame_index_at(&self, now: Instant) -> u64 {
        let running = now
            .saturating_duration_since(self.started)
            .saturating_sub(self.blackout);
        let elapsed = u64::try_from(running.as_micros()).unwrap_or(u64::MAX);
        let interval = self.interval_micros();
        (elapsed / interval).max(self.frames)
    }

    /// Clamps to composed_in when composition exceeds interval so slow capture cannot starve the
    /// event loop.
    pub(super) fn next_frame_deadline(&self, now: Instant) -> Instant {
        let from = if self.composed_in > self.interval {
            now.checked_add(self.composed_in).unwrap_or(now)
        } else {
            now
        };
        let running = from.saturating_duration_since(self.started);
        let elapsed = u64::try_from(running.as_micros()).unwrap_or(u64::MAX);
        let interval = self.interval_micros();
        let due = (elapsed / interval)
            .saturating_add(1)
            .saturating_mul(interval);
        self.started
            .checked_add(Duration::from_micros(due))
            .unwrap_or(now)
    }

    /// This stream's frame interval in whole microseconds, never zero: it
    /// divides a clock in both of the calls above.
    fn interval_micros(&self) -> u64 {
        u64::try_from(self.interval.as_micros())
            .unwrap_or(u64::MAX)
            .max(1)
    }
}

/// Off-event-loop frame writer: a stalled consumer pipe must only repeat a frame for that stream,
/// never stall the compositor.
enum CaptureSink {
    Registered(Box<PendingCaptureSink>),
    Descriptor(File),
}

impl CaptureSink {
    fn prepare(&mut self) -> io::Result<()> {
        match self {
            Self::Registered(pending) => set_nonblocking_pipe(
                pending
                    .sink
                    .as_ref()
                    .expect("a pending capture sink owns its input"),
            ),
            Self::Descriptor(_) => Ok(()),
        }
    }

    /// Writes one frame and returns whether revocation interrupted it; both file encoders
    /// (nonblocking writes) and live app descriptors (short poll) check stop/revocation promptly so
    /// audio sources close.
    fn write_frame(
        &mut self,
        pixels: &[u8],
        stopping: &AtomicBool,
        discard_queued: &seeddesk_wait::Flag,
    ) -> io::Result<bool> {
        match self {
            Self::Registered(pending) => write_capture_frame(
                pending
                    .sink
                    .as_mut()
                    .expect("a pending capture sink owns its input"),
                pixels,
                stopping,
            ),
            Self::Descriptor(file) => write_live_capture_frame(file, pixels, discard_queued),
        }
    }

    fn finish(mut self, capture: u64, progress: &CaptureProgress) -> bool {
        match self {
            Self::Registered(ref mut pending) => {
                let input = pending
                    .sink
                    .take()
                    .expect("a pending capture sink owns its input");
                let mut child = pending
                    .child
                    .take()
                    .expect("a pending capture sink owns its child");
                drop(input);
                wait_for_capture_sink(capture, &mut child, progress)
            }
            Self::Descriptor(ref mut file) => {
                let _ = file;
                true
            }
        }
    }
}

pub(super) fn write_live_capture_frame(
    destination: &mut File,
    pixels: &[u8],
    revoked: &seeddesk_wait::Flag,
) -> io::Result<bool> {
    let bound = CAPTURE_DESTINATION_WRITE.within(CAPTURE_DESCRIPTOR_WRITE_TIMEOUT);
    write_live_capture_frame_with(destination, pixels, revoked, |watched| {
        seeddesk_wait::first_readiness(watched, &bound)
    })
}

pub(super) fn write_live_capture_frame_with(
    destination: &mut File,
    mut pixels: &[u8],
    revoked: &seeddesk_wait::Flag,
    mut readiness: impl FnMut(
        &[(std::os::fd::BorrowedFd<'_>, seeddesk_wait::Interest)],
    ) -> io::Result<Option<(usize, seeddesk_wait::Readiness)>>,
) -> io::Result<bool> {
    while !pixels.is_empty() {
        if revoked.is_raised() {
            return Ok(false);
        }
        match destination.write(pixels) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "application capture destination accepted no frame bytes",
                ));
            }
            Ok(written) => pixels = &pixels[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                // Room in the destination, or revocation, whichever comes
                // first: a revoked stream is never held by a full pipe.
                let watched = [
                    (destination.as_fd(), seeddesk_wait::Interest::Writable),
                    (revoked.as_fd(), seeddesk_wait::Interest::Readable),
                ];
                match readiness(&watched)? {
                    None => {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "application capture destination stayed full",
                        ));
                    }
                    Some((0, readiness)) if readiness.ended() && !readiness.writable() => {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "application capture destination closed",
                        ));
                    }
                    Some(_) => {}
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Read the helper's fixed-shape status protocol incrementally. Other stdout
/// is ignored without buffering arbitrary helper output in the broker.
#[cfg(test)]
pub(super) fn read_capture_audio_reports(
    input: impl Read,
    report: impl FnMut(DesktopCaptureAudioLoss),
) -> Vec<DesktopCaptureAudioLoss> {
    read_capture_reports(input, report, |_| {})
}
pub(super) fn read_capture_reports(
    mut input: impl Read,
    mut report: impl FnMut(DesktopCaptureAudioLoss),
    mut status: impl FnMut(CaptureFinishStatus),
) -> Vec<DesktopCaptureAudioLoss> {
    const MAX_STATUS_LINE: usize = 256; // two source tags and a u64 timestamp
    let mut losses = Vec::<DesktopCaptureAudioLoss>::new();
    let mut line = Vec::new();
    let mut oversized = false;
    let mut chunk = [0; 1024];
    loop {
        let count = match input.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for byte in &chunk[..count] {
            if *byte == b'\n' {
                if !oversized {
                    if let Ok(update) = serde_json::from_slice::<CaptureFinishStatus>(&line) {
                        status(update);
                    }
                    if let Ok(loss) = serde_json::from_slice::<DesktopCaptureAudioLoss>(&line) {
                        if !losses.iter().any(|previous| previous.source == loss.source) {
                            losses.push(loss);
                            report(loss);
                        }
                    }
                }
                line.clear();
                oversized = false;
            } else if !oversized {
                if line.len() == MAX_STATUS_LINE {
                    line.clear();
                    oversized = true;
                } else {
                    line.push(*byte);
                }
            }
        }
    }
    losses
}

#[allow(clippy::too_many_arguments)]
fn run_capture_writer(
    capture: u64,
    frames_in: &mpsc::Receiver<CaptureFrame>,
    mut sink: CaptureSink,
    stopping: &AtomicBool,
    failed: &AtomicBool,
    discard_queued: &seeddesk_wait::Flag,
    progress: &Arc<CaptureProgress>,
    finished: &channel::Sender<FinishedCapture>,
) {
    let status_output = match &mut sink {
        CaptureSink::Registered(pending) => {
            pending.child.as_mut().and_then(|child| child.stdout.take())
        }
        CaptureSink::Descriptor(_) => None,
    };
    let report = finished.clone();
    let reported_progress = Arc::clone(progress);
    let status_reader = status_output.map(|output| {
        thread::spawn(move || {
            read_capture_reports(
                output,
                |loss| {
                    let _ = report.send(FinishedCapture {
                        capture,
                        frames: 0,
                        outcome: DesktopCaptureOutcome::Completed,
                        audio_lost: vec![loss],
                        complete: false,
                    });
                },
                |status| reported_progress.report(status),
            )
        })
    });
    let mut written = 0_u64;
    let mut broken = sink.prepare().err();
    while let Ok(frame) = frames_in.recv() {
        if stopping.load(Ordering::Acquire) || discard_queued.is_raised() || broken.is_some() {
            break;
        }
        match sink.write_frame(&frame.pixels, stopping, discard_queued) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => {
                broken = Some(error);
                break;
            }
        }
        written = frame.index.saturating_add(1).max(written + 1);
    }
    if let Some(error) = &broken {
        error!(
            event = "capture_stream_write_failed",
            capture,
            frames = written,
            %error,
            "the program consuming this stream stopped reading it"
        );
    }
    let exited = sink.finish(capture, progress);
    let audio_lost = status_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    let kept = *progress.failure.lock().unwrap();
    let outcome = if let Some(reason) = kept {
        DesktopCaptureOutcome::Kept { reason }
    } else if broken.is_none() && exited && !failed.load(Ordering::Acquire) {
        DesktopCaptureOutcome::Completed
    } else {
        DesktopCaptureOutcome::Failed
    };
    if finished
        .send(FinishedCapture {
            capture,
            frames: written,
            outcome,
            audio_lost,
            complete: true,
        })
        .is_err()
    {
        warn!(
            event = "capture_stream_completion_undeliverable",
            capture, "the session ended before this stream could report itself"
        );
    }
}

/// Sets `O_NONBLOCK` on the capture pipe so a stalled encoder cannot hang `write_all` with opted-in
/// audio open; full pipes are waited out interruptibly in [`write_capture_frame`].
fn set_nonblocking_pipe(sink: &ChildStdin) -> io::Result<()> {
    let descriptor = sink.as_raw_fd();
    // SAFETY: `descriptor` belongs to the live pipe. These commands read and
    // replace only its file-status flags.
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Polls `descriptor` for `POLLOUT` up to `timeout`, returning on timeout or `EINTR` so the caller
/// can re-check its stop flag.
pub(super) fn wait_for_capture_pipe(descriptor: RawFd, timeout: Duration) -> io::Result<bool> {
    let mut waited = libc::pollfd {
        fd: descriptor,
        events: libc::POLLOUT,
        revents: 0,
    };
    // div_ceil prevents sub-millisecond timeouts from rounding down to 0ms and busy-spinning poll.
    let wait_millis = i32::try_from(timeout.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
    // SAFETY: one initialized `pollfd` is described, and the descriptor in it
    // is owned by the caller's sink for the whole of this call.
    let ready = unsafe { libc::poll(&mut waited, 1, wait_millis) };
    if ready < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(ready > 0)
}

/// Capture pipes use `O_NONBLOCK` + fd writability wait rather than fixed sleeps: multi-MB desktop
/// frames write in small chunks, where a fixed sleep per chunk caps throughput to single-digit fps.
pub(super) trait CapturePipe: Write {
    fn wait_writable(&self, timeout: Duration) -> io::Result<()>;
}

impl CapturePipe for ChildStdin {
    fn wait_writable(&self, timeout: Duration) -> io::Result<()> {
        wait_for_capture_pipe(self.as_raw_fd(), timeout).map(|_| ())
    }
}

/// Writes one raw frame in cancellable pieces. `false` means Stop or Lock
/// arrived; the caller closes the pipe without writing the remainder.
pub(super) fn write_capture_frame(
    sink: &mut impl CapturePipe,
    frame: &[u8],
    stopping: &AtomicBool,
) -> io::Result<bool> {
    let mut written = 0;
    while written < frame.len() {
        if stopping.load(Ordering::Acquire) {
            return Ok(false);
        }
        match sink.write(&frame[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "capture sink accepted no bytes",
                ));
            }
            Ok(bytes) => written += bytes,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                sink.wait_writable(CAPTURE_SINK_WAIT)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Waits for a noninteractive helper off the compositor loop; stdout/stderr are discarded at launch
/// because helper diagnostics can contain filenames or audio-device labels forbidden in the
/// content-free broker log.
pub(super) fn run_background_job(
    job: u64,
    mut pending: PendingBackgroundJob,
    timeout: Duration,
    cancel: &seeddesk_wait::Flag,
    finished: &channel::Sender<FinishedBackgroundJob>,
) {
    let mut child = pending.child.take().expect("a pending job owns its child");
    let socket_guard = pending
        .socket_guard
        .take()
        .expect("a pending job owns its socket guard");
    let runtime_directory = pending
        .runtime_directory
        .take()
        .expect("a pending job owns its runtime directory");
    let outcome = wait_for_background_job(&mut child, timeout, cancel);
    drop(socket_guard);
    remove_application_runtime_directory(&runtime_directory);
    if finished
        .send(FinishedBackgroundJob { job, outcome })
        .is_err()
    {
        warn!(
            event = "background_job_completion_undeliverable",
            job, "the session ended before this job could report itself"
        );
    }
}

pub(super) fn wait_for_background_job(
    child: &mut impl crate::spawner::ManagedChild,
    timeout: Duration,
    cancel: &seeddesk_wait::Flag,
) -> BackgroundJobOutcome {
    let process_group = child.id();
    let bound = BACKGROUND_JOB_EXIT.within(timeout);
    let Ok(exited) = crate::spawner::ManagedChild::pidfd(child) else {
        kill_child_process_group(process_group);
        let _ = child.kill();
        let _ = child.wait();
        return BackgroundJobOutcome::Failed;
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // A bounded helper must not turn a successful leader exit into
                // an unbounded descendant. Proper helpers wait for their own
                // children, so this is normally a no-op.
                kill_child_process_group(process_group);
                return if status.success() {
                    BackgroundJobOutcome::Completed
                } else {
                    BackgroundJobOutcome::Failed
                };
            }
            Ok(None) if cancel.is_raised() => {
                kill_child_process_group(process_group);
                let _ = child.kill();
                let _ = child.wait();
                return BackgroundJobOutcome::Failed;
            }
            Ok(None) if seeddesk_wait::Bound::remaining(&bound).is_none() => {
                kill_child_process_group(process_group);
                let _ = child.kill();
                let _ = child.wait();
                return BackgroundJobOutcome::TimedOut;
            }
            Ok(None) => {
                let watched = [
                    (exited.as_fd(), seeddesk_wait::Interest::Readable),
                    (cancel.as_fd(), seeddesk_wait::Interest::Readable),
                ];
                if seeddesk_wait::first_ready(&watched, &bound).is_err() {
                    kill_child_process_group(process_group);
                    let _ = child.kill();
                    let _ = child.wait();
                    return BackgroundJobOutcome::Failed;
                }
            }
            Err(_) => {
                kill_child_process_group(process_group);
                return BackgroundJobOutcome::Failed;
            }
        }
    }
}

pub(super) struct CaptureProgress {
    sequence: AtomicU64,
    wake: seeddesk_wait::Wake,
    sources_closed: seeddesk_wait::Flag,
    failure: std::sync::Mutex<Option<CaptureFinishFailure>>,
}
impl CaptureProgress {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self {
            sequence: AtomicU64::new(0),
            wake: seeddesk_wait::Wake::new()?,
            sources_closed: seeddesk_wait::Flag::new()?,
            failure: std::sync::Mutex::new(None),
        })
    }
    pub(super) fn sequence(&self) -> u64 {
        self.sequence.load(Ordering::Acquire)
    }
    pub(super) fn report(&self, status: CaptureFinishStatus) {
        match status {
            CaptureFinishStatus::SourcesClosed => {
                self.sources_closed.raise();
            }
            CaptureFinishStatus::Progress { sequence } => {
                if self.sequence.fetch_max(sequence, Ordering::AcqRel) < sequence {
                    let _ = self.wake.wake();
                }
            }
            CaptureFinishStatus::Kept { reason } => {
                *self.failure.lock().unwrap() = Some(reason);
            }
        }
    }
}

/// The same progress rule drives real waits and deterministic fake recorders.
pub(super) struct CaptureFinishWatchdog {
    sequence: u64,
    deadline: Instant,
}
impl CaptureFinishWatchdog {
    pub(super) fn new(sequence: u64) -> Self {
        Self {
            sequence,
            deadline: CAPTURE_SINK_EXIT.deadline(CAPTURE_SINK_IDLE_TIMEOUT),
        }
    }
    pub(super) fn observe(&mut self, sequence: u64) -> bool {
        if sequence > self.sequence {
            self.sequence = sequence;
            self.deadline = CAPTURE_SINK_EXIT.deadline(CAPTURE_SINK_IDLE_TIMEOUT);
        }
        !CAPTURE_SINK_EXIT.expired(self.deadline)
    }
}
fn wait_for_capture_sink(
    capture: u64,
    child: &mut crate::spawner::LaunchChild,
    progress: &CaptureProgress,
) -> bool {
    let process_group = child.id();
    let mut watchdog = CaptureFinishWatchdog::new(progress.sequence());
    let exited = match crate::spawner::ManagedChild::pidfd(child) {
        Ok(fd) => fd,
        Err(_) => {
            kill_child_process_group(process_group);
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                kill_child_process_group(process_group);
                return status.success();
            }
            Ok(None) => {}
            Err(error) => {
                error!(event="capture_stream_sink_wait_failed",capture,%error);
                kill_child_process_group(process_group);
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
        if !watchdog.observe(progress.sequence()) {
            error!(
                event = "capture_stream_sink_stalled",
                capture,
                idle_seconds = CAPTURE_SINK_IDLE_TIMEOUT.as_secs(),
                "the recorder stopped making progress; its working files are kept for recovery"
            );
            *progress.failure.lock().unwrap() = Some(CaptureFinishFailure::Stalled);
            kill_child_process_group(process_group);
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        let watched = [
            (exited.as_fd(), seeddesk_wait::Interest::Readable),
            (progress.wake.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        match seeddesk_wait::first_ready(&watched, &CAPTURE_SINK_EXIT.until(watchdog.deadline)) {
            Ok(Some(1)) => {
                let _ = progress.wake.clear();
            }
            Ok(_) => {}
            Err(_) => {
                kill_child_process_group(process_group);
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// The renderer and immutable raster cache used by one capture. Device ownership
/// stays with the broker; a sealed test may explicitly supply software EGL.
struct CaptureRendering<'a> {
    _gpu_timing: Option<rendering::GpuTimingScope>,
    _color_scope: rendering::managed::ManagedScope,
    renderer: &'a mut GlesRenderer,
    raster_textures: &'a mut RasterTextureCache,
}

// The test variant borrows either of two separately owned rendering devices.
#[cfg_attr(not(test), allow(clippy::needless_lifetimes))]
fn capture_rendering<'a>(
    output: OutputKey,
    devices: &'a mut HashMap<DrmNode, DeviceRuntime>,
    #[cfg(test)] software: &'a mut Option<super::headless::software_rendering::SoftwareRendering>,
) -> Result<CaptureRendering<'a>> {
    match output {
        OutputKey::Kms(node, _) => {
            let device = devices
                .get_mut(&node)
                .context("the capture's rendering device disappeared")?;
            let scope = device.raster_textures.managed.enter(&device.renderer)?;
            Ok(CaptureRendering {
                _gpu_timing: Some(rendering::GpuTimingScope::capture(&device.gpu_timer)),
                _color_scope: scope,
                renderer: &mut device.renderer,
                raster_textures: &mut device.raster_textures,
            })
        }
        #[cfg(test)]
        OutputKey::Virtual(_) => {
            let software = software
                .as_mut()
                .context("the virtual output has no software renderer")?;
            let scope = software.raster_textures.managed.enter(&software.renderer)?;
            Ok(CaptureRendering {
                _gpu_timing: None,
                _color_scope: scope,
                renderer: &mut software.renderer,
                raster_textures: &mut software.raster_textures,
            })
        }
    }
}

impl Runtime {
    fn capture_monitor_output(&self, source: &DesktopCaptureSource) -> Option<Output> {
        let DesktopCaptureSource::Monitor { display, .. } = source else {
            return None;
        };
        self.sorted_surface_keys().into_iter().find_map(|key| {
            let surface = self.surface(key)?;
            (surface.output.name() == *display).then(|| surface.output.clone())
        })
    }

    fn capture_monitor_matches(
        &self,
        source: &DesktopCaptureSource,
        approved: Option<&Output>,
    ) -> bool {
        !matches!(source, DesktopCaptureSource::Monitor { .. })
            || approved.is_some_and(|approved| {
                self.capture_monitor_output(source).as_ref() == Some(approved)
            })
    }
    /// Only a live, approved window stream grants the hidden-source callback
    /// exception. Pending starts and stopped writers grant no producer clock.
    pub(in crate::compositor) fn window_is_captured(&self, window: u64) -> bool {
        self.capture_streams.iter().any(|stream| {
            stream.frames_out.is_some()
                && !stream.stopping.load(Ordering::Acquire)
                && matches!(stream.source, DesktopCaptureSource::Window { window: source, .. } if source == window)
        })
    }
    /// Syncs held pixels with a declarative transition before applying the new state: captures
    /// snapshot the old state, and releases move pixels to a one-response retirement slot for the
    /// accompanying clipboard crop before dispatch drops it.
    pub(super) fn prepare_held_desktop_transition(
        &mut self,
        requested: Option<HeldDesktopFrame>,
    ) -> Result<()> {
        self.finish_held_desktop_response();
        let current = self.wayland.desktop_appearance.held_desktop_frame;
        match (current, requested) {
            (None, None) => Ok(()),
            (None, Some(requested)) => {
                let held = self.capture_held_desktop(requested.frame)?;
                self.held_desktop = Some(held);
                Ok(())
            }
            (Some(current), Some(requested)) if current.frame == requested.frame => {
                let held = self
                    .held_desktop
                    .as_ref()
                    .filter(|held| held.frame == requested.frame)
                    .context("the declared held desktop frame has no broker-owned pixels")?;
                if current.presented && !requested.presented {
                    let image_ids = held
                        .rasters
                        .iter()
                        .map(|raster| raster.image.id.clone())
                        .collect::<Vec<_>>();
                    self.discard_held_desktop_art(&image_ids);
                }
                Ok(())
            }
            (Some(current), None) => {
                self.held_desktop
                    .as_ref()
                    .filter(|held| held.frame == current.frame)
                    .context("the released held desktop frame has no broker-owned pixels")?;
                let held = self
                    .held_desktop
                    .take()
                    .expect("validated held desktop pixels");
                let image_ids = held
                    .rasters
                    .iter()
                    .map(|raster| raster.image.id.clone())
                    .collect::<Vec<_>>();
                self.discard_held_desktop_art(&image_ids);
                self.retired_held_desktop = Some(held);
                Ok(())
            }
            (Some(_), Some(_)) => {
                bail!("a held desktop frame was replaced without first being released")
            }
        }
    }

    /// Drops per-output art references and device cache entries for retired frames; immutable CPU
    /// pixels remain in `held_desktop` for video mode or in the retirement slot for one picture
    /// crop.
    fn discard_held_desktop_art(&mut self, image_ids: &[String]) {
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                if surface.scene_art.rasters.iter().any(|raster| {
                    image_ids
                        .iter()
                        .any(|image_id| image_id == &raster.image.id)
                }) {
                    surface.scene_art = ShellArtState::scene();
                }
            }
            device.raster_textures.discard(image_ids);
        }
        #[cfg(test)]
        if let Some(rendering) = self.software_rendering.as_mut() {
            for surface in self.virtual_outputs.values_mut() {
                if surface
                    .scene_art
                    .rasters
                    .iter()
                    .any(|raster| image_ids.contains(&raster.image.id))
                {
                    surface.scene_art = ShellArtState::scene();
                }
            }
            rendering.raster_textures.discard(image_ids);
        }
    }

    pub(super) fn finish_held_desktop_response(&mut self) {
        let Some(retired) = self.retired_held_desktop.take() else {
            return;
        };
        let image_ids = retired
            .rasters
            .iter()
            .map(|raster| raster.image.id.clone())
            .collect::<Vec<_>>();
        self.discard_held_desktop_art(&image_ids);
    }

    /// Captures every connected display at its own render scale, without the
    /// pointer, as one immutable logical desktop.
    fn capture_held_desktop(&mut self, frame: u64) -> Result<HeldDesktopPixels> {
        if frame == 0 {
            bail!("held desktop frame zero is reserved");
        }
        if !self.render_submission.may_submit(&self.model) {
            bail!("the desktop is not scanning out, so no frame can be held");
        }
        let outputs = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| {
                let surface = self.surface(key)?;
                if surface.mirror_of.is_some() {
                    return None;
                }
                Some(HeldDesktopOutput {
                    display: surface.output.name(),
                    rectangle: surface.rectangle,
                    scale_percent: surface.grid().scale_percent,
                    grid: surface.grid(),
                    orientation: surface.orientation,
                    incarnation: surface.frame_observation.observe().incarnation,
                })
            })
            .collect::<Vec<_>>();
        if outputs.is_empty() {
            bail!("the desktop has no connected display to hold");
        }
        let rgba_bytes = outputs.iter().try_fold(0_usize, |total, output| {
            total
                .checked_add(capture_rgba_bytes(
                    output.grid.device_width,
                    output.grid.device_height,
                )?)
                .context("held desktop RGBA byte count overflowed")
        })?;

        let revision = self.next_held_desktop_revision;
        self.next_held_desktop_revision = self.next_held_desktop_revision.wrapping_add(1).max(1);
        let mut rasters = Vec::with_capacity(outputs.len());
        for (index, output) in outputs.iter().enumerate() {
            // Yield briefly between multi-display readbacks so each gets its own realtime burst
            // without returning to the loop.
            if index > 0 && crate::clock::behaviour_is_real() {
                seeddesk_core::realtime::rest_current_thread();
            }
            let composed = self.compose_region_pixels_on_grid(
                output.grid,
                DesktopCaptureCursorMode::Hidden,
                true,
            )?;
            // Revision-scoped ID avoids re-hashing framebuffer bytes in the renderer cache.
            let image =
                held_desktop_image(format!("broker-held-desktop-{revision}-{index}"), composed);
            rasters.push(RasterSceneElement {
                solid_elements_before: 0,
                rectangle: SceneRect::from_logical(output.rectangle),
                image,
                pointer_opaque: false,
            });
        }
        // The frames that show the held desktop wait until the loop has slept.
        self.realtime_rest
            .worked(seeddesk_core::realtime::voluntary_switches());
        info!(
            event = "held_desktop_frame_captured",
            frame,
            displays = outputs.len(),
            pixels = rgba_bytes / 4
        );
        Ok(HeldDesktopPixels {
            frame,
            revision,
            outputs,
            rasters,
            background_rgba: self.wayland.desktop_appearance.background_rgba,
        })
    }

    fn held_desktop_pixels(&self, frame: u64) -> Option<&HeldDesktopPixels> {
        self.held_desktop
            .as_ref()
            .filter(|held| held.frame == frame)
            .or_else(|| {
                self.retired_held_desktop
                    .as_ref()
                    .filter(|held| held.frame == frame)
            })
    }

    /// Crops one region from an immutable held frame with the same resolution
    /// rule as a live desktop still.
    fn capture_held_desktop_region(
        &mut self,
        frame: u64,
        region: Rect,
        _format: ClipboardImageFormat,
    ) -> Result<ClipboardCapturedPixels> {
        let (outputs, rasters, revision, background_rgba) = {
            let held = self
                .held_desktop_pixels(frame)
                .context("the requested held desktop frame is no longer retained")?;
            (
                held.outputs.clone(),
                held.rasters.clone(),
                held.revision,
                held.background_rgba,
            )
        };
        let covering = outputs
            .iter()
            .filter(|output| overlapping_area(region, output.rectangle) > 0)
            .collect::<Vec<_>>();
        if covering.is_empty() {
            bail!("no held display shows any part of the requested region");
        }
        let preferred = covering
            .iter()
            .map(|output| output.scale_percent)
            .max()
            .expect("a covered held region has a scale");
        let scale_percent = capture_fitting_scale(region, preferred, MAX_CAPTURE_DEVICE_PIXELS);
        let output = if covering.len() == 1 {
            covering[0].display.clone()
        } else {
            SPANNING_CAPTURE_NAME.to_owned()
        };
        let composed = self.compose_held_desktop_region_pixels(
            region,
            scale_percent,
            &rasters,
            revision,
            background_rgba,
            covering.len(),
        )?;
        Ok(ClipboardCapturedPixels {
            region: composed,
            origin: ClipboardCaptureOrigin::Desktop {
                output,
                held_frame: Some(frame),
            },
        })
    }

    fn compose_held_desktop_region_pixels(
        &mut self,
        region: Rect,
        scale_percent: u32,
        rasters: &[RasterSceneElement],
        revision: u64,
        background_rgba: [u8; 4],
        displays: usize,
    ) -> Result<ComposedRegion> {
        if !self.render_submission.may_submit(&self.model) {
            bail!("the desktop is not scanning out, so a held frame cannot be cropped");
        }
        let (output, _) = self.capture_composing_display(region)?;
        let (width, height) = capture_device_size(region, scale_percent);
        if i64::from(width) * i64::from(height) > MAX_CAPTURE_DEVICE_PIXELS {
            bail!("the held desktop crop does not fit a still-image buffer");
        }
        #[cfg(test)]
        if self.virtual_capture_enabled() {
            return Ok(ComposedRegion {
                width: width as u32,
                height: height as u32,
                displays,
                pixels: super::headless::virtual_capture::held_pixels(
                    region,
                    width,
                    height,
                    rasters,
                    background_rgba,
                ),
            });
        }
        #[cfg(test)]
        let _render_guard = self.software_rendering.as_ref().map(|_| {
            seeddesk_test_seal::hang_guard::StallGuard::start(
                "capture rendering",
                super::headless::HANG_GUARD,
            )
        });
        let device = capture_rendering(
            output,
            &mut self.devices,
            #[cfg(test)]
            &mut self.software_rendering,
        )?;
        let grid = scene::OutputGrid {
            rectangle: region,
            device_width: width,
            device_height: height,
            scale_percent,
        };
        let mut art = ShellArtState::held_desktop();
        art.refresh_with_raster_base(&[], &[], 0, rasters, revision, grid);
        art.repaint(device.renderer, device.raster_textures, grid)
            .context("upload a held desktop frame for cropping")?;
        let mut occlusion_budget = MAX_OCCLUDING_RUNS;
        let elements = vec![SeedDeskRenderElement::from(
            art.element(grid, &mut occlusion_budget),
        )];
        let target_size = SmithaySize::<i32, BufferCoord>::from((width, height));
        let mut target = rendering::managed::allocate(
            device.renderer,
            target_size,
            rendering::linear::WorkingRole::Scene,
        )
        .context("allocate a held desktop crop buffer")?;
        let mut framebuffer = device
            .renderer
            .bind(target.native_mut())
            .context("bind a held desktop crop buffer")?;
        OutputDamageTracker::new(
            SmithaySize::<i32, Physical>::from((width, height)),
            f64::from(scale_percent) / 100.0,
            Transform::Normal,
        )
        .render_output(
            device.renderer,
            &mut framebuffer,
            0,
            &elements,
            rendering::managed::shell_rgba(background_rgba),
        )
        .context("render a crop of a held desktop frame")?;
        drop(framebuffer);
        // Release temporary layer leases before encode_public allocates the readback target.
        drop(elements);
        drop(art);
        rendering::managed::release_unused_shell_targets();
        let mut target = rendering::managed::encode_public(device.renderer, target)?;
        let framebuffer = device.renderer.bind(target.native_mut())?;
        let mapping = device
            .renderer
            .copy_framebuffer(
                &framebuffer,
                SmithayRectangle::from_size(target_size),
                SUPPORTED_CAPTURE_FORMAT,
            )
            .context("read a held desktop crop back into memory")?;
        let pixels = device
            .renderer
            .map_texture(&mapping)
            .context("map a held desktop crop")?;
        Ok(ComposedRegion {
            width: u32::try_from(width).expect("a held desktop crop width is positive"),
            height: u32::try_from(height).expect("a held desktop crop height is positive"),
            displays,
            pixels: pixels.to_vec(),
        })
    }

    /// Materializes every clipboard content before replacing the seat selection so any capture
    /// failure leaves the prior clipboard intact.
    pub(super) fn take_clipboard_selection(
        &mut self,
        contents: &[ClipboardContent],
        remember: bool,
    ) -> Result<()> {
        validate_clipboard_contents(contents)
            .context("the generation offered an invalid clipboard selection")?;
        self.wayland.clipboard_picture_job = self.wayland.clipboard_picture_job.saturating_add(1);
        self.wayland.clipboard_picture_remember = remember;
        let picture = self.wayland.clipboard_picture_job;
        self.capture_encoder.pending = None;
        let has_image = contents
            .iter()
            .any(|content| !matches!(&content.source, ClipboardSource::Text { .. }));
        if has_image {
            self.capture_encoder.prepare_worker()?;
        }
        let mut inputs = Vec::new();
        for content in contents {
            let input = match &content.source {
                ClipboardSource::Text { text } => {
                    CaptureEncodeInput::Bytes(text.clone().into_bytes())
                }
                ClipboardSource::DesktopRegion { region, format } => {
                    CaptureEncodeInput::ClipboardPixels(
                        self.capture_desktop_region(*region, *format)?,
                    )
                }
                ClipboardSource::HeldDesktopRegion {
                    frame,
                    region,
                    format,
                } => CaptureEncodeInput::ClipboardPixels(
                    self.capture_held_desktop_region(*frame, *region, *format)?,
                ),
                ClipboardSource::Window {
                    window,
                    initial_region,
                    include_popups,
                    format,
                } => CaptureEncodeInput::ClipboardPixels(self.capture_window(
                    *window,
                    *initial_region,
                    *include_popups,
                    *format,
                )?),
            };
            inputs.push((content.mime_types.clone(), input));
        }
        if has_image {
            self.capture_encoder.submit(CaptureEncodeJob {
                destination: CaptureEncodeDestination::Clipboard { picture },
                inputs,
            })?;
        } else {
            let mut composed = BTreeMap::new();
            let mime_types = inputs
                .iter()
                .flat_map(|(aliases, _)| aliases.iter().cloned())
                .collect();
            for (aliases, input) in inputs {
                let CaptureEncodeInput::Bytes(bytes) = input else {
                    unreachable!("image jobs always use the worker");
                };
                let payload = Arc::new(ClipboardPayload::from(bytes));
                for alias in aliases {
                    composed.insert(alias, payload.clone());
                }
            }
            self.publish_encoded_clipboard(picture, mime_types, composed);
        }
        Ok(())
    }

    pub(super) fn publish_encoded_clipboard(
        &mut self,
        picture: u64,
        mime_types: Vec<String>,
        composed: BTreeMap<String, Arc<ClipboardPayload>>,
    ) {
        if picture != self.wayland.clipboard_picture_job {
            return;
        }
        self.wayland.invalidate_clipboard_capture();
        self.wayland.clipboard_history_replaced(false);
        let offered_types = self.wayland.offered_clipboard_mime_types(&mime_types);
        let offered = offered_types.join(" ");
        let bytes = composed
            .values()
            .map(|payload| u128::from(payload.len()))
            .sum::<u128>();
        let derived = offered_types.len() - mime_types.len();
        let composed = Arc::new(composed);
        set_data_device_selection(
            &self.wayland.display_handle,
            &self.wayland.seat,
            offered_types.clone(),
            ClipboardSelection::Composed(Arc::clone(&composed)),
        );
        self.wayland.hold_clipboard(Some(offered_types), None);
        let remember = self.wayland.clipboard_picture_remember;
        self.wayland.clipboard_history_composed(remember, &composed);
        info!(event="clipboard_selection_set",mime_types=%offered,derived,bytes=%bytes);
    }

    /// Single-display regions render at that display's own scanout resolution (not logical
    /// geometry); cross-display regions compose once across the full rectangle via
    /// [`Self::capture_across_displays`].
    fn capture_desktop_region(
        &mut self,
        region: Rect,
        _format: ClipboardImageFormat,
    ) -> Result<ClipboardCapturedPixels> {
        if !self.render_submission.may_submit(&self.model) {
            bail!("the desktop is not scanning out, so nothing can be captured from it");
        }
        let shown_whole = self.sorted_surface_keys().into_iter().find_map(|key| {
            let kms = key.kms()?;
            self.surface(key)
                .is_some_and(|surface| valid_generation_rectangle(region, &[surface.rectangle]))
                .then_some(kms)
        });
        let Some((node, crtc)) = shown_whole else {
            return self.capture_across_displays(region, _format);
        };

        let pointer = self.model.pointer();
        // A capture shows every transition where it stands as it is taken.
        let captured_at = crate::clock::behaviour();
        let cursor = self.shown_cursor();
        let mut windows = self.wayland.window_snapshots();
        self.wayland
            .presentation_tracks
            .windows_at(&mut windows, captured_at);
        let inlays = self.wayland.inlay_snapshots();
        let client_cursor_surface = self.wayland.client_cursor_surface_to_draw_at(pointer);
        let client_dnd_icon = self.wayland.client_dnd_icon_snapshot_at(pointer);
        if self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
            && self.wayland.desktop_appearance.scene_plane
                == self.wayland.desktop_capture_scene_plane
        {
            if let Some((output_name, composed)) = self.try_daemon_single_display_capture(
                OutputKey::Kms(node, crtc),
                region,
                None,
                pointer,
                &windows,
                &inlays,
                client_dnd_icon.as_ref(),
                &cursor,
                client_cursor_surface.as_ref(),
            ) {
                return Ok(ClipboardCapturedPixels {
                    region: composed,
                    origin: ClipboardCaptureOrigin::Desktop {
                        output: output_name,
                        held_frame: None,
                    },
                });
            }
        }
        let captured_scene = self
            .wayland
            .presentation_tracks
            .scene_at(&self.wayland.desktop_appearance.gpu_scene, captured_at);
        let background = rgba_f32(self.wayland.desktop_appearance.background_rgba);
        // Use fresh ShellArtState so offscreen capture never mutates live output damage-tracker
        // state.
        let mut cursor_art = ShellArtState::cursor();
        // An offscreen composition has no plane to hand a pointer image to,
        // so the spans are drawn here exactly as they always were.
        let mut cursor_plane = CursorPlaneState::composited();
        let mut foreground_art = ShellArtState::scene();
        let mut overlay_art = ShellArtState::scene();
        let empty_overlay = crate::desktop_protocol::DecorativeOverlay::default();
        let mut scene_art = ShellArtState::scene();
        let mut background_art = ShellArtState::scene();
        let mut background_layer = rendering::BackgroundLayer::default();
        let device = self
            .devices
            .get_mut(&node)
            .context("the capture's display disappeared with its device")?;
        let surface = device
            .surfaces
            .get(&crtc)
            .context("the capture's display disappeared")?;
        let name = surface.output.name();
        let scale = surface.scale();
        let grid = surface.grid();
        let origin = surface.rectangle;
        // Captures use upright source pixels; display rotation and letterboxing are scanout
        // transforms.
        let scanout =
            SmithaySize::<i32, BufferCoord>::from((grid.device_width, grid.device_height));
        let crop = capture_crop(region, origin, scanout, scale);
        let _color_scope = device.raster_textures.managed.enter(&device.renderer)?;

        let _transient_workload = device.raster_textures.managed.transient_workload();
        device.raster_textures.managed.prepare_workload(
            &mut device.renderer,
            grid,
            &self.wayland.desktop_appearance.gpu_scene,
        )?;
        let elements = frame_elements(
            &mut device.renderer,
            &mut device.raster_textures,
            grid,
            FrameComposition {
                gpu_scene: &captured_scene,
                public_capture: true,
                background_rgba: self.wayland.desktop_appearance.background_rgba,
                pointer,
                cursor: &cursor,
                client_cursor_surface: client_cursor_surface.as_ref(),
                companion: &[],
                client_dnd_icon: client_dnd_icon.as_ref(),
                cursor_art: &mut cursor_art,
                cursor_plane: &mut cursor_plane,
                cursor_lut: None,
                foreground_art: &mut foreground_art,
                foreground: &self.wayland.desktop_appearance.foreground,
                foreground_revision: self.wayland.desktop_foreground_revision,
                overlay_art: &mut overlay_art,
                decorative_overlay: &empty_overlay,
                overlay_revision: 0,
                broker_notice: None,
                scene: &self.wayland.desktop_scene,
                scene_rasters: &self.wayland.desktop_scene_rasters,
                scene_revision: self.wayland.desktop_scene_revision,
                scene_plane: self.wayland.desktop_appearance.scene_plane,
                scene_art: &mut scene_art,
                inlays: &inlays,
                background: &self.wayland.desktop_background,
                background_rasters: &self.wayland.desktop_background_rasters,
                background_revision: self.wayland.desktop_background_revision,
                background_art: &mut background_art,
                background_layer: (!self.effects_disabled
                    && self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive)
                    .then(|| (&mut background_layer, crate::clock::drawing_monotonic())),
                windows: &windows,
                held_desktop: None,
                // Captures and recordings show no particles, as no screen effect.
                particles: &[],
            },
        );
        let mut target = rendering::managed::allocate(
            &mut device.renderer,
            scanout,
            rendering::linear::WorkingRole::Scene,
        )
        .with_context(|| format!("allocate a capture buffer for {name}"))?;
        let mut framebuffer = device
            .renderer
            .bind(target.native_mut())
            .with_context(|| format!("bind the capture buffer for {name}"))?;
        OutputDamageTracker::new(
            SmithaySize::<i32, Physical>::from((scanout.w, scanout.h)),
            scale,
            Transform::Normal,
        )
        .render_output(
            &mut device.renderer,
            &mut framebuffer,
            0,
            &elements,
            rendering::managed::shell_straight(background),
        )
        .with_context(|| format!("render a capture of {name}"))?;
        drop(framebuffer);
        let mut target = rendering::managed::encode_public(&mut device.renderer, target)?;
        let framebuffer = device.renderer.bind(target.native_mut())?;
        let mapping = device
            .renderer
            .copy_framebuffer(&framebuffer, crop, SUPPORTED_CAPTURE_FORMAT)
            .with_context(|| format!("read the capture of {name} back into memory"))?;
        let pixels = device
            .renderer
            .map_texture(&mapping)
            .with_context(|| format!("map the capture of {name}"))?;
        let width = u32::try_from(crop.size.w).expect("a scanout width is positive");
        let height = u32::try_from(crop.size.h).expect("a scanout height is positive");
        Ok(ClipboardCapturedPixels {
            region: ComposedRegion {
                width,
                height,
                displays: 1,
                pixels: pixels.to_vec(),
            },
            origin: ClipboardCaptureOrigin::Desktop {
                output: name,
                held_frame: None,
            },
        })
    }

    /// Composes cross-display rectangles in one pass at the finest reaching display scale so no
    /// stitching seams appear; out-of-display gaps render the desktop background.
    fn capture_across_displays(
        &mut self,
        region: Rect,
        _format: ClipboardImageFormat,
    ) -> Result<ClipboardCapturedPixels> {
        let (_, finest) = self.capture_composing_display(region)?;
        let scale_percent = capture_fitting_scale(region, finest, MAX_CAPTURE_DEVICE_PIXELS);
        let composed = self.compose_region_pixels(region, scale_percent)?;
        Ok(ClipboardCapturedPixels {
            region: composed,
            origin: ClipboardCaptureOrigin::Desktop {
                output: SPANNING_CAPTURE_NAME.into(),
                held_frame: None,
            },
        })
    }

    /// Isolates one canonical window (including CSD, excluding SSD frame, unrelated windows,
    /// panels, inlays, and pointer) with optional popups clipped to the original content rect.
    #[cfg(test)]
    pub(in crate::compositor) fn window_capture_pixels(
        &mut self,
        window: u64,
        region: Rect,
    ) -> Result<(u32, u32, Vec<u8>)> {
        let composed = self.compose_window_pixels(
            window,
            region,
            100,
            WindowCaptureOptions {
                controlled: false,
                include_popups: false,
                chrome: &[],
                cursor_mode: DesktopCaptureCursorMode::Hidden,
                application_capture: false,
                continuous: false,
            },
        )?;
        Ok((composed.width, composed.height, composed.pixels))
    }

    #[cfg(test)]
    pub(in crate::compositor) fn application_window_capture_pixels(
        &mut self,
        window: u64,
        region: Rect,
        chrome: &[SolidSceneElement],
    ) -> Result<(u32, u32, Vec<u8>)> {
        let composed = self.compose_window_pixels(
            window,
            region,
            100,
            WindowCaptureOptions {
                controlled: false,
                include_popups: true,
                chrome,
                cursor_mode: DesktopCaptureCursorMode::Hidden,
                application_capture: true,
                continuous: false,
            },
        )?;
        Ok((composed.width, composed.height, composed.pixels))
    }

    fn capture_window(
        &mut self,
        window: u64,
        initial_region: Rect,
        include_popups: bool,
        _format: ClipboardImageFormat,
    ) -> Result<ClipboardCapturedPixels> {
        let (_, finest) = self.capture_composing_display(initial_region)?;
        let scale_percent =
            capture_fitting_scale(initial_region, finest, MAX_CAPTURE_DEVICE_PIXELS);
        let composed = self.compose_window_pixels(
            window,
            initial_region,
            scale_percent,
            WindowCaptureOptions {
                controlled: false,
                include_popups,
                chrome: &[],
                cursor_mode: DesktopCaptureCursorMode::Hidden,
                application_capture: false,
                continuous: false,
            },
        )?;
        Ok(ClipboardCapturedPixels {
            region: composed,
            origin: ClipboardCaptureOrigin::Window { window },
        })
    }

    pub(super) fn capture_controlled_window(
        &mut self,
        window: u64,
        region: Rect,
        timing: &mut crate::window_access::timing::Timing,
    ) -> Result<ComposedRegion> {
        use crate::window_access::timing::now_ns;
        timing.capture_started_ns = now_ns();
        let chrome = self
            .wayland
            .desktop_appearance
            .window_overlays
            .iter()
            .rev()
            .filter(|overlay| overlay.parent == window)
            .flat_map(|overlay| overlay.scene.iter().cloned())
            .collect::<Vec<_>>();
        let scale = capture_fitting_scale(region, 100, crate::window_access::MAX_CAPTURE_PIXELS);
        let composed = self.compose_window_pixels(
            window,
            region,
            scale,
            WindowCaptureOptions {
                controlled: true,
                include_popups: true,
                chrome: &chrome,
                cursor_mode: DesktopCaptureCursorMode::Hidden,
                application_capture: false,
                continuous: false,
            },
        )?;
        timing.capture_finished_ns = now_ns();
        Ok(composed)
    }

    /// GPU render node of the display showing most of `region` (which [`capture_rendering`]
    /// composes on), allowing streamed encoders to encode on the same busy GPU.
    fn capture_render_node(&self, region: Rect) -> Option<String> {
        let (output, _) = self.capture_composing_display(region).ok()?;
        let (node, _) = output.kms()?;
        self.devices
            .get(&node)?
            .render_node?
            .dev_path()?
            .into_os_string()
            .into_string()
            .ok()
    }

    fn capture_composing_display(&self, region: Rect) -> Result<(OutputKey, u32)> {
        let covering = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| {
                let available = key.kms().is_some();
                #[cfg(test)]
                let available = available
                    || self.virtual_capture_enabled()
                    || self.software_rendering.is_some();
                if !available {
                    return None;
                }
                let surface = self.surface(key)?;
                let overlap = overlapping_area(region, surface.rectangle);
                (overlap > 0 && surface.mirror_of.is_none()).then_some((
                    key,
                    overlap,
                    surface.scale_percent,
                ))
            })
            .collect::<Vec<_>>();
        let finest = covering
            .iter()
            .map(|(_, _, scale_percent)| *scale_percent)
            .max()
            .with_context(|| {
                format!(
                    "no display shows any part of the {}x{} region at {},{}",
                    region.width, region.height, region.x, region.y
                )
            })?;
        let (node, _, _) = covering
            .iter()
            .copied()
            .reduce(|best, candidate| {
                if candidate.1 > best.1 {
                    candidate
                } else {
                    best
                }
            })
            .expect("a covered region has at least one display");
        Ok((node, finest))
    }

    #[cfg(test)]
    pub(in crate::compositor) fn test_desktop_capture_pixels(
        &mut self,
        region: Rect,
        public: bool,
    ) -> Result<(u32, u32, Vec<u8>)> {
        let value = self.compose_region_pixels_with_cursor(
            region,
            100,
            DesktopCaptureCursorMode::Hidden,
            public,
        )?;
        Ok((value.width, value.height, value.pixels))
    }

    fn compose_region_pixels(
        &mut self,
        region: Rect,
        scale_percent: u32,
    ) -> Result<ComposedRegion> {
        if self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive {
            bail!("an exclusive shell scene cannot be captured");
        }
        self.compose_region_pixels_with_cursor(
            region,
            scale_percent,
            DesktopCaptureCursorMode::Embedded,
            false,
        )
    }

    pub(super) fn compose_application_region_copy(
        &mut self,
        region: Rect,
        scale_percent: u32,
        cursor_mode: DesktopCaptureCursorMode,
    ) -> Result<ComposedRegion> {
        self.compose_region_pixels_with_cursor(region, scale_percent, cursor_mode, true)
    }

    pub(super) fn compose_application_window_copy(
        &mut self,
        window: u64,
        region: Rect,
        scale_percent: u32,
        cursor_mode: DesktopCaptureCursorMode,
    ) -> Result<ComposedRegion> {
        self.compose_window_pixels(
            window,
            region,
            scale_percent,
            WindowCaptureOptions {
                controlled: false,
                include_popups: true,
                chrome: &[],
                cursor_mode,
                application_capture: true,
                continuous: false,
            },
        )
    }

    fn compose_region_pixels_with_cursor(
        &mut self,
        region: Rect,
        scale_percent: u32,
        cursor_mode: DesktopCaptureCursorMode,
        application_capture: bool,
    ) -> Result<ComposedRegion> {
        self.compose_region_on_capture_canvas(
            region,
            scale_percent,
            cursor_mode,
            application_capture,
            None,
        )
    }

    fn compose_region_on_capture_canvas(
        &mut self,
        region: Rect,
        scale_percent: u32,
        cursor_mode: DesktopCaptureCursorMode,
        application_capture: bool,
        canvas: Option<(i32, i32)>,
    ) -> Result<ComposedRegion> {
        let (width, height) = capture_device_size(region, scale_percent);
        self.compose_region_on_grid_canvas(
            scene::OutputGrid {
                rectangle: region,
                device_width: width,
                device_height: height,
                scale_percent,
            },
            cursor_mode,
            application_capture,
            canvas,
        )
    }

    /// Compose directly on an exact source grid. Captures remain upright;
    /// display orientation only determines the source's native dimensions.
    fn compose_region_pixels_on_grid(
        &mut self,
        grid: scene::OutputGrid,
        cursor_mode: DesktopCaptureCursorMode,
        application_capture: bool,
    ) -> Result<ComposedRegion<Arc<[u8]>>> {
        self.compose_region_on_grid_canvas(grid, cursor_mode, application_capture, None)
    }

    fn compose_region_on_grid_canvas<P: ReadbackPixels>(
        &mut self,
        grid: scene::OutputGrid,
        cursor_mode: DesktopCaptureCursorMode,
        application_capture: bool,
        canvas: Option<(i32, i32)>,
    ) -> Result<ComposedRegion<P>> {
        let scene::OutputGrid {
            rectangle: region,
            device_width: width,
            device_height: height,
            scale_percent,
        } = grid;
        let refused = if application_capture {
            self.wayland.desktop_capture_scene_plane == ScenePlane::Exclusive
        } else {
            self.wayland.desktop_appearance.lock_screen || self.wayland.desktop_power.lock_required
        };
        if refused {
            bail!("an exclusive shell scene cannot be captured");
        }
        if !self.render_submission.may_submit(&self.model) {
            bail!("the desktop is not scanning out, so nothing can be captured from it");
        }
        let (output, _) = self.capture_composing_display(region)?;
        let displays = self
            .sorted_surface_keys()
            .into_iter()
            .filter(|key| {
                self.surface(*key)
                    .is_some_and(|surface| overlapping_area(region, surface.rectangle) > 0)
            })
            .count();
        let canvas = canvas.unwrap_or((width, height));
        capture_rgba_bytes(canvas.0, canvas.1)?;
        if width <= 0
            || height <= 0
            || i64::from(width) * i64::from(height) > MAX_CAPTURE_DEVICE_PIXELS
        {
            bail!(
                "a {}x{} region does not fit a capture buffer at any usable scale",
                region.width,
                region.height
            );
        }

        let gpu = &self.wayland.desktop_appearance.gpu_scene;
        if gpu
            .background
            .iter()
            .chain(&gpu.capture)
            .any(|value| matches!(value, crate::desktop_protocol::ScenePrimitive::Backdrop(_)))
            && capture_rgba_bytes(width, height)? as u128
                > u128::from(crate::desktop_protocol::MAX_GPU_TEXTURE_BYTES)
        {
            bail!("the capture backdrop exceeds its bounded intermediate texture size");
        }

        #[cfg(test)]
        if let Some(pixels) = self.virtual_capture_pixels(canvas.0, canvas.1) {
            return Ok(ComposedRegion {
                width: canvas.0 as u32,
                height: canvas.1 as u32,
                displays,
                pixels: P::from(pixels),
            });
        }

        let pointer = self.model.pointer();
        // A capture shows every transition where it stands as it is taken.
        let captured_at = crate::clock::behaviour();
        let mut windows = self.wayland.window_snapshots();
        self.wayland
            .presentation_tracks
            .windows_at(&mut windows, captured_at);
        let inlays = self.wayland.inlay_snapshots();
        let client_cursor_surface = match cursor_mode {
            DesktopCaptureCursorMode::Embedded => {
                self.wayland.client_cursor_surface_to_draw_at(pointer)
            }
            DesktopCaptureCursorMode::Hidden => None,
        };
        let client_dnd_icon = match cursor_mode {
            DesktopCaptureCursorMode::Embedded => self.wayland.client_dnd_icon_snapshot_at(pointer),
            DesktopCaptureCursorMode::Hidden => None,
        };
        let cursor = match cursor_mode {
            DesktopCaptureCursorMode::Embedded => self.shown_cursor(),
            DesktopCaptureCursorMode::Hidden => Vec::new(),
        };
        if displays == 1
            && self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
            && self.wayland.desktop_capture_scene_plane != ScenePlane::Exclusive
        {
            if let Some((_, composed)) = self.try_daemon_single_display_capture(
                output,
                region,
                Some((scale_percent, canvas)),
                pointer,
                &windows,
                &inlays,
                client_dnd_icon.as_ref(),
                &cursor,
                client_cursor_surface.as_ref(),
            ) {
                return Ok(ComposedRegion {
                    width: composed.width,
                    height: composed.height,
                    displays,
                    pixels: P::from(composed.pixels),
                });
            }
        }
        let captured_scene = self
            .wayland
            .presentation_tracks
            .scene_at(&self.wayland.desktop_appearance.gpu_scene, captured_at);
        let background = rgba_f32(self.wayland.desktop_appearance.background_rgba);
        let mut cursor_art = ShellArtState::cursor();
        // An offscreen composition has no plane to hand a pointer image to,
        // so the spans are drawn here exactly as they always were.
        let mut cursor_plane = CursorPlaneState::composited();
        let mut foreground_art = ShellArtState::scene();
        let mut overlay_art = ShellArtState::scene();
        let empty_overlay = crate::desktop_protocol::DecorativeOverlay::default();
        let mut scene_art = ShellArtState::scene();
        let mut background_art = ShellArtState::scene();
        let mut background_layer = rendering::BackgroundLayer::default();
        #[cfg(test)]
        let _render_guard = self.software_rendering.as_ref().map(|_| {
            seeddesk_test_seal::hang_guard::StallGuard::start(
                "capture rendering",
                super::headless::HANG_GUARD,
            )
        });
        let device = capture_rendering(
            output,
            &mut self.devices,
            #[cfg(test)]
            &mut self.software_rendering,
        )?;
        let target_size = SmithaySize::<i32, BufferCoord>::from((width, height));
        // Both local recordings and app captures omit shell consent and fault prompts, while
        // lock-curtain and broker-protection checks above still refuse all capture.
        let (scene, scene_rasters, scene_revision, scene_plane) = (
            self.wayland.desktop_capture_scene.as_slice(),
            self.wayland.desktop_capture_scene_rasters.as_slice(),
            self.wayland.desktop_capture_scene_revision,
            self.wayland.desktop_capture_scene_plane,
        );
        let _transient_workload = device.raster_textures.managed.transient_workload();
        device.raster_textures.managed.prepare_workload(
            device.renderer,
            grid,
            &self.wayland.desktop_appearance.gpu_scene,
        )?;
        let elements = frame_elements(
            device.renderer,
            device.raster_textures,
            grid,
            FrameComposition {
                gpu_scene: &captured_scene,
                public_capture: true,
                background_rgba: self.wayland.desktop_appearance.background_rgba,
                pointer,
                cursor: &cursor,
                client_cursor_surface: client_cursor_surface.as_ref(),
                companion: &[],
                client_dnd_icon: client_dnd_icon.as_ref(),
                cursor_art: &mut cursor_art,
                cursor_plane: &mut cursor_plane,
                cursor_lut: None,
                foreground_art: &mut foreground_art,
                foreground: &self.wayland.desktop_appearance.foreground,
                foreground_revision: self.wayland.desktop_foreground_revision,
                overlay_art: &mut overlay_art,
                decorative_overlay: &empty_overlay,
                overlay_revision: 0,
                broker_notice: None,
                scene,
                scene_rasters,
                scene_revision,
                scene_plane,
                scene_art: &mut scene_art,
                inlays: &inlays,
                background: &self.wayland.desktop_background,
                background_rasters: &self.wayland.desktop_background_rasters,
                background_revision: self.wayland.desktop_background_revision,
                background_art: &mut background_art,
                background_layer: (!self.effects_disabled
                    && self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive)
                    .then(|| (&mut background_layer, crate::clock::drawing_monotonic())),
                windows: &windows,
                held_desktop: None,
                // Captures and recordings show no particles, as no screen effect.
                particles: &[],
            },
        );
        let mut target = rendering::managed::allocate(
            device.renderer,
            target_size,
            rendering::linear::WorkingRole::Scene,
        )
        .context("allocate a buffer for a capture across displays")?;
        let mut framebuffer = device
            .renderer
            .bind(target.native_mut())
            .context("bind the buffer for a capture across displays")?;
        OutputDamageTracker::new(
            SmithaySize::<i32, Physical>::from((width, height)),
            f64::from(scale_percent) / 100.0,
            Transform::Normal,
        )
        .render_output(
            device.renderer,
            &mut framebuffer,
            0,
            &elements,
            rendering::managed::shell_straight(background),
        )
        .context("render a capture across displays")?;
        drop(framebuffer);
        // The encoded readback needs another target. Release the capture's
        // temporary layer leases before admitting it; accepted live layers
        // remain owned by their output surfaces.
        drop(elements);
        drop(foreground_art);
        drop(overlay_art);
        drop(scene_art);
        drop(background_art);
        drop(cursor_art);
        rendering::managed::release_unused_shell_targets();
        let target = fit_capture_target(device.renderer, target, canvas)?;
        let target_size = SmithaySize::<i32, BufferCoord>::from(canvas);
        let mut target = rendering::managed::encode_public(device.renderer, target)?;
        let framebuffer = device.renderer.bind(target.native_mut())?;
        let mapping = device
            .renderer
            .copy_framebuffer(
                &framebuffer,
                SmithayRectangle::from_size(target_size),
                SUPPORTED_CAPTURE_FORMAT,
            )
            .context("read a capture across displays back into memory")?;
        let pixels = device
            .renderer
            .map_texture(&mapping)
            .context("map a capture across displays")?;
        Ok(ComposedRegion {
            width: u32::try_from(canvas.0).expect("a capture width is positive"),
            height: u32::try_from(canvas.1).expect("a capture height is positive"),
            displays,
            pixels: P::from(pixels),
        })
    }

    /// Captures a single upright display (or a native-scale sub-region of it) via the render
    /// daemon so Theme Bundle 2.0 elements, living backgrounds, backdrop blurs, and live surfaces
    /// match what the display presents. Returns `None` whenever the capture needs broker GLES
    /// rendering (multi-display, downscaled canvas, rotated/mirrored display, unavailable/older
    /// daemon, broker-only window/cursor, or rejected capture).
    #[allow(clippy::too_many_arguments)]
    fn try_daemon_single_display_capture(
        &mut self,
        output: OutputKey,
        region: Rect,
        requested_scale_and_canvas: Option<(u32, (i32, i32))>,
        pointer: crate::model::Point,
        windows: &[WindowSnapshot],
        inlays: &[InlaySnapshot],
        client_dnd_icon: Option<&ClientDndIconSnapshot>,
        cursor: &[CursorSpan],
        client_cursor_surface: Option<&ClientCursorSurfaceSnapshot>,
    ) -> Option<(String, ComposedRegion<Vec<u8>>)> {
        let (node, crtc) = output.kms()?;
        let (output_name, surface_rect, surface_grid, orientation, mirrored) =
            self.surface(output).map(|surface| {
                (
                    surface.output.name(),
                    surface.rectangle,
                    surface.grid(),
                    surface.orientation,
                    surface.mirror_of.is_some(),
                )
            })?;
        if mirrored
            || orientation != DisplayOrientation::Landscape
            || !valid_generation_rectangle(region, &[surface_rect])
        {
            return None;
        }
        let scanout = SmithaySize::<i32, BufferCoord>::from((
            surface_grid.device_width,
            surface_grid.device_height,
        ));
        let crop = capture_crop(
            region,
            surface_rect,
            scanout,
            f64::from(surface_grid.scale_percent) / 100.0,
        );
        if let Some((req_scale, req_canvas)) = requested_scale_and_canvas {
            if req_scale != surface_grid.scale_percent || req_canvas != (crop.size.w, crop.size.h) {
                return None;
            }
        }
        let active_client_cursor = client_cursor_surface.filter(|cursor| {
            cursor.surface.is_alive()
                && !cursor.withheld
                && surface_rect.contains(pointer)
                && rectangles_intersect(cursor.rectangle, surface_rect)
        });
        let client_cursor_bgra = match active_client_cursor {
            Some(client_cursor) => Some(hardware_outputs::capture_client_cursor_bgra(
                client_cursor,
                surface_grid,
            )?),
            None => None,
        };
        if self
            .wayland
            .desktop_appearance
            .gpu_scene
            .capture_retained_scene
            .is_none()
            || !self
                .devices
                .get(&node)
                .and_then(|device| device.render_daemon())
                .is_some_and(rendering::daemon_host::RenderDaemonHost::is_running)
        {
            return None;
        }
        let full_w = u32::try_from(surface_grid.device_width).ok()?;
        let full_h = u32::try_from(surface_grid.device_height).ok()?;
        match self.submit_retained_scene_capture(
            node,
            crtc,
            full_w,
            full_h,
            windows,
            inlays,
            client_dnd_icon,
        ) {
            Ok(Some(rendering::daemon_host::CaptureOutcome::Captured {
                width,
                height,
                mut pixels,
                ..
            })) if width == full_w
                && height == full_h
                && pixels.len() == (width as usize) * (height as usize) * 4 =>
            {
                if let Some((cx, cy, cw, ch, bgra)) = client_cursor_bgra {
                    blend_bgra_cursor_onto_rgba8(
                        &mut pixels,
                        width,
                        height,
                        (cx, cy),
                        (cw, ch),
                        &bgra,
                    );
                } else if !cursor.is_empty() {
                    blend_cursor_spans_rgba8(&mut pixels, surface_grid, pointer, cursor);
                }
                let (out_w, out_h, out_pixels) =
                    if crop.loc.x == 0 && crop.loc.y == 0 && crop.size == scanout {
                        (width, height, pixels)
                    } else {
                        let cropped = crop_rgba8(&pixels, width, crop);
                        (crop.size.w as u32, crop.size.h as u32, cropped)
                    };
                Some((
                    output_name,
                    ComposedRegion {
                        width: out_w,
                        height: out_h,
                        displays: 1,
                        pixels: out_pixels,
                    },
                ))
            }
            Ok(Some(_) | None) => None,
            Err(error) => {
                warn!(
                    event = "retained_scene_capture_fallback",
                    error = %format_args!("{error:#}"),
                    "retained-scene capture unavailable; falling back to broker capture"
                );
                None
            }
        }
    }

    /// Resolve and compose one stable generic source without ever falling
    /// through to another connector or window.
    #[cfg(test)]
    pub(in crate::compositor) fn test_stream_capture_pixels(
        &mut self,
        source: &DesktopCaptureSource,
    ) -> Result<ComposedRegion> {
        self.compose_capture_source(source, 100, DesktopCaptureCursorMode::Hidden, false)
    }

    fn compose_capture_source(
        &mut self,
        source: &DesktopCaptureSource,
        scale_percent: u32,
        cursor_mode: DesktopCaptureCursorMode,
        application_capture: bool,
    ) -> Result<ComposedRegion> {
        let region = source.region();
        validate_capture_stream(region, scale_percent, MIN_CAPTURE_FRAME_RATE)
            .context("capture source has an invalid fixed shape")?;
        match source {
            DesktopCaptureSource::DesktopRegion { .. } => self.compose_region_pixels_with_cursor(
                region,
                scale_percent,
                cursor_mode,
                application_capture,
            ),
            DesktopCaptureSource::Monitor { display, .. } => {
                let exact = self.sorted_surface_keys().into_iter().find_map(|key| {
                    let surface = self.surface(key)?;
                    (surface.output.name() == *display)
                        .then_some((surface.rectangle, surface.grid().scale_percent))
                });
                let Some((current, current_scale)) = exact else {
                    bail!("the selected monitor is no longer present");
                };
                let canvas = capture_device_size(region, scale_percent);
                let scale = capture_fitting_scale(
                    current,
                    current_scale,
                    i64::from(canvas.0) * i64::from(canvas.1),
                );
                self.compose_region_on_capture_canvas(
                    current,
                    scale,
                    cursor_mode,
                    application_capture,
                    Some(canvas),
                )
            }
            DesktopCaptureSource::Window {
                window,
                include_popups,
                chrome,
                ..
            } => self.compose_window_pixels(
                *window,
                region,
                scale_percent,
                WindowCaptureOptions {
                    controlled: false,
                    include_popups: *include_popups,
                    chrome,
                    cursor_mode,
                    application_capture,
                    continuous: true,
                },
            ),
        }
    }

    fn validate_capture_chrome(region: Rect, chrome: &[SolidSceneElement]) -> Result<()> {
        if chrome.len() > MAX_INLAYS.saturating_mul(256) {
            bail!("capture window chrome exceeds its bounded element count");
        }
        let left = i64::from(region.x) * i64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        let top = i64::from(region.y) * i64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        let right =
            i64::from(region.right()) * i64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        let bottom =
            i64::from(region.bottom()) * i64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        if chrome.iter().any(|element| {
            element.rgba[3] == 0
                || !crate::desktop_protocol::is_premultiplied(element.rgba)
                || element.rectangle.width <= 0
                || element.rectangle.height <= 0
                || i64::from(element.rectangle.x) < left
                || i64::from(element.rectangle.y) < top
                || element.rectangle.right() > right
                || element.rectangle.bottom() > bottom
        }) {
            bail!("capture window chrome is invisible, not premultiplied or escapes the selected window");
        }
        Ok(())
    }

    /// Compose exactly one canonical window and its own optional popups onto a
    /// fixed canvas.  No other window, inlay, desktop background, or global
    /// shell plane enters the element list.
    fn compose_window_pixels(
        &mut self,
        window: u64,
        region: Rect,
        scale_percent: u32,
        options: WindowCaptureOptions<'_>,
    ) -> Result<ComposedRegion> {
        let WindowCaptureOptions {
            controlled,
            include_popups,
            chrome,
            cursor_mode,
            application_capture,
            continuous,
        } = options;
        Self::validate_capture_chrome(region, chrome)?;
        let refused = if application_capture {
            self.wayland.desktop_capture_scene_plane == ScenePlane::Exclusive
        } else {
            self.wayland.desktop_appearance.lock_screen
                || self.wayland.desktop_power.lock_required
                || (!continuous
                    && self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive)
        };
        if refused {
            bail!("an exclusive shell scene cannot be captured");
        }
        if !self.render_submission.may_submit(&self.model) {
            bail!("the desktop is not scanning out, so the window cannot be captured");
        }
        let snapshot = if controlled {
            self.wayland.controlled_window_snapshot(window)
        } else {
            self.wayland.capture_window_snapshot(window)
        }
        .context("the selected canonical window is no longer mapped")?;
        let live_region = if controlled {
            self.wayland
                .controlled_window_region(window)
                .context("The shared window has closed.")?
        } else if application_capture {
            snapshot.outer_rectangle
        } else {
            snapshot.rectangle
        };
        if !continuous {
            fixed_window_capture_region(live_region, region)
                .context("the selected canonical window changed shape")?;
        }
        let canvas = capture_device_size(region, scale_percent);
        // Compose the current source, never the desktop rectangle it used to
        // occupy. A changed source is fitted on the GPU before readback; the
        // raw sink continues to receive exactly its negotiated dimensions.
        let current = if continuous { live_region } else { region };
        let scale_percent = capture_fitting_scale(
            current,
            scale_percent,
            i64::from(canvas.0) * i64::from(canvas.1),
        );
        let (output, _) = self.capture_composing_display(live_region)?;
        let (width, height) = capture_device_size(current, scale_percent);
        if i64::from(width) * i64::from(height) > MAX_CAPTURE_DEVICE_PIXELS {
            bail!("the selected window does not fit a capture buffer");
        }

        #[cfg(test)]
        if let Some(pixels) = self.virtual_capture_pixels(canvas.0, canvas.1) {
            return Ok(ComposedRegion {
                width: canvas.0 as u32,
                height: canvas.1 as u32,
                displays: 1,
                pixels,
            });
        }

        let pointer = self.model.pointer();
        let cursor = match cursor_mode {
            DesktopCaptureCursorMode::Embedded => self.shown_cursor(),
            DesktopCaptureCursorMode::Hidden => Vec::new(),
        };
        let client_cursor_surface = match cursor_mode {
            DesktopCaptureCursorMode::Embedded => self
                .wayland
                .client_cursor_surface_to_draw_at(pointer)
                .filter(|cursor| {
                    !cursor.withheld
                        && live_region.contains(pointer)
                        && rectangles_intersect(cursor.rectangle, live_region)
                }),
            DesktopCaptureCursorMode::Hidden => None,
        };
        let mut cursor_art = ShellArtState::cursor();
        let mut chrome_art = ShellArtState::scene();
        #[cfg(test)]
        let _render_guard = self.software_rendering.as_ref().map(|_| {
            seeddesk_test_seal::hang_guard::StallGuard::start(
                "capture rendering",
                super::headless::HANG_GUARD,
            )
        });
        let device = capture_rendering(
            output,
            &mut self.devices,
            #[cfg(test)]
            &mut self.software_rendering,
        )?;
        let grid = scene::OutputGrid {
            rectangle: live_region,
            device_width: width,
            device_height: height,
            scale_percent,
        };
        // Chrome is retained in the initial capture's coordinates. Client
        // surfaces, popups and the pointer follow the live window origin.
        let fitted_chrome = if continuous {
            remap_capture_chrome(chrome, region, live_region)?
        } else {
            chrome.to_vec()
        };
        let chrome = fitted_chrome.as_slice();
        let chrome_grid = scene::OutputGrid {
            rectangle: if continuous { live_region } else { region },
            ..grid
        };
        let scale = f64::from(scale_percent) / 100.0;
        let physical = |point: SmithayPoint<i32, Logical>| {
            SmithayPoint::<i32, Physical>::from((
                (f64::from(point.x - live_region.x) * scale).round() as i32,
                (f64::from(point.y - live_region.y) * scale).round() as i32,
            ))
        };
        let client_cursor_elements = client_cursor_surface.as_ref().and_then(|cursor| {
            let elements: Vec<SeedDeskRenderElement> = source_elements_from_surface_tree(
                device.renderer,
                &cursor.surface,
                physical(cursor.origin),
                scale,
                1.0,
                Kind::Cursor,
            );
            (!elements.is_empty()).then_some(elements)
        });
        let draws_client_cursor = client_cursor_elements.is_some();
        cursor_art.refresh_cursor(
            pointer,
            grid,
            if draws_client_cursor { &[] } else { &cursor },
        );
        chrome_art.refresh(chrome, &[], 1, chrome_grid);
        if let Err(error) = cursor_art.repaint(device.renderer, device.raster_textures, grid) {
            rendering::managed::content_failed(&error);
            debug!(event = "capture_cursor_texture_unavailable", error = %format_args!("{error:#}"));
        }
        if let Err(error) = chrome_art.repaint(device.renderer, device.raster_textures, chrome_grid)
        {
            rendering::managed::content_failed(&error);
            debug!(event = "capture_chrome_texture_unavailable", error = %format_args!("{error:#}"));
        }
        let mut budget = MAX_OCCLUDING_RUNS;
        let mut elements = client_cursor_elements.unwrap_or_default();
        if !draws_client_cursor && !cursor.is_empty() {
            elements.push(SeedDeskRenderElement::from(
                cursor_art.element(grid, &mut budget),
            ));
        }
        if !chrome.is_empty() {
            elements.push(SeedDeskRenderElement::from(
                chrome_art.element(chrome_grid, &mut budget),
            ));
        }
        // Uses the scanout glass helpers so fitted captures scale onto black identically to
        // scanout, while `no_effects` omits any ongoing window transition effects.
        let no_effects = GpuPrograms::default();
        if include_popups {
            for popup in &snapshot.popups {
                elements.extend(window_popup_elements(
                    device.renderer,
                    (&no_effects, &[]),
                    &snapshot,
                    popup,
                    live_region,
                    scale,
                ));
            }
        }
        elements.extend(window_surface_elements(
            device.renderer,
            (&no_effects, &[]),
            &snapshot,
            live_region,
            scale,
        ));

        let target_size = SmithaySize::<i32, BufferCoord>::from((width, height));
        let mut target = rendering::managed::allocate(
            device.renderer,
            target_size,
            rendering::linear::WorkingRole::Scene,
        )
        .context("allocate a window capture buffer")?;
        let mut framebuffer = device
            .renderer
            .bind(target.native_mut())
            .context("bind a window capture buffer")?;
        OutputDamageTracker::new(
            SmithaySize::<i32, Physical>::from((width, height)),
            scale,
            Transform::Normal,
        )
        .render_output(
            device.renderer,
            &mut framebuffer,
            0,
            &elements,
            [0.0, 0.0, 0.0, 1.0],
        )
        .context("render the selected canonical window")?;
        drop(framebuffer);
        // The encoded readback needs another target. Release the capture's
        // temporary layer leases before admitting it; accepted live layers
        // remain owned by their output surfaces.
        drop(elements);
        drop(chrome_art);
        drop(cursor_art);
        rendering::managed::release_unused_shell_targets();
        let target = fit_capture_target(device.renderer, target, canvas)?;
        let target_size = SmithaySize::<i32, BufferCoord>::from(canvas);
        let mut target = rendering::managed::encode_public(device.renderer, target)?;
        let framebuffer = device.renderer.bind(target.native_mut())?;
        let mapping = device
            .renderer
            .copy_framebuffer(
                &framebuffer,
                SmithayRectangle::from_size(target_size),
                SUPPORTED_CAPTURE_FORMAT,
            )
            .context("read the selected canonical window")?;
        let pixels = device
            .renderer
            .map_texture(&mapping)
            .context("map the selected canonical window")?;
        Ok(ComposedRegion {
            width: u32::try_from(canvas.0).expect("capture width is positive"),
            height: u32::try_from(canvas.1).expect("capture height is positive"),
            displays: 1,
            pixels: pixels.to_vec(),
        })
    }

    /// Composes the first frame before launching the consumer so an uncapturable region or invalid
    /// scale fails at request time rather than leaving a consumer starved.
    pub(super) fn start_desktop_capture(
        &mut self,
        capture: u64,
        application_id: String,
        parameters: BTreeMap<String, Vec<u8>>,
        source: DesktopCaptureSource,
        scale_percent: u32,
        frames_per_second: u32,
    ) -> Result<()> {
        validate_capture_stream(source.region(), scale_percent, frames_per_second)
            .context("the generation asked for an invalid capture stream")?;
        if self.pending_capture_starts.contains_key(&capture)
            || self
                .capture_streams
                .iter()
                .any(|stream| stream.capture == capture)
        {
            bail!("capture stream {capture} is already running");
        }
        let application = self
            .application_registry
            .applications
            .get(&application_id)
            .with_context(|| {
                format!("active generation asked to stream a capture into undeclared application {application_id:?}")
            })?
            .clone();
        validate_launch_parameters(&application.spec, &parameters)?;
        let cursor_mode = if matches!(&source, DesktopCaptureSource::Window { .. }) {
            DesktopCaptureCursorMode::Hidden
        } else {
            DesktopCaptureCursorMode::Embedded
        };
        let first = self
            .compose_capture_source(&source, scale_percent, cursor_mode, false)
            .context("compose the first frame of a capture stream")?;

        let serial = self.next_application_runtime;
        self.next_application_runtime = self.next_application_runtime.saturating_add(1);

        self.begin_registered_capture_start(
            application,
            parameters,
            RegisteredCaptureStart {
                monitor_output: self.capture_monitor_output(&source),
                capture,
                application_id,
                source,
                cursor_mode,
                scale_percent,
                frames_per_second,
                first,
                serial,
                announce: false,
            },
        )
    }

    fn begin_registered_capture_start(
        &mut self,
        application: ActiveApplication,
        parameters: BTreeMap<String, Vec<u8>>,
        start: RegisteredCaptureStart,
    ) -> Result<()> {
        let capture = start.capture;
        let cancel = Arc::new(seeddesk_wait::Flag::new()?);
        let completion_cancel = cancel.clone();
        let selection = self
            .capture_render_node(start.source.region())
            .map(|node| {
                vec![(
                    crate::desktop_protocol::CAPTURE_RENDER_NODE_ENV.to_owned(),
                    node,
                )]
            })
            .unwrap_or_default();
        self.start_cancellable_remote_helper(
            start.serial,
            application,
            parameters,
            ApplicationStart {
                admission: None,
                retained_control: None,
                program_image: None,
                required_executable: None,
                half: ApplicationHalf::Window,
                standard_input: crate::spawner::Stream::Piped,
                standard_output: Some(crate::spawner::Stream::Piped),
                activation_token: None,
            },
            cancel.clone(),
            selection,
            move |runtime, result| {
                runtime.complete_pending_capture_start(
                    capture,
                    &completion_cancel,
                    move |runtime| {
                        let helper = result?;
                        let (directory, _, started) = runtime.adopt_remote_helper(helper);
                        let announce = start.announce;
                        runtime.finish_registered_capture_start(start, directory, Ok(started))?;
                        if announce {
                            ensure!(
                                runtime.capture_started_sender.send(capture).is_ok(),
                                "capture-start event channel is closed"
                            );
                        }
                        Ok(())
                    },
                );
            },
        )?;
        self.pending_capture_starts
            .insert(capture, PendingCaptureStart::new(cancel));
        Ok(())
    }

    /// A startup completion can supply its first frame only while its exact
    /// pending approval remains live. Lock/Stop keep custody until this point,
    /// but permanently revoke delivery, even if the program started earlier.
    pub(super) fn complete_pending_capture_start(
        &mut self,
        capture: u64,
        cancel: &Arc<seeddesk_wait::Flag>,
        start: impl FnOnce(&mut Runtime) -> Result<()>,
    ) {
        if !self.take_pending_capture_start(capture, cancel) {
            return;
        }
        let result = (|| {
            ensure!(
                self.running.load(Ordering::Acquire) && !cancel.is_raised(),
                "capture cancelled before program startup"
            );
            start(self)
        })();
        if let Err(error) = result {
            warn!(event = "capture_stream_start_failed", capture, error = %format_args!("{error:#}"));
            self.stop_desktop_capture(capture);
            self.refuse_desktop_capture(capture);
        }
    }

    pub(super) fn take_pending_capture_start(
        &mut self,
        capture: u64,
        cancel: &Arc<seeddesk_wait::Flag>,
    ) -> bool {
        if !self
            .pending_capture_starts
            .get(&capture)
            .is_some_and(|pending| Arc::ptr_eq(&pending.cancel, cancel))
        {
            return false;
        }
        self.pending_capture_starts.remove(&capture);
        true
    }

    fn finish_registered_capture_start(
        &mut self,
        start: RegisteredCaptureStart,
        runtime_directory: PathBuf,
        started: Result<StartedApplication>,
    ) -> Result<()> {
        let RegisteredCaptureStart {
            monitor_output,
            capture,
            application_id,
            source,
            cursor_mode,
            scale_percent,
            frames_per_second,
            first,
            ..
        } = start;
        let StartedApplication {
            admission: _,
            mut child,
            socket_guard,
            // The pipe is read until the helper ends; its tail is for crash capsules.
            output: _,
        } = match started {
            Ok(started) => started,
            Err(error) => {
                remove_application_runtime_directory(&runtime_directory);
                return Err(error);
            }
        };
        if !self.capture_monitor_matches(&source, monitor_output.as_ref()) {
            terminate_child_process_group(child, "retired capture source");
            remove_application_runtime_directory(&runtime_directory);
            bail!("the selected monitor was disconnected before capture started");
        }
        let Some(sink) = child.stdin.take() else {
            terminate_child_process_group(child, "capture stream sink");
            remove_application_runtime_directory(&runtime_directory);
            bail!("the capture stream's program was started without an input to write to");
        };
        let process_group = child.id();
        let launch_start_ticks = process_start_ticks(process_group).ok();

        let (frames_out, frames_in) = mpsc::sync_channel(CAPTURE_QUEUE_FRAMES);
        let stopping = Arc::new(AtomicBool::new(false));
        let writer_stopping = Arc::clone(&stopping);
        let finished = self.capture_completion_sender.clone();
        let sink = CaptureSink::Registered(Box::new(PendingCaptureSink {
            sink: Some(sink),
            child: Some(child),
        }));
        let failed = Arc::new(AtomicBool::new(false));
        let writer_failed = Arc::clone(&failed);
        let discard_queued = Arc::new(
            seeddesk_wait::Flag::new().context("make the flag that revokes a capture stream")?,
        );
        let writer_discard_queued = Arc::clone(&discard_queued);
        // Create before spawning writer thread so FD exhaustion fails this start rather than
        // panicking the thread.
        let progress = Arc::new(
            CaptureProgress::new().context("make the wake that reports a capture's progress")?,
        );
        let writer_progress = Arc::clone(&progress);
        let writer = match seeddesk_wait::spawn(
            thread::Builder::new().name(format!("seeddesk-capture-{capture}")),
            move || {
                run_capture_writer(
                    capture,
                    &frames_in,
                    sink,
                    &writer_stopping,
                    &writer_failed,
                    &writer_discard_queued,
                    &writer_progress,
                    &finished,
                );
            },
        ) {
            Ok(writer) => writer,
            Err(error) => {
                remove_application_runtime_directory(&runtime_directory);
                return Err(error).context("start the thread that writes a capture stream");
            }
        };

        let interval = Duration::from_micros(1_000_000 / u64::from(frames_per_second));
        let mut stream = CaptureStream {
            capture,
            application_id: application_id.clone(),
            service_instance: None,
            monitor_output,
            source,
            cursor_mode,
            scale_percent,
            width: first.width,
            height: first.height,
            frames_per_second,
            interval,
            composed_in: Duration::ZERO,
            started: crate::clock::behaviour(),
            blackout: Duration::ZERO,
            frames: 1,
            timer: None,
            frames_out: Some(frames_out),
            stopping,
            writer: Some(writer),
            progress: Some(progress),
            process_group: Some(process_group),
            runtime_directory: Some(runtime_directory),
            _socket_guard: Some(socket_guard),
            last_frame: Arc::new(Vec::new()),
            failed,
            discard_queued,
        };
        // Reuses the already-composed validation frame as frame 0 instead of composing two frames
        // in the same instant.
        let first = Arc::new(first.pixels);
        stream.last_frame = Arc::clone(&first);
        if !stream.hand_over(CaptureFrame {
            index: 0,
            pixels: first,
        }) {
            stream.stopping.store(true, Ordering::Release);
            stream.discard_queued.raise();
            stream.frames_out = None;
            if let Some(group) = stream.process_group {
                kill_child_process_group(group);
            }
            if let Some(directory) = &stream.runtime_directory {
                remove_application_runtime_directory(directory);
            }
            bail!("generic capture destination closed before its first frame");
        }
        let first_deadline = stream.next_frame_deadline(crate::clock::behaviour());
        match self.insert_capture_timer(capture, Timer::from_deadline(first_deadline)) {
            Ok(token) => stream.timer = token,
            Err(error) => {
                // Without a timer nothing would ever compose a second frame,
                // so the stream ends here rather than standing as a recording
                // of one picture.
                stream.stopping.store(true, Ordering::Release);
                stream.frames_out = None;
                if let Some(process_group) = stream.process_group {
                    kill_child_process_group(process_group);
                }
                if let Some(runtime_directory) = &stream.runtime_directory {
                    remove_application_runtime_directory(runtime_directory);
                }
                return Err(anyhow!("insert the timer of a capture stream: {error}"));
            }
        }
        info!(
            event = "capture_stream_started",
            monotonic_micros = u64::try_from(crate::clock::behaviour_monotonic().as_micros()).unwrap_or(u64::MAX),
            capture,
            %application_id,
            application_session = %self.application_session.run_id,
            launch_pid = process_group,
            launch_start_ticks,
            width = stream.width,
            height = stream.height,
            frames_per_second,
            scale_percent,
            source = match &stream.source {
                DesktopCaptureSource::DesktopRegion { .. } => "desktop_region",
                DesktopCaptureSource::Monitor { .. } => "monitor",
                DesktopCaptureSource::Window { .. } => "window",
            }
        );
        self.capture_streams.push(stream);
        self.publish_capture_streams();
        Ok(())
    }

    /// Starts an application-facing capture whose renderer source, descriptor, pacing, and lifetime
    /// are broker-owned while source selection stays the generation's policy.
    pub(super) fn start_generic_capture(
        &mut self,
        capture: u64,
        source: DesktopCaptureSource,
        destination: DesktopCaptureDestination,
        cursor_mode: DesktopCaptureCursorMode,
        scale_percent: u32,
        frames_per_second: u32,
    ) -> Result<()> {
        validate_capture_stream(source.region(), scale_percent, frames_per_second)
            .context("the generation asked for an invalid generic capture stream")?;
        if self.pending_capture_starts.contains_key(&capture)
            || self
                .capture_streams
                .iter()
                .any(|stream| stream.capture == capture)
        {
            bail!("capture stream {capture} is already running");
        }
        let application_capture = matches!(
            &destination,
            DesktopCaptureDestination::ServiceDescriptor { .. }
        );
        let monitor_output = self.capture_monitor_output(&source);
        let first = self
            .compose_capture_source(&source, scale_percent, cursor_mode, application_capture)
            .context("compose the first frame of a generic capture stream")?;

        let (
            application_id,
            service_instance,
            sink,
            process_group,
            launch_start_ticks,
            runtime_directory,
            socket_guard,
        ): (
            _,
            _,
            _,
            Option<u32>,
            Option<u64>,
            Option<PathBuf>,
            Option<ApplicationSocketGuard>,
        ) = match destination {
            DesktopCaptureDestination::ServiceDescriptor { request } => {
                let (application_id, application_instance) = self
                    .desktop_service_requests
                    .iter()
                    .find(|pending| pending.request == request)
                    .map(|pending| (pending.application_id.clone(), pending.application_instance))
                    .with_context(|| {
                        format!("desktop service request {request} is no longer pending")
                    })?;
                let descriptor = self.take_desktop_service_descriptor(request)?;
                set_nonblocking(descriptor.as_raw_fd())
                    .context("make the live capture destination nonblocking")?;
                (
                    application_id,
                    Some(application_instance),
                    CaptureSink::Descriptor(File::from(descriptor)),
                    None,
                    None,
                    None,
                    None,
                )
            }
            DesktopCaptureDestination::RegisteredApplication {
                application_id,
                parameters,
            } => {
                let application = self
                    .application_registry
                    .applications
                    .get(&application_id)
                    .with_context(|| {
                        format!(
                            "active generation asked to stream into undeclared application {application_id:?}"
                        )
                    })?
                    .clone();
                validate_launch_parameters(&application.spec, &parameters)?;
                let serial = self.next_application_runtime;
                self.next_application_runtime = self.next_application_runtime.saturating_add(1);

                return self.begin_registered_capture_start(
                    application,
                    parameters,
                    RegisteredCaptureStart {
                        monitor_output,
                        capture,
                        application_id,
                        source,
                        cursor_mode,
                        scale_percent,
                        frames_per_second,
                        first,
                        serial,
                        announce: true,
                    },
                );
            }
        };

        let queue_frames = if service_instance.is_some() {
            1
        } else {
            CAPTURE_QUEUE_FRAMES
        };
        let (frames_out, frames_in) = mpsc::sync_channel(queue_frames);
        let finished = self.capture_completion_sender.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let writer_stopping = Arc::clone(&stopping);
        let failed = Arc::new(AtomicBool::new(false));
        let writer_failed = Arc::clone(&failed);
        let discard_queued = Arc::new(
            seeddesk_wait::Flag::new().context("make the flag that revokes a capture stream")?,
        );
        let writer_discard_queued = Arc::clone(&discard_queued);
        // Made here rather than on the writer's thread, where a refused
        // descriptor could only end the broker instead of this start.
        let progress = Arc::new(
            CaptureProgress::new().context("make the wake that reports a capture's progress")?,
        );
        let writer_progress = Arc::clone(&progress);
        let writer = match seeddesk_wait::spawn(
            thread::Builder::new().name(format!("seeddesk-capture-{capture}")),
            move || {
                run_capture_writer(
                    capture,
                    &frames_in,
                    sink,
                    &writer_stopping,
                    &writer_failed,
                    &writer_discard_queued,
                    &writer_progress,
                    &finished,
                );
            },
        ) {
            Ok(writer) => writer,
            Err(error) => {
                if let Some(runtime_directory) = &runtime_directory {
                    remove_application_runtime_directory(runtime_directory);
                }
                return Err(error).context("start the generic capture writer");
            }
        };
        let interval = Duration::from_micros(1_000_000 / u64::from(frames_per_second));
        let mut stream = CaptureStream {
            capture,
            application_id: application_id.clone(),
            service_instance,
            monitor_output,
            source,
            cursor_mode,
            scale_percent,
            width: first.width,
            height: first.height,
            frames_per_second,
            interval,
            composed_in: Duration::ZERO,
            started: crate::clock::behaviour(),
            blackout: Duration::ZERO,
            frames: 1,
            timer: None,
            frames_out: Some(frames_out),
            stopping,
            writer: Some(writer),
            progress: Some(progress),
            process_group,
            runtime_directory,
            _socket_guard: socket_guard,
            last_frame: Arc::new(Vec::new()),
            failed,
            discard_queued,
        };
        let first = Arc::new(first.pixels);
        stream.last_frame = Arc::clone(&first);
        if !stream.hand_over(CaptureFrame {
            index: 0,
            pixels: first,
        }) {
            stream.stopping.store(true, Ordering::Release);
            stream.discard_queued.raise();
            stream.frames_out = None;
            if let Some(process_group) = stream.process_group {
                kill_child_process_group(process_group);
            }
            if let Some(runtime_directory) = &stream.runtime_directory {
                remove_application_runtime_directory(runtime_directory);
            }
            bail!("generic capture destination closed before its first frame");
        }
        match self.insert_capture_timer(capture, Timer::from_duration(interval)) {
            Ok(token) => stream.timer = token,
            Err(error) => {
                stream.failed.store(true, Ordering::Release);
                stream.stopping.store(true, Ordering::Release);
                stream.discard_queued.raise();
                stream.frames_out = None;
                if let Some(process_group) = stream.process_group {
                    kill_child_process_group(process_group);
                }
                if let Some(runtime_directory) = &stream.runtime_directory {
                    remove_application_runtime_directory(runtime_directory);
                }
                return Err(anyhow!("insert generic capture timer: {error}"));
            }
        }
        info!(
            event = "capture_stream_started",
            monotonic_micros = u64::try_from(crate::clock::behaviour_monotonic().as_micros()).unwrap_or(u64::MAX),
            capture,
            application_id = %application_id,
            application_session = %self.application_session.run_id,
            launch_pid = process_group,
            launch_start_ticks,
            width = stream.width,
            height = stream.height,
            frames_per_second,
            scale_percent,
            source = match &stream.source {
                DesktopCaptureSource::DesktopRegion { .. } => "desktop_region",
                DesktopCaptureSource::Monitor { .. } => "monitor",
                DesktopCaptureSource::Window { .. } => "window",
            }
        );
        self.capture_streams.push(stream);
        self.publish_capture_streams();
        if self.capture_started_sender.send(capture).is_err() {
            self.stop_desktop_capture(capture);
            bail!("capture-start event channel is closed");
        }
        Ok(())
    }

    pub(super) fn capture_image_to_service(
        &mut self,
        capture: u64,
        source: DesktopCaptureSource,
        request: u64,
        format: ClipboardImageFormat,
        cursor_mode: DesktopCaptureCursorMode,
        scale_percent: u32,
    ) {
        self.capture_service_image(capture, request, format, |runtime| {
            runtime
                .compose_capture_source(&source, scale_percent, cursor_mode, true)
                .map(|pixels| (pixels, None))
        });
    }

    /// Shared still writer admission and cancellation for live and retained
    /// sources. The closure produces only the pixels this descriptor may get.
    fn capture_service_image(
        &mut self,
        capture: u64,
        request: u64,
        format: ClipboardImageFormat,
        compose: impl FnOnce(&mut Self) -> Result<(ComposedRegion, Option<HeldDesktopOutput>)>,
    ) {
        let attempted = (|| -> Result<(ComposedRegion, File, DesktopApplicationInstance, Option<HeldDesktopOutput>)> {
            if capture == 0 || request == 0 {
                bail!("image capture and request identities must be nonzero");
            }
            if self.image_captures.len() >= MAX_PENDING_CAPTURE_IMAGES {
                bail!("The picture encoder is busy. Try again when a pending picture finishes.");
            }
            if self.pending_capture_starts.contains_key(&capture)
                || self.image_captures.contains_key(&capture)
                || self
                    .capture_streams
                    .iter()
                    .any(|stream| stream.capture == capture)
            {
                bail!("capture identity {capture} is already in use");
            }
            let application_instance = self
                .desktop_service_requests
                .iter()
                .find(|pending| pending.request == request && !pending.transport_retired)
                .with_context(|| format!("desktop service request {request} is no longer pending"))?
                .application_instance;
            let descriptor = self.take_desktop_service_descriptor(request)?;
            let destination = File::from(descriptor);
            let metadata = destination
                .metadata()
                .context("inspect application-requested image destination")?;
            let flags = unsafe {
                // SAFETY: F_GETFL reads flags from the live descriptor owned
                // by `destination` without changing its lifetime.
                libc::fcntl(destination.as_raw_fd(), libc::F_GETFL)
            };
            let offset = unsafe {
                // SAFETY: SEEK_CUR with a zero displacement only reads the
                // current position of this live regular-file descriptor.
                libc::lseek(destination.as_raw_fd(), 0, libc::SEEK_CUR)
            };
            if !metadata.file_type().is_file()
                || metadata.uid() != self.application_session.uid
                || metadata.len() != 0
                || metadata.nlink() != 1
                || metadata.permissions().mode() & 0o777 != 0o600
                || flags < 0
                || flags & libc::O_ACCMODE == libc::O_RDONLY
                || flags & libc::O_APPEND != 0
                || offset != 0
            {
                bail!("application-requested image destination is not a fresh private file");
            }
            let (composed, held_source) =
                compose(self).context("compose the application-requested still image")?;
            Ok((composed, destination, application_instance, held_source))
        })();
        let (composed, mut destination, application_instance, held_source) = match attempted {
            Ok(attempted) => attempted,
            Err(_error) => {
                error!(
                    event = "image_capture_refused",
                    capture,
                    failure = "validation_or_resource"
                );
                let _ = self.image_completion_sender.send(FinishedImageCapture {
                    capture,
                    width: 0,
                    height: 0,
                    outcome: DesktopCaptureOutcome::Failed,
                });
                return;
            }
        };
        let width = composed.width;
        let height = composed.height;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.image_captures.insert(
            capture,
            ActiveImageCapture {
                request,
                application_instance,
                cancelled: cancelled.clone(),
                held_source,
            },
        );
        let sender = self.image_completion_sender.clone();
        let worker = thread::Builder::new()
            .name(format!("seeddesk-image-{capture}"))
            .spawn(move || {
                let written = (|| -> Result<()> {
                    if cancelled.load(Ordering::Acquire) {
                        bail!("application-requested image was cancelled before encoding");
                    }
                    let encoded = match format {
                        ClipboardImageFormat::Png => {
                            png::encode_rgba(width, height, &composed.pixels)
                                .context("encode application-requested PNG")?
                        }
                    };
                    if cancelled.load(Ordering::Acquire) {
                        bail!("application-requested image was cancelled before writing");
                    }
                    destination
                        .write_all(&encoded)
                        .context("write application-requested image")?;
                    destination
                        .flush()
                        .context("flush application-requested image")?;
                    if cancelled.load(Ordering::Acquire) {
                        destination
                            .set_len(0)
                            .context("erase cancelled application-requested image")?;
                        bail!("application-requested image was cancelled while writing");
                    }
                    Ok(())
                })();
                let outcome = if written.is_err() {
                    error!(
                        event = "image_capture_write_failed",
                        capture,
                        failure = "encoding_or_destination"
                    );
                    DesktopCaptureOutcome::Failed
                } else {
                    DesktopCaptureOutcome::Completed
                };
                if sender
                    .send(FinishedImageCapture {
                        capture,
                        width,
                        height,
                        outcome,
                    })
                    .is_err()
                {
                    warn!(event = "image_capture_completion_undeliverable", capture);
                }
            });
        if let Err(error) = worker {
            self.image_captures.remove(&capture);
            error!(event = "image_capture_thread_failed", capture, %error);
            let _ = self.image_completion_sender.send(FinishedImageCapture {
                capture,
                width: 0,
                height: 0,
                outcome: DesktopCaptureOutcome::Failed,
            });
        }
    }

    pub(super) fn finish_image_capture(&mut self, mut finished: FinishedImageCapture) {
        if self
            .image_captures
            .remove(&finished.capture)
            .is_some_and(|capture| {
                capture.cancelled.load(Ordering::Acquire)
                    || capture
                        .held_source
                        .as_ref()
                        .is_some_and(|source| self.validate_held_native_source(source).is_err())
            })
        {
            finished.outcome = DesktopCaptureOutcome::Failed;
        }
        info!(
            event = "image_capture_finished",
            capture = finished.capture,
            width = finished.width,
            height = finished.height,
            outcome = match finished.outcome {
                DesktopCaptureOutcome::Completed => "completed",
                DesktopCaptureOutcome::Failed => "failed",
                DesktopCaptureOutcome::Kept { .. } => "kept",
            }
        );
        self.dispatch_desktop_event(DesktopEvent::DesktopImageCaptured {
            capture: finished.capture,
            width: finished.width,
            height: finished.height,
            outcome: finished.outcome,
        });
    }

    /// Installs the live stream's timer. A headless capture's identical callback
    /// is driven by the session's manual clock instead of the host's clock.
    fn insert_capture_timer(
        &self,
        capture: u64,
        timer: Timer,
    ) -> Result<Option<RegistrationToken>> {
        #[cfg(test)]
        if self.controlled_capture_clock() {
            return Ok(None);
        }
        self.loop_handle
            .insert_source(timer, move |_, _, runtime| {
                runtime.advance_desktop_capture(capture)
            })
            .map(Some)
            .map_err(|error| anyhow!("{error}"))
    }

    pub(super) fn advance_desktop_capture(&mut self, capture: u64) -> TimeoutAction {
        let _span = performance::span(Phase::CaptureFrame);
        let Some(index) = self
            .capture_streams
            .iter()
            .position(|stream| stream.capture == capture)
        else {
            return TimeoutAction::Drop;
        };
        let (source, cursor_mode, scale_percent, interval, application_capture) = {
            let stream = &self.capture_streams[index];
            (
                stream.source.clone(),
                stream.cursor_mode,
                stream.scale_percent,
                stream.interval,
                stream.service_instance.is_some(),
            )
        };
        // While switched away from VT, advance blackout (portal) or repeat last frame (local) to
        // keep audio wall-clock sync.
        if !self.render_submission.may_submit(&self.model) {
            if application_capture {
                self.capture_streams[index].blackout += interval;
            } else {
                self.repeat_last_capture_frame(index);
            }
            return self.next_capture_frame_timeout(index);
        }
        let composing = crate::clock::behaviour();
        let composition = if self
            .capture_monitor_matches(&source, self.capture_streams[index].monitor_output.as_ref())
        {
            self.compose_capture_source(&source, scale_percent, cursor_mode, application_capture)
        } else {
            Err(anyhow!("the selected monitor was disconnected"))
        };
        self.capture_streams[index].composed_in =
            crate::clock::behaviour().saturating_duration_since(composing);
        let composed = match composition {
            Ok(composed) => composed,
            Err(error) => {
                // Free desktop-region recordings pause when displays vanish, whereas connector- or
                // window-pinned sources must end on disappearance rather than ever switching
                // identity.
                debug!(
                    event = "capture_frame_skipped",
                    capture,
                    error = %format_args!("{error:#}")
                );
                if !matches!(source, DesktopCaptureSource::DesktopRegion { .. }) {
                    if application_capture {
                        self.capture_streams[index]
                            .failed
                            .store(true, Ordering::Release);
                    }
                    self.capture_streams[index].timer = None;
                    self.end_desktop_capture(index);
                    return TimeoutAction::Drop;
                }
                if application_capture {
                    self.capture_streams[index].blackout += interval;
                } else {
                    self.repeat_last_capture_frame(index);
                }
                return self.next_capture_frame_timeout(index);
            }
        };
        let stream = &mut self.capture_streams[index];
        // Raw capture frames carry no dimension headers, so any shape mismatch from the negotiated
        // size ends the stream rather than corrupting output.
        if composed.width != stream.width || composed.height != stream.height {
            error!(
                event = "capture_stream_reshaped",
                capture,
                width = composed.width,
                height = composed.height,
                expected_width = stream.width,
                expected_height = stream.height,
                "the recording ends here, because its frames would no longer be the shape its program was told"
            );
            stream.failed.store(true, Ordering::Release);
            stream.timer = None;
            self.end_desktop_capture(index);
            return TimeoutAction::Drop;
        }
        let frame = stream.frame_index_at(crate::clock::behaviour());
        stream.frames = frame.saturating_add(1);
        let pixels = Arc::new(composed.pixels);
        stream.last_frame = Arc::clone(&pixels);
        let delivered = stream.hand_over(CaptureFrame {
            index: frame,
            pixels,
        });
        self.publish_capture_streams();
        if delivered {
            self.next_capture_frame_timeout(index)
        } else {
            // The writer is gone, so nothing further can be handed over. Its
            // own completion report is already on its way and is what takes
            // the stream off the desktop.
            self.capture_streams[index].timer = None;
            TimeoutAction::Drop
        }
    }

    fn next_capture_frame_timeout(&self, index: usize) -> TimeoutAction {
        self.capture_streams
            .get(index)
            .map_or(TimeoutAction::Drop, |stream| {
                TimeoutAction::ToInstant(stream.next_frame_deadline(crate::clock::behaviour()))
            })
    }

    /// Advances wall-clock frame count without reading a framebuffer while a desktop-region source
    /// is unavailable; closed window sources must end instead of freezing.
    fn repeat_last_capture_frame(&mut self, index: usize) {
        let stream = &mut self.capture_streams[index];
        let frame = stream.frame_index_at(crate::clock::behaviour());
        stream.frames = frame.saturating_add(1);
        let pixels = Arc::clone(&stream.last_frame);
        stream.hand_over(CaptureFrame {
            index: frame,
            pixels,
        });
        self.publish_capture_streams();
    }

    /// Stops composing and closes consumer input, keeping the stream listed until the consumer
    /// finishes so `DesktopCaptureEnded` names an existing file.
    fn end_desktop_capture(&mut self, index: usize) {
        let Some(stream) = self.capture_streams.get_mut(index) else {
            return;
        };
        if let Some(timer) = stream.timer.take() {
            self.loop_handle.remove(timer);
        }
        let stream = &mut self.capture_streams[index];
        // Set before dropping frames_out so writer aborts queued frames and closes audio inputs
        // immediately.
        stream.stopping.store(true, Ordering::Release);
        // Portal streams are live capabilities, not files: on Stop/Lock, discard queued frames so
        // EOF reaches PipeWire promptly without leaking pre-revocation pixels; local recorders
        // still drain.
        if stream.service_instance.is_some() {
            stream.discard_queued.raise();
        }
        if stream.frames_out.take().is_some() {
            info!(
                event = "capture_stream_closing",
                monotonic_micros = u64::try_from(crate::clock::behaviour_monotonic().as_micros()).unwrap_or(u64::MAX),
                capture = stream.capture,
                application_session = %self.application_session.run_id,
                frames = stream.frames,
                application_id = %stream.application_id
            );
        }
    }

    pub(super) fn stop_desktop_capture(&mut self, capture: u64) {
        if let Some(pending) = self.pending_capture_starts.get(&capture) {
            pending.cancel.raise();
            return;
        }
        if let Some(image) = self.image_captures.get(&capture) {
            image.cancelled.store(true, Ordering::Release);
            return;
        }
        let Some(index) = self
            .capture_streams
            .iter()
            .position(|stream| stream.capture == capture)
        else {
            // A stream whose program stopped by itself has already ended, and
            // a desktop asking for that again is ordinary rather than wrong.
            return;
        };
        self.end_desktop_capture(index);
    }

    pub(super) fn stop_service_captures_for_instance(
        &mut self,
        application_instance: DesktopApplicationInstance,
    ) {
        self.stop_input_streams_for_owner(application_instance);
        for image in self
            .image_captures
            .values()
            .filter(|image| image.application_instance == application_instance)
        {
            image.cancelled.store(true, Ordering::Release);
        }
        let captures = self
            .capture_streams
            .iter()
            .filter(|stream| stream.service_instance == Some(application_instance))
            .map(|stream| stream.capture)
            .collect::<Vec<_>>();
        for capture in captures {
            self.stop_desktop_capture(capture);
        }
    }

    pub(super) fn stop_all_service_captures(&mut self) {
        self.stop_all_input_streams();
        for image in self.image_captures.values() {
            image.cancelled.store(true, Ordering::Release);
        }
        let captures = self
            .capture_streams
            .iter()
            .filter(|stream| stream.service_instance.is_some())
            .map(|stream| stream.capture)
            .collect::<Vec<_>>();
        for capture in captures {
            self.stop_desktop_capture(capture);
        }
    }

    pub(super) fn cancel_image_captures_for_request(&self, request: u64) {
        for image in self
            .image_captures
            .values()
            .filter(|image| image.request == request)
        {
            image.cancelled.store(true, Ordering::Release);
        }
    }

    /// Removes a finished stream and notifies the generation; even failed-to-start streams must
    /// emit completion so the UI never stays stuck showing an active recording.
    pub(super) fn finish_desktop_capture(&mut self, finished: FinishedCapture) {
        if !finished.complete {
            if self
                .capture_streams
                .iter()
                .any(|stream| stream.capture == finished.capture)
            {
                for loss in finished.audio_lost {
                    self.dispatch_desktop_event(DesktopEvent::DesktopCaptureAudioLost {
                        capture: finished.capture,
                        loss,
                    });
                }
            }
            return;
        }

        if let Some(index) = self
            .capture_streams
            .iter()
            .position(|stream| stream.capture == finished.capture)
        {
            let stream = self.capture_streams.remove(index);
            if let Some(timer) = stream.timer {
                self.loop_handle.remove(timer);
            }
            if let Some(runtime_directory) = &stream.runtime_directory {
                remove_application_runtime_directory(runtime_directory);
            }
            self.publish_capture_streams();
            info!(
                event = "capture_stream_ended",
                capture = finished.capture,
                application_session = %self.application_session.run_id,
                frames = finished.frames,
                outcome = match finished.outcome {
                    DesktopCaptureOutcome::Completed => "completed",
                    DesktopCaptureOutcome::Failed => "failed",
                DesktopCaptureOutcome::Kept {..} => "kept",
                },
                application_id = %stream.application_id
            );
        }
        self.dispatch_desktop_event(DesktopEvent::DesktopCaptureEnded {
            capture: finished.capture,
            frames: finished.frames,
            outcome: finished.outcome,
            audio_lost: finished.audio_lost,
        });
    }

    /// Send via capture_completion_sender so refusal lands on a later loop turn instead of
    /// re-entering dispatch.
    pub(super) fn refuse_desktop_capture(&self, capture: u64) {
        if self.pending_capture_starts.contains_key(&capture)
            || self
                .capture_streams
                .iter()
                .any(|stream| stream.capture == capture)
        {
            // The handle names a stream that is running, which is one of the
            // reasons a start is refused. Answering would end the desktop's
            // account of a recording that is still being written.
            return;
        }
        if self
            .capture_completion_sender
            .send(FinishedCapture {
                capture,
                frames: 0,
                outcome: DesktopCaptureOutcome::Failed,
                audio_lost: Vec::new(),
                complete: true,
            })
            .is_err()
        {
            error!(
                event = "capture_refusal_undeliverable",
                capture, "the capture completion channel is closed"
            );
        }
    }

    /// Restates the live streams in the desktop state the generation is
    /// offered. The streams themselves are the broker's; this is the account
    /// of them a desktop reads.
    fn publish_capture_streams(&mut self) {
        self.wayland.desktop_captures = self
            .capture_streams
            .iter()
            .map(CaptureStream::reported)
            .collect();
    }

    /// Begins closing every live stream without waiting for its program.
    /// Used before applying a locked state as well as at shutdown, so a
    /// capture can never read through the lock curtain.
    fn begin_closing_all_desktop_captures(&mut self) {
        for pending in self.pending_capture_starts.values() {
            pending.cancel.raise();
        }
        for index in 0..self.capture_streams.len() {
            self.end_desktop_capture(index);
        }
    }

    /// Closes all captures before the lock curtain and waits for sound sources to close;
    /// unconfirmed helpers have their process group killed so no microphone stays live behind the
    /// curtain.
    pub(super) fn close_capture_sources_before_exclusive(&mut self) {
        self.close_capture_sources_before(
            CAPTURE_FINALIZATION.deadline(CAPTURE_EXCLUSIVE_FINALIZATION_TIMEOUT),
        );
    }

    pub(super) fn close_capture_sources_before(&mut self, mut deadline: Instant) {
        self.begin_closing_all_desktop_captures();
        let protection = &super::power_service::SESSION_PROTECTION;
        // Without a wake for protection, a writer is still waited for; only
        // the shorter deadline protection asks for is noticed late.
        let raised = protection.wake().ok();
        let mut urgent = false;
        for stream in &mut self.capture_streams {
            let Some(writer) = stream.writer.as_ref() else {
                continue;
            };
            if !urgent && protection.is_pending() {
                urgent = true;
                deadline = deadline.min(CAPTURE_FINALIZATION.deadline(Duration::from_millis(100)));
            }
            match await_capture_release(
                writer,
                stream.progress.as_deref(),
                raised.as_deref(),
                deadline,
            ) {
                CaptureRelease::Finished => {
                    let writer = stream
                        .writer
                        .take()
                        .expect("the finished capture writer is present");
                    let _ = writer.join();
                }
                CaptureRelease::SourcesClosed => {
                    info!(
                        event = "capture_stream_finishing_behind_lock",
                        capture = stream.capture
                    );
                }
                CaptureRelease::Overdue => {
                    if let Some(process_group) = stream.process_group {
                        kill_child_process_group(process_group);
                        warn!(
                            event = "capture_stream_privacy_stop",
                            capture = stream.capture,
                            "the capture helper exceeded the lock privacy deadline and its process group was stopped"
                        );
                    }
                }
            }
        }
    }

    /// Ends every live stream, then gives each program a bounded chance to
    /// finish its file before the session itself goes away.
    pub(super) fn stop_every_desktop_capture(&mut self) {
        self.begin_closing_all_desktop_captures();
        let deadline = CAPTURE_SESSION_SHUTDOWN.deadline(CAPTURE_SESSION_SHUTDOWN_TIMEOUT);
        for stream in &mut self.capture_streams {
            let Some(writer) = stream.writer.take() else {
                continue;
            };
            if writer
                .wait(&CAPTURE_SESSION_SHUTDOWN.until(deadline))
                .unwrap_or(false)
            {
                let _ = writer.join();
            } else if let Some(process_group) = stream.process_group {
                kill_child_process_group(process_group);
                warn!(
                    event = "capture_stream_unfinished",
                    capture = stream.capture,
                    "the session stopped before this recording's program finished, so its process group was stopped"
                );
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureRelease {
    Finished,
    SourcesClosed,
    Overdue,
}

/// Waits until a capture writer finishes, its recorder reports all sound
/// sources closed, or `deadline` passes (tightened to 100 ms if session
/// protection arrives while waiting).
pub(super) fn await_capture_release(
    writer: &seeddesk_wait::Thread<()>,
    progress: Option<&CaptureProgress>,
    raised: Option<&seeddesk_wait::Wake>,
    mut deadline: Instant,
) -> CaptureRelease {
    let protection = &super::power_service::SESSION_PROTECTION;
    let mut urgent = false;
    loop {
        if !urgent && protection.is_pending() {
            urgent = true;
            deadline = deadline.min(CAPTURE_FINALIZATION.deadline(Duration::from_millis(100)));
        }
        let mut watched = vec![(writer.as_fd(), seeddesk_wait::Interest::Readable)];
        if let Some(progress) = progress {
            watched.push((
                progress.sources_closed.as_fd(),
                seeddesk_wait::Interest::Readable,
            ));
        }
        let raised_slot = raised.filter(|_| !urgent).map(|raised| {
            let slot = watched.len();
            watched.push((raised.as_fd(), seeddesk_wait::Interest::Readable));
            slot
        });
        match seeddesk_wait::first_ready(&watched, &CAPTURE_FINALIZATION.until(deadline)) {
            Ok(Some(slot)) if Some(slot) == raised_slot => {
                if let Some(raised) = raised {
                    let _ = raised.clear();
                }
            }
            _ => break,
        }
    }
    if writer.is_finished() {
        CaptureRelease::Finished
    } else if progress.is_some_and(|progress| progress.sources_closed.is_raised()) {
        CaptureRelease::SourcesClosed
    } else {
        CaptureRelease::Overdue
    }
}

fn blend_premultiplied_rgba_over_opaque(dst: &mut [u8], src: [u8; 4]) {
    let inv = u16::from(255 - src[3]);
    for (channel, value) in dst.iter_mut().zip(src).take(3) {
        *channel = (u16::from(value) + (u16::from(*channel) * inv + 127) / 255).min(255) as u8;
    }
    dst[3] = 255;
}

fn blend_cursor_spans_rgba8(
    pixels: &mut [u8],
    grid: scene::OutputGrid,
    pointer: crate::model::Point,
    cursor: &[CursorSpan],
) {
    let stride = grid.device_width as usize * 4;
    for span in cursor.iter().rev() {
        let Some(rect) = scene::cursor_rect(pointer, grid, *span) else {
            continue;
        };
        for y in rect.y..rect.y + rect.height {
            let row = y as usize * stride;
            for x in rect.x..rect.x + rect.width {
                let off = row + x as usize * 4;
                blend_premultiplied_rgba_over_opaque(&mut pixels[off..off + 4], rect.rgba);
            }
        }
    }
}

fn blend_bgra_cursor_onto_rgba8(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    origin: (i32, i32),
    size: (u32, u32),
    bgra: &[u8],
) {
    let dst_w = i64::from(width);
    let dst_h = i64::from(height);
    let src_w = i64::from(size.0);
    let src_h = i64::from(size.1);
    let x0 = i64::from(origin.0).max(0);
    let y0 = i64::from(origin.1).max(0);
    let x1 = (i64::from(origin.0) + src_w).min(dst_w);
    let y1 = (i64::from(origin.1) + src_h).min(dst_h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let dst_stride = width as usize * 4;
    let src_stride = size.0 as usize * 4;
    for dst_y in y0..y1 {
        let src_y = (dst_y - i64::from(origin.1)) as usize;
        let dst_row = dst_y as usize * dst_stride;
        let src_row = src_y * src_stride;
        for dst_x in x0..x1 {
            let src_x = (dst_x - i64::from(origin.0)) as usize;
            let src_off = src_row + src_x * 4;
            let dst_off = dst_row + dst_x as usize * 4;
            let src_rgba = [
                bgra[src_off + 2],
                bgra[src_off + 1],
                bgra[src_off],
                bgra[src_off + 3],
            ];
            blend_premultiplied_rgba_over_opaque(&mut pixels[dst_off..dst_off + 4], src_rgba);
        }
    }
}

fn crop_rgba8(pixels: &[u8], full_width: u32, crop: SmithayRectangle<i32, BufferCoord>) -> Vec<u8> {
    let crop_w = crop.size.w as usize;
    let crop_h = crop.size.h as usize;
    let src_stride = full_width as usize * 4;
    let dst_stride = crop_w * 4;
    let mut out = vec![0_u8; dst_stride * crop_h];
    for y in 0..crop_h {
        let src_off = (crop.loc.y as usize + y) * src_stride + crop.loc.x as usize * 4;
        let dst_off = y * dst_stride;
        out[dst_off..dst_off + dst_stride].copy_from_slice(&pixels[src_off..src_off + dst_stride]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_desktop_keeps_the_readbacks_own_allocation() {
        let composed = ComposedRegion {
            width: 1,
            height: 1,
            displays: 1,
            pixels: Arc::<[u8]>::from(&[1, 2, 3, 255][..]),
        };
        let readback = Arc::clone(&composed.pixels);
        let image = held_desktop_image("held".to_owned(), composed);
        assert!(Arc::ptr_eq(&image.pixels, &readback));
    }

    #[test]
    fn daemon_capture_cursor_and_crop_helpers_preserve_pixel_order() {
        let grid = scene::OutputGrid::unscaled(Rect {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
        });
        let mut pixels = vec![0_u8; 4 * 4 * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            *px = [10, 20, 30, 255];
        }
        // Front-to-back spans: first span (red) must win over second span (blue).
        let spans = [
            CursorSpan {
                dx: 0,
                dy: 0,
                width: 1024,
                height: 1024,
                rgba: [200, 0, 0, 255],
            },
            CursorSpan {
                dx: 0,
                dy: 0,
                width: 2048,
                height: 1024,
                rgba: [0, 0, 200, 255],
            },
        ];
        blend_cursor_spans_rgba8(
            &mut pixels,
            grid,
            crate::model::Point { x: 1.0, y: 1.0 },
            &spans,
        );
        assert_eq!(&pixels[(4 + 1) * 4..][..4], &[200, 0, 0, 255]);
        assert_eq!(&pixels[(4 + 2) * 4..][..4], &[0, 0, 200, 255]);

        // BGRA client cursor at (2, 2) swaps B<->R cleanly into RGBA.
        let bgra = [50_u8, 100, 150, 255];
        blend_bgra_cursor_onto_rgba8(&mut pixels, 4, 4, (2, 2), (1, 1), &bgra);
        assert_eq!(&pixels[(2 * 4 + 2) * 4..][..4], &[150, 100, 50, 255]);

        let cropped = crop_rgba8(
            &pixels,
            4,
            SmithayRectangle::new(
                SmithayPoint::<i32, BufferCoord>::from((1, 1)),
                SmithaySize::<i32, BufferCoord>::from((2, 2)),
            ),
        );
        assert_eq!(cropped.len(), 2 * 2 * 4);
        assert_eq!(&cropped[0..4], &[200, 0, 0, 255]);
        assert_eq!(&cropped[4..8], &[0, 0, 200, 255]);
        assert_eq!(&cropped[12..16], &[150, 100, 50, 255]);
    }
}
