use super::hardware_broker_frames::DrawerLog;
use super::*;

#[path = "hid.rs"]
pub(super) mod hid;

#[path = "display_capabilities.rs"]
mod display_capabilities;
pub(super) use display_capabilities::*;

#[path = "adaptive_sync.rs"]
mod adaptive_sync;
pub(super) use adaptive_sync::AdaptiveSync;

#[path = "jit_vblank.rs"]
pub(super) mod jit_vblank;
pub(super) use jit_vblank::{JitVblankPacer, LatchDecision};

#[path = "realtime_rest.rs"]
pub(super) mod realtime_rest;

#[path = "display_crtc_mapper.rs"]
mod display_crtc_mapper;
use display_crtc_mapper::DisplayCrtcMapper;

/// The virtual terminal this broker drives: its login's, as its unit names it,
/// fixed once before anything reads it and for the rest of the process.
static SESSION_VT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();

pub(super) fn adopt_session_vt(vt: u8) -> Result<()> {
    let vt = i32::from(vt);
    let fixed = *SESSION_VT.get_or_init(|| vt);
    ensure!(
        fixed == vt,
        "this broker already drives VT{fixed} and cannot also drive VT{vt}"
    );
    Ok(())
}

/// Promote the broker's main KMS/vblank compositor loop thread once at
/// hardware runtime startup. Never invoked by tests or `HeadlessSession`.
pub(super) fn promote_broker_kms_loop_thread() {
    let role = seeddesk_core::realtime::RealtimeRole::BrokerKmsLoop;
    match seeddesk_core::realtime::promote_current_thread(role) {
        seeddesk_core::realtime::PromotionOutcome::Realtime {
            priority,
            rttime_us,
        } => {
            info!(
                event = "thread_realtime_promoted",
                role = role.name(),
                priority,
                rttime_us
            );
        }
        seeddesk_core::realtime::PromotionOutcome::HighPriority { nice } => {
            info!(
                event = "thread_high_priority_fallback",
                role = role.name(),
                nice
            );
        }
        seeddesk_core::realtime::PromotionOutcome::Unchanged { reason } => {
            debug!(
                event = "thread_priority_unchanged",
                role = role.name(),
                reason
            );
        }
    }
}

/// Restores the broker's demoted realtime threads, off the loop: asking
/// `rtkit` and waiting for a thread to sleep both block.
pub(super) struct RealtimeRestorer {
    restoration: seeddesk_core::realtime::RealtimeRestoration,
    running: Option<mpsc::Receiver<bool>>,
    wake: smithay::reexports::calloop::LoopSignal,
}

impl RealtimeRestorer {
    pub(super) fn new(wake: smithay::reexports::calloop::LoopSignal) -> Self {
        Self {
            restoration: seeddesk_core::realtime::RealtimeRestoration::default(),
            running: None,
            wake,
        }
    }

    pub(super) fn due_in(&self) -> Option<Duration> {
        self.restoration.due_in(crate::clock::behaviour())
    }

    pub(super) fn maintain(&mut self) {
        let now = crate::clock::behaviour();
        if seeddesk_core::realtime::take_runaway_demotion() {
            warn!(
                event = "thread_realtime_demoted",
                reason = "rlimit_rttime_soft_limit"
            );
            log_restoration_plan(self.restoration.demoted(now));
        }
        if let Some(running) = &self.running {
            let restored = match running.try_recv() {
                Ok(restored) => restored,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => false,
            };
            self.running = None;
            if let Some(plan) = self.restoration.finished(restored, now) {
                log_restoration_plan(plan);
            }
        }
        let Some(attempt) = self.restoration.begin(now) else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let wake = self.wake.clone();
        let spawned = std::thread::Builder::new()
            .name("seeddesk-rt".to_owned())
            .spawn(move || {
                let restored = restore_realtime_threads(attempt);
                let _ = sender.send(restored);
                wake.wakeup();
            });
        match spawned {
            Ok(_) => self.running = Some(receiver),
            Err(error) => {
                warn!(event = "thread_realtime_restore_failed", attempt, %error);
                if let Some(plan) = self.restoration.finished(false, now) {
                    log_restoration_plan(plan);
                }
            }
        }
    }
}

fn log_restoration_plan(plan: seeddesk_core::realtime::RestorationPlan) {
    match plan {
        seeddesk_core::realtime::RestorationPlan::After(delay) => info!(
            event = "thread_realtime_restore_scheduled",
            delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)
        ),
        seeddesk_core::realtime::RestorationPlan::Exhausted => warn!(
            event = "thread_realtime_restore_exhausted",
            attempts = seeddesk_core::realtime::RESTORATION_ATTEMPTS
        ),
    }
}

fn restore_realtime_threads(attempt: u32) -> bool {
    use seeddesk_core::realtime::ThreadRestoration;
    let mut settled = true;
    for (role, outcome) in seeddesk_core::realtime::restore_demoted_threads() {
        settled &= outcome.settled();
        match outcome {
            ThreadRestoration::Restored {
                priority,
                rttime_us,
            } => info!(
                event = "thread_realtime_restored",
                role = role.name(),
                attempt,
                priority,
                rttime_us
            ),
            ThreadRestoration::Failed { reason } => warn!(
                event = "thread_realtime_restore_failed",
                role = role.name(),
                attempt,
                reason
            ),
            ThreadRestoration::AlreadyRealtime | ThreadRestoration::Gone => {}
        }
    }
    settled
}

/// The virtual terminal this broker drives; headless test sessions lack a login and drive the
/// console-login terminal.
pub(super) fn compositor_vt() -> i32 {
    #[cfg(test)]
    {
        SESSION_VT
            .get()
            .copied()
            .unwrap_or(i32::from(crate::VT_NUMBER))
    }
    #[cfg(not(test))]
    {
        *SESSION_VT
            .get()
            .expect("the broker fixes its login's virtual terminal before it starts")
    }
}

const ACTIVE_VT_PATH: &str = "/sys/class/tty/tty0/active";
pub(super) const VT_SWITCH_VERIFICATION_TIMEOUT: Duration = Duration::from_millis(250);
/// A VT switch waits for libseat and the kernel to pause the session.
pub(super) const VT_SWITCH_VERIFICATION: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.vt_switch_verification");

/// Identifies a SurfaceRuntime display: either a udev-discovered KMS connector/CRTC or a
/// hardware-free headless test display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum OutputKey {
    Kms(DrmNode, crtc::Handle),
    #[cfg(test)]
    Virtual(u32),
}

impl OutputKey {
    pub(super) fn kms(self) -> Option<(DrmNode, crtc::Handle)> {
        match self {
            Self::Kms(node, crtc) => Some((node, crtc)),
            #[cfg(test)]
            Self::Virtual(_) => None,
        }
    }
}

pub(super) enum OutputBacking {
    Kms {
        connector: connector::Handle,
        managed: ManagedOutput,
        jit_vblank: Box<JitVblankPacer>,
        cursor_lut: Box<rendering::cursor_lut::CursorLutCache>,
        daemon_scanout: Box<DaemonScanoutState>,
    },
    /// Headless test display with no scanout: only geometry, modes, and scale exist, and composed
    /// frames are left undrawn.
    #[cfg(test)]
    Virtual,
}

/// A connected connector retained independently of scanout custody. Native
/// records own no ManagedOutput, renderer buffers, planes or Wayland global.
pub(super) struct DisabledOutput {
    pub(super) connection: DisabledConnection,
    pub(super) inventory: DesktopDisplay,
    pub(super) configuration: DisplayConfiguration,
    pub(super) color: Option<(
        DesktopDisplay,
        crate::desktop_protocol::OutputColorDeclaration,
    )>,
}

pub(super) enum DisabledConnection {
    Kms {
        node: DrmNode,
        connector: connector::Handle,
    },
    #[cfg(test)]
    Virtual {
        index: u32,
        surface: Option<Box<SurfaceRuntime>>,
    },
}

pub(super) struct SurfaceRuntime {
    pub(super) backing: OutputBacking,
    pub(super) physical: Option<PhysicalDisplayMetadata>,
    /// True only after current native SDR state was inspected/reset and read
    /// back. The Mesa harness has no extra native color stage.
    pub(super) sdr_baseline_owned: bool,
    pub(super) color_resume_inventory: Option<DesktopDisplay>,
    pub(super) output: Output,
    pub(super) global: Option<GlobalId>,
    pub(super) model_index: usize,
    /// Logical-coordinate display rectangle (scanout size / scale_percent). All desktop coordinates
    /// are logical; only the render path converts to scanout pixels.
    pub(super) rectangle: Rect,
    pub(super) flip: FlipState,
    /// The connector's advertised modes, highest ranked first, deduplicated by
    /// their reported geometry and bounded by the protocol.
    pub(super) modes: Vec<DrmMode>,
    /// The mode currently scanning out; always one of `modes`.
    pub(super) mode: DrmMode,
    pub(super) scale_percent: u32,
    pub(super) orientation: DisplayOrientation,
    pub(super) mirror_of: Option<String>,
    pub(super) adaptive_sync: AdaptiveSync,
    pub(super) mirror_grid: Option<scene::OutputGrid>,
    pub(super) mirror_background: SolidColorBuffer,
    pub(super) primary: bool,
    /// The logical position the generation last asked for, if the layout it
    /// belonged to is still the one in force. `None` means this display takes
    /// its place from the default left-to-right layout.
    pub(super) position: Option<(i32, i32)>,
    pub(super) effect_watchdog: EffectWatchdog,
    pub(super) output_color: OutputColorStage,
    pub(super) scene_art: ShellArtState,
    /// The declared scene's background elements as this display last drew
    /// them, tracked apart from the overlay because the windows stand between
    /// the two.
    pub(super) background_art: ShellArtState,
    pub(super) background_layer: crate::compositor::rendering::BackgroundLayer,
    /// The cursor as this display last drew it, kept apart from the scene so
    /// that moving the pointer damages only the arrow and repaints only what
    /// the arrow uncovered.
    pub(super) cursor_art: ShellArtState,
    /// Blended single-image cursor moved via atomic commit instead of repaint. Empty until a
    /// small-enough cursor is declared; unused if no cursor plane.
    pub(super) cursor_plane: CursorPlaneState,
    pub(super) foreground_art: ShellArtState,
    pub(super) overlay_art: ShellArtState,
    pub(super) unmagnified_art: ShellArtState,
    pub(super) daemon_upload:
        Option<crate::compositor::rendering::daemon_upload::DaemonFrameTexture>,
    /// What the broker's own frames stand on while the theme's bundle draws
    /// behind the desktop.
    pub(super) daemon_background: crate::compositor::rendering::daemon_background::DaemonBackground,
    pub(super) overlay_planes: usize,
    pub(super) cursor_planes: usize,
    pub(super) scanout: Option<ScanoutBufferFormat>,
    /// Client buffers the frame currently on this output sampled or scanned
    /// out. Replaced only when KMS confirms the next frame, which makes
    /// Smithay's release-point signal follow the hardware's last possible use.
    pub(super) displayed_client_buffers: Vec<SurfaceBuffer>,
    /// The kernel reports a wrapping u32; clients receive one continuous u64
    /// sequence for as long as this output exists.
    pub(super) presentation_sequence: PresentationSequence,
    pub(super) frame_observation: frame_observation::OutputFrameObservation,
    /// Refreshes elapsed between presented frames from the vblank counter; kept separate from
    /// presentation_sequence so client-facing sequence never advances twice for one flip.
    pub(super) flip_cadence: FlipCadence,
    /// Whether this surface still owes its first lock frame under the active
    /// awake-lock grace window. Cleared once this surface queues a lock frame
    /// or is cleared.
    pub(super) pending_lock_frame: bool,
    /// Whether the last frame submitted to the render daemon for this output carried live
    /// particles, so the next vblank schedules at least one clearing frame once particles end.
    pub(super) daemon_had_particles: bool,
    /// Whether the render daemon said, while drawing this display's current
    /// frame, that its picture goes on moving without anything else changing:
    /// a running animation, a world module that just began or asks to be
    /// stepped again at once. Marking the display damaged at that moment is
    /// not enough, because composing the frame clears the damage afterwards,
    /// so this is kept until the frame is out and owes the next one then
    /// (after its flip, or at once where the frame queued none). Cleared when
    /// the next frame begins, so it holds only while the daemon keeps saying
    /// so.
    pub(super) daemon_owes_frame: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScanoutBufferFormat {
    pub(super) code: u32,
    pub(super) modifier: u64,
}

#[derive(Default)]
pub(super) struct DaemonScanoutState {
    /// The daemon frame queued in the last atomic commit, waiting for its
    /// vblank. Present only between that commit and its page flip.
    pub(super) pending: Option<PendingDaemonFlip>,
    /// The daemon swapchain generation whose first atomic commit passed a
    /// `TEST_ONLY` check.
    pub(super) tested_generation: Option<u64>,
    /// Swapchain generation rejected by TEST_ONLY; skipped until modeset or session resume may
    /// change hardware support, while the broker renderer draws.
    pub(super) failed_generation: Option<u64>,
    pub(super) drawer: DrawerLog,
    /// The last frame queued on this display was the daemon's.
    pub(super) active: bool,
    /// A queued daemon frame was abandoned, so the slots the daemon pinned
    /// no longer say what is on screen.
    pub(super) stale_pins: bool,
    /// Cursor plane buffers, created on the first daemon frame that needs one.
    pub(super) cursor: Option<DaemonCursorPlane>,
    /// Held so no other CRTC takes the cursor plane while it shows the pointer.
    pub(super) cursor_claim: Option<smithay::backend::drm::PlaneClaim>,
    /// Where the cursor plane stood and which buffer it showed in the last
    /// queued frame, so an idle frame flips only when the pointer moved.
    pub(super) last_cursor: Option<CursorSignature>,
}

impl DaemonScanoutState {
    /// Forgets which swapchain generations KMS accepted or refused, for a
    /// modeset or a session that came back, either of which can change what
    /// the hardware accepts.
    pub(super) fn forget_scanout_proofs(&mut self) {
        self.tested_generation = None;
        self.failed_generation = None;
    }

    /// Drops pending daemon flip and cursor claims on VT release, modeset, or abandoned commit.
    /// Keeps active set so the broker's next frame resets Smithay's compositor.
    pub(super) fn abandon(&mut self) -> bool {
        let had_pending = self.pending.take().is_some();
        self.cursor_claim = None;
        self.last_cursor = None;
        self.stale_pins = true;
        had_pending
    }
}

/// Where the cursor plane stood, the framebuffer handle it showed (or `None`
/// while hidden), and the withheld client picture's key and location when
/// SeedDesk's arrow stood in for one.
pub(super) type CursorSignature = (
    Option<(i32, i32)>,
    Option<u32>,
    Option<(CursorPlaneContent, (i32, i32))>,
);

pub(super) struct PendingDaemonFlip {
    pub(super) slot: u32,
    pub(super) submission: FrameSubmission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CursorPlaneContent {
    /// The generation's declared arrow, at this commit of its plane image.
    Declared(smithay::backend::renderer::utils::CommitCounter),
    /// A client cursor surface's committed SHM buffer, as large as this
    /// display shows it.
    Client {
        surface: u64,
        commit: smithay::backend::renderer::utils::CommitCounter,
        shown: (u32, u32),
    },
}

/// Two `ARGB8888` KMS dumb buffers of the CRTC's cursor size that the
/// hardware cursor plane alternates between while a display scans out the
/// render daemon's frames, so new pixels never overwrite the buffer on screen.
pub(super) struct DaemonCursorPlane {
    pub(super) plane: smithay::reexports::drm::control::plane::Handle,
    pub(super) width: u32,
    pub(super) height: u32,
    drm: DrmDeviceFd,
    buffers: Vec<(
        smithay::reexports::drm::control::dumbbuffer::DumbBuffer,
        smithay::reexports::drm::control::framebuffer::Handle,
    )>,
    /// Index of the buffer last written, and what it holds.
    current: Option<(usize, CursorPlaneContent)>,
}

impl DaemonCursorPlane {
    pub(super) fn new(
        drm: &DrmDeviceFd,
        plane: smithay::reexports::drm::control::plane::Handle,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        use smithay::reexports::drm::control::Device as _;
        ensure!(
            width > 0 && height > 0,
            "cursor plane size {width}x{height} is empty"
        );
        let mut cursor = Self {
            plane,
            width,
            height,
            drm: drm.clone(),
            buffers: Vec::with_capacity(2),
            current: None,
        };
        for index in 0..2 {
            let buffer = drm
                .create_dumb_buffer(
                    (width, height),
                    smithay::reexports::drm::buffer::DrmFourcc::Argb8888,
                    32,
                )
                .with_context(|| format!("create cursor dumb buffer {index}"))?;
            let framebuffer = match drm.add_framebuffer(&buffer, 32, 32) {
                Ok(framebuffer) => framebuffer,
                Err(error) => {
                    let _ = drm.destroy_dumb_buffer(buffer);
                    return Err(error).context(format!("add cursor framebuffer {index}"));
                }
            };
            cursor.buffers.push((buffer, framebuffer));
        }
        Ok(cursor)
    }

    pub(super) fn current_content(&self) -> Option<CursorPlaneContent> {
        self.current.map(|(_, content)| content)
    }

    /// The framebuffer holding `content`, writing it into the buffer not on
    /// screen first when the shown one holds something else. `pixels` are
    /// tightly packed `ARGB8888` (`[B, G, R, A]`) rows of `width` pixels.
    pub(super) fn show(
        &mut self,
        content: CursorPlaneContent,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<smithay::reexports::drm::control::framebuffer::Handle> {
        use smithay::reexports::drm::buffer::Buffer as _;
        use smithay::reexports::drm::control::Device as _;
        if let Some((index, held)) = self.current {
            if held == content {
                return Ok(self.buffers[index].1);
            }
        }
        ensure!(
            width <= self.width && height <= self.height,
            "cursor image {width}x{height} exceeds the {}x{} plane",
            self.width,
            self.height
        );
        let row = width as usize * 4;
        ensure!(
            pixels.len() >= row * height as usize,
            "cursor image carries {} bytes, expected {}",
            pixels.len(),
            row * height as usize
        );
        let next = self.current.map_or(0, |(index, _)| (index + 1) % 2);
        let (buffer, framebuffer) = &mut self.buffers[next];
        let pitch = buffer.pitch() as usize;
        let rows = buffer.size().1 as usize;
        let mut mapping = self
            .drm
            .map_dumb_buffer(buffer)
            .context("map cursor dumb buffer")?;
        let target: &mut [u8] = mapping.as_mut();
        target.fill(0);
        for y in 0..(height as usize).min(rows) {
            let source = &pixels[y * row..(y + 1) * row];
            let start = y * pitch;
            if start + row <= target.len() {
                target[start..start + row].copy_from_slice(source);
            }
        }
        let framebuffer = *framebuffer;
        self.current = Some((next, content));
        Ok(framebuffer)
    }
}

impl Drop for DaemonCursorPlane {
    fn drop(&mut self) {
        use smithay::reexports::drm::control::Device as _;
        for (buffer, framebuffer) in self.buffers.drain(..) {
            let _ = self.drm.destroy_framebuffer(framebuffer);
            let _ = self.drm.destroy_dumb_buffer(buffer);
        }
    }
}

impl SurfaceRuntime {
    /// Returns the KMS output and flip state; safe because only DRM-backed displays are drawn, so
    /// Virtual never reaches this path.
    pub(super) fn kms(&mut self) -> (&mut ManagedOutput, &mut FlipState) {
        match &mut self.backing {
            OutputBacking::Kms { managed, .. } => (managed, &mut self.flip),
            #[cfg(test)]
            OutputBacking::Virtual => unreachable!("a virtual display is never scanned out"),
        }
    }

    pub(super) fn managed(&mut self) -> &mut ManagedOutput {
        self.kms().0
    }

    pub(super) fn jit_vblank(&self) -> Option<&JitVblankPacer> {
        match &self.backing {
            OutputBacking::Kms { jit_vblank, .. } => Some(jit_vblank),
            #[cfg(test)]
            OutputBacking::Virtual => None,
        }
    }

    pub(super) fn jit_vblank_mut(&mut self) -> Option<&mut JitVblankPacer> {
        match &mut self.backing {
            OutputBacking::Kms { jit_vblank, .. } => Some(jit_vblank),
            #[cfg(test)]
            OutputBacking::Virtual => None,
        }
    }

    pub(super) fn reset_jit_vblank(&mut self) {
        if let Some(jit_vblank) = self.jit_vblank_mut() {
            jit_vblank.reset();
        }
    }

    pub(super) fn cursor_lut(&self) -> Option<&rendering::cursor_lut::CursorLutCache> {
        match &self.backing {
            OutputBacking::Kms { cursor_lut, .. } => Some(cursor_lut),
            #[cfg(test)]
            OutputBacking::Virtual => None,
        }
    }

    pub(super) fn cursor_lut_mut(&mut self) -> Option<&mut rendering::cursor_lut::CursorLutCache> {
        match &mut self.backing {
            OutputBacking::Kms { cursor_lut, .. } => Some(cursor_lut),
            #[cfg(test)]
            OutputBacking::Virtual => None,
        }
    }

    pub(super) fn daemon_scanout(&self) -> Option<&DaemonScanoutState> {
        match &self.backing {
            OutputBacking::Kms { daemon_scanout, .. } => Some(daemon_scanout),
            #[cfg(test)]
            OutputBacking::Virtual => None,
        }
    }

    pub(super) fn daemon_scanout_mut(&mut self) -> Option<&mut DaemonScanoutState> {
        match &mut self.backing {
            OutputBacking::Kms { daemon_scanout, .. } => Some(daemon_scanout),
            #[cfg(test)]
            OutputBacking::Virtual => None,
        }
    }

    pub(super) fn scale(&self) -> f64 {
        f64::from(
            self.mirror_grid
                .map_or(self.scale_percent, |grid| grid.scale_percent),
        ) / 100.0
    }

    /// The render daemon said its picture of this display moves on by itself:
    /// the display is drawn again, and owes the frame after this one too.
    pub(super) fn owe_daemon_frame(&mut self) {
        self.daemon_owes_frame = true;
        self.flip.damaged();
    }

    /// Follows what drawing this display's frame said about animation:
    /// `daemon_animates` from the daemon, which evaluated the scene at the
    /// frame's own time, and `scene_animates` from the desktop's scene as it
    /// was built. Only the daemon's answer owes the frame after this one: the
    /// desktop's stays true after a finite animation settled, or for a layer
    /// the daemon does not draw, and asks for this frame alone.
    pub(super) fn follow_daemon_animation(&mut self, daemon_animates: bool, scene_animates: bool) {
        if daemon_animates {
            self.owe_daemon_frame();
        } else if scene_animates {
            self.flip.damaged();
        }
    }

    /// The broker draws this frame itself, for `reason`, after the daemon was
    /// asked for it: what the daemon said moves no longer owes a frame, so a
    /// daemon that cannot show its frame is not asked again at every refresh.
    /// A flip that was only busy keeps the debt: the daemon's picture goes on
    /// moving, and the next refresh asks it again.
    pub(super) fn broker_draws_instead(&mut self, reason: crate::performance::BrokerFrameReason) {
        self.daemon_had_particles = false;
        if reason != crate::performance::BrokerFrameReason::FlipBusy {
            self.daemon_owes_frame = false;
        }
    }

    /// The daemon's background behind the broker's frame could not be shown,
    /// and the broker draws its own: it owes no frame for the daemon's.
    pub(super) const fn daemon_background_refused(&mut self) {
        self.daemon_owes_frame = false;
    }

    /// A frame of this display begins: only what the daemon says while
    /// drawing it owes another.
    pub(super) const fn begin_frame(&mut self) {
        self.daemon_owes_frame = false;
    }

    /// A frame was composited (`FlipState::rendered`). One that queued no flip
    /// gets no vblank to owe the next frame at, so a frame the daemon still
    /// owes stays damaged here, for the next refresh's idle wake to draw.
    pub(super) const fn frame_rendered(&mut self, queued: bool) {
        self.flip.rendered(queued);
        if !queued && self.daemon_owes_frame {
            self.flip.damaged();
        }
    }

    /// Whether a flip that just completed owes this display another frame on
    /// the daemon's account: its particles were live, or its picture moves.
    pub(super) const fn daemon_owes_frame_after_flip(&self) -> bool {
        self.daemon_had_particles || self.daemon_owes_frame
    }

    pub(super) fn grid(&self) -> scene::OutputGrid {
        if let Some(grid) = self.mirror_grid {
            return grid;
        }
        let (width, height) = self.mode.size();
        let (device_width, device_height) =
            self.orientation.size(i32::from(width), i32::from(height));
        scene::OutputGrid {
            rectangle: self.rectangle,
            device_width,
            device_height,
            scale_percent: self.scale_percent,
        }
    }

    fn display_modes(&self) -> Vec<DisplayMode> {
        self.modes.iter().map(display_mode_of).collect()
    }

    pub(super) fn logical_size(&self) -> Result<(i32, i32)> {
        oriented_display_size(
            display_mode_of(&self.mode),
            self.scale_percent,
            self.orientation,
        )
        .with_context(|| {
            format!(
                "display {} cannot render {}x{} at scale {}",
                self.output.name(),
                self.mode.size().0,
                self.mode.size().1,
                self.scale_percent
            )
        })
    }

    pub(super) fn inventory_entry(&self) -> DesktopDisplay {
        let mut display = DesktopDisplay {
            physical: self.physical_info(),
            output_color: None,
            orientation: self.orientation,
            mirror_of: self.mirror_of.clone(),
            name: self.output.name(),
            modes: self.display_modes(),
            mode: display_mode_of(&self.mode),
            scale_percent: self.scale_percent,
            primary: self.primary,
            adaptive_sync: self.adaptive_sync.preference(),
            adaptive_sync_state: self.adaptive_sync.state(),
        };
        display.output_color = self.output_color.observation_for(&display);
        if !self.sdr_baseline_owned {
            display.output_color = Some(crate::desktop_protocol::OutputColorObservation {
                unavailable: Some(
                    crate::desktop_protocol::OutputColorUnavailableReason::HardwareStateUnknown,
                ),
                ..Default::default()
            });
        }
        display
    }
}

/// The protocol view of one DRM mode. Smithay already converts a DRM mode's
/// timings into a vertical refresh in millihertz, which is exactly the unit
/// the protocol reports.
pub(super) fn display_mode_of(mode: &DrmMode) -> DisplayMode {
    let (width, height) = mode.size();
    DisplayMode {
        width: i32::from(width),
        height: i32::from(height),
        refresh_mhz: OutputMode::from(*mode).refresh,
    }
}

/// The modes one connector offers the generation: ranked highest first, with
/// modes that report identically collapsed, bounded by the protocol, and
/// always containing the mode currently scanning out.
pub(super) fn reportable_modes(advertised: &[DrmMode], current: DrmMode) -> Vec<DrmMode> {
    bounded_ranked_modes(advertised, current, mode_rank, display_mode_of)
}

fn mode_rank(mode: &DrmMode) -> ModeRank {
    let (area, width, height) = resolution_rank(mode);
    let (refresh, preferred, clock) = refresh_rank(mode);
    (area, width, height, refresh, preferred, clock)
}

pub(super) fn bounded_ranked_modes<T: Copy>(
    advertised: &[T],
    current: T,
    rank: impl Fn(&T) -> ModeRank,
    reported: impl Fn(&T) -> DisplayMode,
) -> Vec<T> {
    let mut ranked = advertised.to_vec();
    ranked.sort_by_key(|mode| std::cmp::Reverse(rank(mode)));
    let mut modes: Vec<T> = Vec::with_capacity(ranked.len().min(MAX_DISPLAY_MODES));
    for mode in ranked {
        if modes.len() == MAX_DISPLAY_MODES {
            break;
        }
        if !modes.iter().any(|kept| reported(kept) == reported(&mode)) {
            modes.push(mode);
        }
    }
    if !modes
        .iter()
        .any(|kept| reported(kept) == reported(&current))
    {
        // The scanning-out mode outranks any mode the bound displaced: an
        // inventory that cannot even restate the current one is unusable.
        if modes.len() == MAX_DISPLAY_MODES {
            modes.pop();
        }
        modes.push(current);
    }
    modes
}

/// Published zwp_linux_dmabuf_v1 offer: render_node (dev_t, matching DmabufFeedbackBuilder::new)
/// and sorted (fourcc, modifier) set. preferred is the render-daemon subset (first tranche) updated
/// in place; only render_node or formats changes replace the global.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DmabufOffer {
    pub(super) render_node: libc::dev_t,
    pub(super) formats: Vec<(u32, u64)>,
    pub(super) preferred: Vec<(u32, u64)>,
}

impl DmabufOffer {
    pub(super) fn new(
        render_node: libc::dev_t,
        formats: impl IntoIterator<Item = smithay::backend::allocator::Format>,
    ) -> Option<Self> {
        let mut canonical: Vec<(u32, u64)> = formats
            .into_iter()
            .map(|format| (format.code as u32, u64::from(format.modifier)))
            .collect();
        canonical.sort_unstable();
        canonical.dedup();
        (!canonical.is_empty()).then_some(Self {
            render_node,
            formats: canonical,
            preferred: Vec::new(),
        })
    }

    pub(super) fn preferring(mut self, preferred: impl IntoIterator<Item = (u32, u64)>) -> Self {
        let mut canonical: Vec<(u32, u64)> = preferred
            .into_iter()
            .filter(|format| self.formats.binary_search(format).is_ok())
            .collect();
        canonical.sort_unstable();
        canonical.dedup();
        self.preferred = canonical;
        self
    }

    pub(super) fn same_buffers(&self, other: &Self) -> bool {
        self.render_node == other.render_node && self.formats == other.formats
    }
}

pub(super) struct DeviceRuntime {
    pub(super) path: PathBuf,
    pub(super) event_source: RegistrationToken,
    /// The device itself, kept beside the manager that draws on it because a
    /// client's own synchronisation timelines are imported on a DRM device and
    /// waited on through it. See [`WaylandState::explicit_sync`].
    pub(super) render_device_fd: DrmDeviceFd,
    pub(super) manager: DrmOutputManager<Allocator, Exporter, FrameSubmission, DrmDeviceFd>,
    /// Immutable generation raster images uploaded on this renderer, shared
    /// by every output and capture the device composes.
    pub(super) raster_textures: RasterTextureCache,
    // Source ownership is retired before the renderer; retained resources
    // remain charged until their final handles are dropped.
    /// The node a client is told to render on, which is never the primary node
    /// this broker holds as DRM master.
    pub(super) render_node: Option<DrmNode>,
    pub(super) scanner: DrmScanner<DisplayCrtcMapper>,
    pub(super) surfaces: HashMap<crtc::Handle, SurfaceRuntime>,
    /// Kernel driver name (fixed for device lifetime) kept alongside renderer capabilities so
    /// performance snapshots can interpret frame costs.
    driver: String,
    pub(super) renderer: GlesRenderer,
    pub(in crate::compositor) gpu_timer: rendering::SharedGpuTimer,
    pub(super) cursor_lut: rendering::cursor_lut::CursorLutCache,
    pub(super) render_daemon: Option<rendering::daemon_host::RenderDaemonHost>,
    pub(super) render_daemon_frame_wake: Option<RegistrationToken>,
    /// When the theme's world module next wants a frame, and the one timer
    /// that waits for it.
    pub(super) world_wakes: rendering::world_feed::WorldWakes,
    pub(super) world_wake_timer: Option<RegistrationToken>,
    /// Failed/missing render daemon binary path; suppresses respawn or restart attempts until a
    /// generation supplies a different renderer.
    pub(super) render_daemon_failed_binary: Option<PathBuf>,
    /// What a render daemon warmup's thread pings when a round ends, and the
    /// loop source it wakes; made with the device's first daemon host.
    pub(super) render_daemon_wake: Option<(
        smithay::reexports::calloop::ping::Ping,
        smithay::reexports::calloop::RegistrationToken,
    )>,
    /// Whether DRM_CAP_SYNCOBJ (atomic IN_FENCE_FD) is supported, queried once at open. Devices
    /// without it never scan out daemon frames since no fence can hold them until drawn.
    pub(super) syncobj_supported: bool,
    /// The theme bundle this device's render daemon is told to draw with,
    /// resolved once for the theme hint and repository list it was resolved
    /// from, so a frame whose hint and list did not change reads no file.
    pub(super) theme_bundle: Option<ResolvedThemeBundle>,
    /// Last to drop, after every rendering object has relinquished DRM master.
    _seat_device: SeatDeviceLease<LibSeatSession>,
}

/// What the person's repository list says about the repository an asset
/// repository theme hint names, as far as the theme's trust depends on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ThemeRepositoryListing<'a> {
    /// The broker's fixed settings for a bundle shipped in this build.
    BuiltInEffects(seeddesk_core::renderer_protocol::ThemeBundleTrustMode),
    NotAsset,
    Unread,
    Unlisted,
    /// The source classification and module approval invalidate stale
    /// bundles. Only the exact, watched decision grants any permissions.
    Listed(
        RepositoryTrust,
        Option<ListedThemeModule<'a>>,
        Option<seeddesk_core::renderer_protocol::ThemeBundleTrustMode>,
    ),
}

/// The module the person approved for one theme, as their list and their
/// approvals record agree: the full name of the commit and the module's
/// SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListedThemeModule<'a> {
    pub(super) commit: Cow<'a, str>,
    pub(super) module: seeddesk_ui::appearance::theme::ModuleDigest,
}

impl ThemeRepositoryListing<'_> {
    pub(super) fn into_owned(self) -> ThemeRepositoryListing<'static> {
        match self {
            Self::NotAsset => ThemeRepositoryListing::NotAsset,
            Self::BuiltInEffects(mode) => ThemeRepositoryListing::BuiltInEffects(mode),
            Self::Unread => ThemeRepositoryListing::Unread,
            Self::Unlisted => ThemeRepositoryListing::Unlisted,
            Self::Listed(trust, approved, grant) => ThemeRepositoryListing::Listed(
                trust,
                approved.map(|approved| ListedThemeModule {
                    commit: Cow::Owned(approved.commit.into_owned()),
                    module: approved.module,
                }),
                grant,
            ),
        }
    }
}

/// Resolved daemon theme bundle keyed by hint (ref, commit, preview) and repository trust/approval
/// so withdrawn approvals re-resolve; other hint fields (e.g. High contrast) don't alter the
/// bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResolvedThemeBundle {
    pub(super) hint: Option<(String, Option<String>, bool)>,
    pub(super) listing: ThemeRepositoryListing<'static>,
    pub(super) theme_name: String,
    pub(super) bundle_dir: Option<String>,
    pub(super) trust_mode: seeddesk_core::renderer_protocol::ThemeBundleTrustMode,
}

impl ResolvedThemeBundle {
    /// Whether the daemon is given a bundle to draw at all.
    pub(super) fn draws(&self) -> bool {
        self.trust_mode != seeddesk_core::renderer_protocol::ThemeBundleTrustMode::Clear
    }

    pub(super) fn resolved_from(
        &self,
        hint: Option<&crate::desktop_protocol::ActiveThemeHint>,
        listing: &ThemeRepositoryListing<'_>,
    ) -> bool {
        self.listing == *listing
            && match (&self.hint, hint) {
                (None, None) => true,
                (Some((reference, commit, preview)), Some(hint)) => {
                    *reference == hint.reference
                        && commit.as_deref() == hint.commit.as_deref()
                        && *preview == hint.preview
                }
                _ => false,
            }
    }
}

impl DeviceRuntime {
    pub(super) fn attach_render_daemon(
        &mut self,
        daemon: rendering::daemon_host::RenderDaemonHost,
    ) {
        self.render_daemon = Some(daemon);
        self.render_daemon_failed_binary = None;
    }

    pub(super) fn render_daemon(&self) -> Option<&rendering::daemon_host::RenderDaemonHost> {
        self.render_daemon.as_ref()
    }

    pub(super) fn render_daemon_mut(
        &mut self,
    ) -> Option<&mut rendering::daemon_host::RenderDaemonHost> {
        self.render_daemon.as_mut()
    }

    pub(super) fn cursor_lut(&self) -> &rendering::cursor_lut::CursorLutCache {
        &self.cursor_lut
    }

    pub(super) fn cursor_lut_mut(&mut self) -> &mut rendering::cursor_lut::CursorLutCache {
        &mut self.cursor_lut
    }

    pub(super) fn performance_report(&self) -> performance::RenderDeviceReport {
        let capabilities = self.renderer.capabilities();
        let has = |capability| capabilities.contains(&capability);
        performance::RenderDeviceReport {
            driver: self.driver.clone(),
            export_fence: has(GlesCapability::ExportFence),
            fencing: has(GlesCapability::Fencing),
            instancing: has(GlesCapability::Instancing),
            blit: has(GlesCapability::Blit),
            gpu_timing: self.gpu_timer.borrow().available(),
            renderer: Some(
                self.render_daemon()
                    .and_then(rendering::daemon_host::RenderDaemonHost::active_capabilities)
                    .map_or_else(performance::ActiveRendererReport::default, |daemon| {
                        performance::ActiveRendererReport::of_daemon(
                            daemon.transport,
                            &daemon.build_id,
                            &daemon.device_identity,
                        )
                    }),
            ),
        }
    }
}

pub(super) fn refresh_millihertz(mode: DrmMode) -> u32 {
    u32::try_from(OutputMode::from(mode).refresh).unwrap_or(0)
}

/// Frame duration for a mode (6.94 ms at 144 Hz, 16.67 ms at 60 Hz). Modes reporting 0 Hz fall back
/// to a 60 Hz budget instead of unbounded time.
pub(super) fn refresh_period(mode: DrmMode) -> Duration {
    const FALLBACK_MILLIHERTZ: u64 = 60_000;
    let millihertz = match u64::from(refresh_millihertz(mode)) {
        0 => FALLBACK_MILLIHERTZ,
        stated => stated,
    };
    Duration::from_nanos(1_000_000_000_000 / millihertz)
}

/// Blocks frame submission because libseat updates Session::is_active() lazily after kernel DRM
/// master revocation. LocalSwitch deadline only bounds error classification (never reopens
/// submission); all other variants fail closed until verified VT9 activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RenderSubmissionBlock {
    LocalSwitch {
        epoch: u64,
        deadline: Instant,
    },
    /// DRM revoked while VT9 still appeared active (e.g. an external switch holding the console
    /// until libseat pause acks release); epoch ties verification to this specific loss.
    UnprovenAccessLoss {
        epoch: u64,
    },
    KernelInactive {
        vt: i32,
    },
    KernelStateUnknown,
    SessionInactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RenderSubmissionState {
    epoch: u64,
    pub(super) block: Option<RenderSubmissionBlock>,
}

impl Default for RenderSubmissionState {
    fn default() -> Self {
        Self::new(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VtSwitchAttempt {
    epoch: u64,
    previous_epoch: u64,
    previous_block: Option<RenderSubmissionBlock>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VtSwitchVerification {
    Stale,
    Resume,
    Released { observed_vt: i32 },
    Unverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AccessLossVerification {
    /// A libseat pause, a kernel observation, or a completed activation took
    /// the loss over: the session lifecycle explained it, and that lifecycle
    /// alone now decides when rendering reopens.
    Superseded,
    /// The kernel now names another VT, so the revocation was a release after
    /// all and rendering stays closed until VT9 is activated again.
    Released { observed_vt: i32 },
    /// The active VT could not be read, which proves nothing either way and so
    /// keeps rendering closed.
    Unverified,
    /// Nothing ever left VT9 and libseat never paused the session, so the
    /// access was not lost to a VT switch.
    Unexplained,
}

impl RenderSubmissionState {
    pub(super) const fn new(active: bool) -> Self {
        Self {
            epoch: 0,
            block: if active {
                None
            } else {
                Some(RenderSubmissionBlock::SessionInactive)
            },
        }
    }

    fn advance_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
        }
        self.epoch
    }

    pub(super) fn begin_vt_switch(&mut self, target: i32, now: Instant) -> VtSwitchAttempt {
        let previous_epoch = self.epoch;
        let previous_block = self.block;
        let epoch = self.advance_epoch();
        if matches!(
            previous_block,
            Some(
                RenderSubmissionBlock::UnprovenAccessLoss { .. }
                    | RenderSubmissionBlock::KernelInactive { .. }
                    | RenderSubmissionBlock::KernelStateUnknown
                    | RenderSubmissionBlock::SessionInactive
            )
        ) {
            // Local request cannot override a libseat pause, kernel observation, or pending access
            // loss; e.g., requesting VT9 with a stale queued input event must not reopen DRM.
            self.block = previous_block;
        } else if target != compositor_vt() || previous_block.is_some() {
            self.block = Some(RenderSubmissionBlock::LocalSwitch {
                epoch,
                deadline: now + VT_SWITCH_VERIFICATION_TIMEOUT,
            });
        }
        VtSwitchAttempt {
            epoch,
            previous_epoch,
            previous_block,
        }
    }

    pub(super) fn restore_after_failed_vt_switch(&mut self, attempt: VtSwitchAttempt) {
        if self.epoch == attempt.epoch {
            self.epoch = attempt.previous_epoch;
            self.block = attempt.previous_block;
        }
    }

    pub(super) fn verification_epoch(self, attempt: VtSwitchAttempt) -> Option<u64> {
        (self.epoch == attempt.epoch
            && matches!(
                self.block,
                Some(RenderSubmissionBlock::LocalSwitch { epoch, .. }) if epoch == attempt.epoch
            ))
        .then_some(attempt.epoch)
    }

    pub(super) fn verify_switch(
        &mut self,
        epoch: u64,
        observed_vt: Option<i32>,
    ) -> VtSwitchVerification {
        if self.epoch != epoch
            || !matches!(
                self.block,
                Some(RenderSubmissionBlock::LocalSwitch { epoch: block_epoch, .. })
                    if block_epoch == epoch
            )
        {
            return VtSwitchVerification::Stale;
        }
        match observed_vt {
            Some(vt) if vt == compositor_vt() => {
                self.block = None;
                VtSwitchVerification::Resume
            }
            Some(vt) => {
                self.block = Some(RenderSubmissionBlock::KernelInactive { vt });
                VtSwitchVerification::Released { observed_vt: vt }
            }
            None => {
                self.block = Some(RenderSubmissionBlock::KernelStateUnknown);
                VtSwitchVerification::Unverified
            }
        }
    }

    pub(super) fn mark_kernel_inactive(&mut self, vt: i32) {
        self.advance_epoch();
        self.block = Some(RenderSubmissionBlock::KernelInactive { vt });
    }

    pub(super) fn mark_session_inactive(&mut self) {
        self.advance_epoch();
        self.block = Some(RenderSubmissionBlock::SessionInactive);
    }

    pub(super) fn mark_kernel_state_unknown(&mut self) {
        self.advance_epoch();
        self.block = Some(RenderSubmissionBlock::KernelStateUnknown);
    }

    /// Blocks submission for an unexplained DRM revocation and returns its epoch, or None if an
    /// existing block already owns recovery.
    pub(super) fn begin_unproven_access_loss(&mut self) -> Option<u64> {
        if self.block.is_some() {
            return None;
        }
        let epoch = self.advance_epoch();
        self.block = Some(RenderSubmissionBlock::UnprovenAccessLoss { epoch });
        Some(epoch)
    }

    /// Resolves an unattributed access loss from observed_vt. Matches the loss's own epoch (not
    /// state's) because local VT requests advance state epoch while retaining the block.
    pub(super) fn verify_unproven_access_loss(
        &mut self,
        epoch: u64,
        observed_vt: Option<i32>,
    ) -> AccessLossVerification {
        if !matches!(
            self.block,
            Some(RenderSubmissionBlock::UnprovenAccessLoss { epoch: held }) if held == epoch
        ) {
            return AccessLossVerification::Superseded;
        }
        match observed_vt {
            Some(vt) if vt == compositor_vt() => AccessLossVerification::Unexplained,
            Some(vt) => {
                self.block = Some(RenderSubmissionBlock::KernelInactive { vt });
                AccessLossVerification::Released { observed_vt: vt }
            }
            None => {
                self.block = Some(RenderSubmissionBlock::KernelStateUnknown);
                AccessLossVerification::Unverified
            }
        }
    }

    /// Commit a completed libseat activation only when the same final
    /// observation proves that the compositor VT is active. Callers must not
    /// infer success from an unreadable sysfs value.
    pub(super) fn complete_session_activation(&mut self, observed_vt: Option<i32>) -> bool {
        match observed_vt {
            Some(vt) if vt == compositor_vt() => {
                self.advance_epoch();
                self.block = None;
                true
            }
            Some(vt) => {
                self.mark_kernel_inactive(vt);
                false
            }
            None => {
                self.mark_kernel_state_unknown();
                false
            }
        }
    }

    pub(super) fn release_proven(self, now: Instant) -> bool {
        match self.block {
            Some(RenderSubmissionBlock::LocalSwitch { deadline, .. }) => now <= deadline,
            Some(
                // Active loss/inactivity blocks cover subsequent errors from the same revocation
                // (other displays, missing page-flips) so a second error doesn't kill the session
                // prematurely.
                RenderSubmissionBlock::UnprovenAccessLoss { .. }
                | RenderSubmissionBlock::KernelInactive { .. }
                | RenderSubmissionBlock::KernelStateUnknown
                | RenderSubmissionBlock::SessionInactive,
            ) => true,
            None => false,
        }
    }

    const fn blocks_submissions(self) -> bool {
        self.block.is_some()
    }

    pub(super) fn may_submit(self, model: &CompositorModel) -> bool {
        !self.blocks_submissions() && model.may_submit_frame()
    }
}

pub(super) fn parse_active_vt(value: &str) -> Option<i32> {
    value.trim().strip_prefix("tty")?.parse().ok()
}

pub(super) fn kernel_active_vt() -> Option<i32> {
    parse_active_vt(&fs::read_to_string(ACTIVE_VT_PATH).ok()?)
}
#[derive(Clone, Debug)]
pub(super) struct ApplicationSession {
    /// One immutable launcher inode, shared by every generation and retired
    /// only with this broker session. It exposes no broker /proc descriptor.
    pub(super) runtime_export_launcher:
        std::sync::Arc<std::sync::Mutex<Option<seeddesk_core::activation_exports::ExportLauncher>>>,
    pub(super) layout: crate::locations::RuntimeLocations,
    pub(super) user: String,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) home: PathBuf,
    /// Session run ID for performance snapshots; passed to every launched program so
    /// self-measurements correlate with this exact session.
    pub(super) run_id: String,
    /// Test-only headless SessionHarness override for program launch and service management; root
    /// brokers drop credentials and join session namespace while account brokers inherit both.
    #[cfg(test)]
    pub(super) harness: Option<std::sync::Arc<super::headless::generations::SessionHarness>>,
}

impl ApplicationSession {
    pub(super) fn broker_credentials(&self) -> crate::broker_credentials::BrokerCredentials {
        let credentials = crate::broker_credentials::BrokerCredentials::current();
        #[cfg(test)]
        let credentials = self
            .harness
            .as_ref()
            .and_then(|h| h.broker_credentials)
            .unwrap_or(credentials);
        credentials
    }

    pub(super) fn from_environment(run_id: &str) -> Result<Self> {
        let user = std::env::var("SEEDDESK_SESSION_USER")
            .context("SEEDDESK_SESSION_USER is missing from the managed service")?;
        let uid = std::env::var("SEEDDESK_SESSION_UID")
            .context("SEEDDESK_SESSION_UID is missing from the managed service")?
            .parse::<u32>()
            .context("SEEDDESK_SESSION_UID is not an unsigned integer")?;
        let gid = std::env::var("SEEDDESK_SESSION_GID")
            .context("SEEDDESK_SESSION_GID is missing from the managed service")?
            .parse::<u32>()
            .context("SEEDDESK_SESSION_GID is not an unsigned integer")?;
        let home = PathBuf::from(
            std::env::var("SEEDDESK_SESSION_HOME")
                .context("SEEDDESK_SESSION_HOME is missing from the managed service")?,
        );
        if user.is_empty()
            || uid == 0
            || gid == 0
            || !home.is_absolute()
            || !authentication::identity::supported_name(&user)
        {
            bail!("managed application session identity is invalid");
        }
        let account = authentication::identity::by_uid(uid)?;
        if account.user != user || account.gid != gid || account.home != home {
            bail!("managed session identity no longer matches NSS");
        }
        Ok(Self {
            runtime_export_launcher: Default::default(),
            layout: crate::locations::RuntimeLocations::from_session()?,
            user,
            uid,
            gid,
            home,
            run_id: run_id.to_owned(),
            #[cfg(test)]
            harness: None,
        })
    }

    /// Fault to inject: SEEDDESK_FAULT in production, or harness-selected in headless tests (which
    /// never touch the process-wide env var due to multi-threaded tests).
    #[cfg(feature = "fault-injection")]
    pub(super) fn injected_fault(&self) -> Option<String> {
        #[cfg(test)]
        if let Some(harness) = &self.harness {
            return harness.fault();
        }
        std::env::var("SEEDDESK_FAULT").ok()
    }

    /// The user's /run/user/<uid> directory (not this desktop's); nothing launches pointing at it,
    /// used solely to reach machine-wide services.
    pub(super) fn login_runtime_directory(&self) -> PathBuf {
        PathBuf::from(format!("/run/user/{}", self.uid))
    }
}

/// Adopted login session for libseat/polkit: launches join its cgroup before exec so polkit
/// resolves the active session (leaving the unit's journal, but keeping --identifier seeddesk).
/// Broker exit never ends the login directly; the unit exit hook controls logout vs restart.
pub(super) struct LoginSession {
    login: crate::login_session::LoginSession,
    pub(super) id: String,
    /// The file a process is written into to join this session's control group.
    /// A launch has to be inside it *before* it execs, because a process's
    /// control group is the only thing that says which session it is in.
    cgroup_procs: PathBuf,
    /// Login membership retained by the generation launch contract. Native
    /// account generations inherit the broker's desktop group; this path is
    /// not used to move them. Grouping failure leaves both in the scope.
    generation_cgroup_procs: PathBuf,
    /// When the leader was last looked for. The loop turn asks every turn, and
    /// a logout noticed within a second is noticed in time.
    last_checked: Option<Instant>,
}

const LOGIN_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// logind putting the adopted login on screen before the seat is opened.
const LOGIN_ACTIVATION: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.login_activation");
/// A terminal comes on screen in well under a second; this only bounds a
/// login that is not coming at all, inside the readiness the broker's
/// supervisor gives it.
const LOGIN_ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);

impl LoginSession {
    pub(super) fn adopt(
        session: &ApplicationSession,
        login: crate::login_session::LoginSession,
    ) -> Result<Self> {
        let placement = login.placement().with_context(|| {
            format!(
                "login session {} has ended, or its leader is no longer in it",
                login.id
            )
        })?;
        ensure!(
            placement.belongs_to(session.uid),
            "login session {} is not a login of {}",
            login.id,
            session.user
        );
        login
            .verify_logind(session.uid)
            .context("verify the adopted login with logind before taking its seat")?;
        adopt_session_vt(login.vt)?;
        let cgroup_procs = placement.cgroup_procs();
        let generation_cgroup_procs = placement.cgroup_procs();
        crate::spawner::prepare_adopted_login(&placement.scope)
            .context("prepare the adopted login record with the running launch service")?;
        crate::network_service::prepare_generation();
        info!(
            event = "login_session_adopted",
            session = %login.id,
            seat = crate::SEAT_NAME,
            vt = login.vt,
            user = %session.user,
            "every program this desktop starts belongs to its login"
        );
        Ok(Self {
            id: login.id.clone(),
            login,
            cgroup_procs,
            generation_cgroup_procs,
            last_checked: None,
        })
    }

    /// Activates the login's VT and waits for logind active state so libseat finds it active when
    /// opening the seat; on timeout or error, falls back to waiting for activation.
    pub(super) fn settle_activation(&self, uid: u32) {
        let deadline = LOGIN_ACTIVATION.deadline(LOGIN_ACTIVATION_TIMEOUT);
        let remaining =
            || Some(LOGIN_ACTIVATION.remaining(deadline)).filter(|left| !left.is_zero());
        match self.login.activate_and_await_active(uid, remaining) {
            Ok(true) => info!(event = "login_active_before_seat", session = %self.id),
            Ok(false) => warn!(
                event = "login_not_active_before_seat",
                session = %self.id,
                "the login did not come on screen in time; the desktop waits for its activation"
            ),
            Err(error) => warn!(
                event = "login_activation_unconfirmed",
                session = %self.id,
                error = %format_args!("{error:#}"),
                "logind could not confirm the login on screen; the desktop waits for its activation"
            ),
        }
    }

    pub(super) fn cgroup_procs(&self) -> &Path {
        &self.cgroup_procs
    }

    pub(super) fn generation_cgroup_procs(&self) -> &Path {
        &self.generation_cgroup_procs
    }

    /// The seat of the display manager that opened this login and can show a
    /// greeter for switching users, when one did.
    pub(super) fn greeter_seat(&self) -> Option<&str> {
        self.login.greeter_seat.as_deref()
    }

    pub(super) fn ended(&mut self, now: Instant) -> bool {
        if self
            .last_checked
            .is_some_and(|checked| now.saturating_duration_since(checked) < LOGIN_CHECK_INTERVAL)
        {
            return false;
        }
        self.last_checked = Some(now);
        !self.login.leader_alive()
    }
}

pub(super) fn connected_device_paths(udev: &UdevBackend) -> Vec<PathBuf> {
    let mut connected: Vec<_> = udev
        .device_list()
        .filter(|(_, path)| has_connected_connector(path))
        .map(|(_, path)| path.to_path_buf())
        .collect();
    connected.sort();
    connected.dedup();
    connected
}

pub(super) fn has_connected_connector(card: &Path) -> bool {
    let Some(card_name) = card.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    fs::read_dir("/sys/class/drm").is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(&format!("{card_name}-"))
                && fs::read_to_string(entry.path().join("status"))
                    .is_ok_and(|status| status.trim() == "connected")
        })
    })
}

/// Where the machine keeps its device nodes. A `hidraw` node is named after
/// its class entry and sits directly here, rather than in a directory of its
/// own the way sound devices do.
const SESSION_DEVICE_ROOT: &str = "/dev";

const HID_CLASS_DIRECTORY: &str = "/sys/class/hidraw";

/// Returns matching HID nodes in a fixed order; early-returns without reading sysfs when allowed is
/// empty because this is polled every second.
fn declared_hid_nodes(
    allowed: &[SessionHidDevice],
) -> Vec<(PathBuf, libc::dev_t, SessionHidDevice)> {
    if allowed.is_empty() {
        return Vec::new();
    }
    visible_hid_nodes(Some(allowed))
}

/// A startup withdrawal sweep also sees products absent from the declaration.
fn visible_hid_nodes(
    allowed: Option<&[SessionHidDevice]>,
) -> Vec<(PathBuf, libc::dev_t, SessionHidDevice)> {
    let Ok(entries) = fs::read_dir(HID_CLASS_DIRECTORY) else {
        return Vec::new();
    };
    let mut nodes: Vec<_> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let uevent = fs::read_to_string(entry.path().join("device/uevent")).ok()?;
            let product = SessionHidDevice::from_uevent(&uevent)?;
            if allowed.is_some_and(|allowed| !allowed.contains(&product)) {
                return None;
            }
            let path = Path::new(SESSION_DEVICE_ROOT).join(entry.file_name());
            let metadata = fs::symlink_metadata(&path).ok()?;
            metadata
                .file_type()
                .is_char_device()
                .then(|| (path, metadata.rdev(), product))
        })
        .collect();
    nodes.sort_by(|left, right| left.0.cmp(&right.0));
    nodes
}

/// Session HID access via the installed privileged op, which checks report descriptors and refuses
/// input/security-token nodes even if declared (fail-closed if absent); rebuilt for hotplug.
#[derive(Default)]
pub(super) struct HidDeviceAccess {
    fixed_selected: bool,
    missing_reported: bool,
    fixed: Option<hid::FixedHidAccess>,
    /// The nodes the root service granted, which app sandboxes are limited
    /// to. Nothing fills it until the root service is installed.
    granted_nodes: hid::GrantedHidNodes,
}

impl HidDeviceAccess {
    pub(super) fn checks_devices(&self) -> bool {
        self.fixed_selected || crate::privileged_hid::installed()
    }

    pub(super) fn granted_nodes(&self) -> hid::GrantedHidNodes {
        self.granted_nodes.clone()
    }

    /// Called only inside the measured application-launch turn.
    pub(super) fn refresh_before_launch(&mut self, allowed: &[SessionHidDevice]) {
        self.refresh(allowed);
        if let Some(worker) = &self.fixed {
            worker.before_launch(allowed);
        }
    }

    pub(super) fn refresh(&mut self, allowed: &[SessionHidDevice]) {
        // Installation selects the service permanently for this broker.
        self.fixed_selected = self.fixed_selected || crate::privileged_hid::installed();
        if !self.fixed_selected {
            if !allowed.is_empty() && !std::mem::replace(&mut self.missing_reported, true) {
                warn!(
                    event = "hid_device_access_unavailable",
                    "This machine has no installed HID access service, so no program is given \
                     a HID device; sudo make run-fast installs it"
                );
            }
            return;
        }
        if self.fixed.is_none() {
            match hid::FixedHidAccess::start(self.granted_nodes.clone()) {
                Ok(worker) => self.fixed = Some(worker),
                Err(error) => warn!(event = "hid_device_access_failed", %error,
                    "Could not start the HID access worker; device access was not granted"),
            }
        }
        if let Some(worker) = &self.fixed {
            worker.refresh(allowed);
        }
    }
}

/// Resolve the render node advertised to clients. Host group membership gives
/// clients access even off-VT and to nodes arriving after this resolution.
/// Never substitute a primary node: it carries modesetting and DRM master.
pub(super) fn adopt_render_node(node: &DrmNode) -> Option<DrmNode> {
    let Some(Ok(render_node)) = node.node_with_type(NodeType::Render) else {
        warn!(
            event = "render_node_missing",
            ?node,
            "clients cannot be told which device to draw on and fall back to software"
        );
        return None;
    };
    Some(render_node)
}

pub(super) fn create_device(
    loop_handle: &LoopHandle<'static, Runtime>,
    session: &mut LibSeatSession,
    path: &Path,
    render_path: &Path,
) -> Result<DeviceRuntime> {
    let metadata =
        fs::metadata(path).with_context(|| format!("stat DRM device {}", path.display()))?;
    if !metadata.file_type().is_char_device() {
        bail!("{} is not a character device", path.display());
    }
    let node =
        DrmNode::from_path(path).with_context(|| format!("resolve DRM node {}", path.display()))?;
    let seat_device = SeatDeviceLease::open(
        session,
        path,
        (OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK).bits() as i32,
    )
    .with_context(|| format!("open {} through libseat", path.display()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(seat_device.duplicate()?));
    let (drm, notifier) =
        DrmDevice::new(fd.clone(), true).context("initialize atomic DRM device")?;
    let driver = drm.get_driver().context("query selected DRM driver")?;
    let driver_name = driver.name().to_string_lossy().into_owned();
    info!(
        event = "drm_driver",
        name = %driver_name,
        description = %driver.description().to_string_lossy(),
        date = %driver.date().to_string_lossy()
    );
    let gbm = GbmDevice::new(fd.clone()).context("initialize scanout GBM device")?;
    let render_fd = if render_path == path {
        fd
    } else {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(render_path)
            .with_context(|| format!("open rendering device {}", render_path.display()))?;
        DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)))
    };
    let render_device =
        DrmNode::from_file(render_fd.as_fd()).context("resolve rendering device")?;
    let render_driver = render_fd
        .get_driver()
        .context("query rendering DRM driver")?
        .name()
        .to_string_lossy()
        .into_owned();
    let render_gbm =
        GbmDevice::new(render_fd.clone()).context("initialize rendering GBM device")?;
    let egl_display = unsafe { EGLDisplay::new(render_gbm.clone()) }
        .context("initialize EGL display on selected GBM device")?;
    let egl_context = EGLContext::new(&egl_display).context("create EGL context")?;
    let mut renderer =
        unsafe { GlesRenderer::new(egl_context) }.context("create Smithay GLES renderer")?;
    let render_formats: FormatSet = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .copied()
        .collect();
    if render_formats.iter().next().is_none() {
        bail!("the selected Mesa/EGL stack exposes no GBM render formats");
    }
    let allocator = GbmAllocator::new(
        render_gbm,
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(node));
    let manager = DrmOutputManager::new(
        drm,
        allocator,
        exporter,
        Some(gbm),
        SUPPORTED_FORMATS.iter().copied(),
        render_formats,
    );
    let event_source = loop_handle
        .insert_source(notifier, move |event, metadata, runtime| match event {
            DrmEvent::VBlank(crtc) => runtime.page_flip(node, crtc, metadata),
            DrmEvent::Error(error) => runtime.drm_event_error(node, error),
        })
        .context("insert DRM event source")?;
    let render_node = adopt_render_node(&render_device);
    info!(event = "compositor_gpu_opened", scanout = ?node, render = ?render_device);
    let mut raster_textures = RasterTextureCache::default();
    if let Err(error) =
        raster_textures.prepare_source_management(&mut renderer, &GpuScene::default())
    {
        warn!(event="source_management_startup_unavailable",%error);
    }
    let syncobj_supported = {
        use smithay::reexports::drm::Device as _;
        manager
            .device()
            .device_fd()
            .get_driver_capability(smithay::reexports::drm::DriverCapability::SyncObj)
            .is_ok_and(|value| value != 0)
    };
    let gpu_timer = rendering::GpuTimer::probe(&mut renderer);
    info!(
        event = "compositor_gpu_timing",
        available = gpu_timer.borrow().available()
    );
    Ok(DeviceRuntime {
        path: path.to_path_buf(),
        event_source,
        render_device_fd: render_fd,
        manager,
        renderer,
        raster_textures,
        render_node,
        scanner: DrmScanner::new(),
        surfaces: HashMap::new(),
        driver: render_driver,
        gpu_timer,
        cursor_lut: rendering::cursor_lut::CursorLutCache::new(),
        render_daemon: None,
        render_daemon_frame_wake: None,
        world_wakes: rendering::world_feed::WorldWakes::default(),
        world_wake_timer: None,
        render_daemon_failed_binary: None,
        render_daemon_wake: None,
        syncobj_supported,
        theme_bundle: None,
        _seat_device: seat_device,
    })
}

type ResolutionRank = (u32, u16, u16);
type RefreshRank = (i32, bool, u32);
pub(super) type ModeRank = (u32, u16, u16, i32, bool, u32);

pub(super) fn resolution_rank(mode: &DrmMode) -> ResolutionRank {
    let (width, height) = mode.size();
    (u32::from(width) * u32::from(height), width, height)
}

fn refresh_rank(mode: &DrmMode) -> RefreshRank {
    (
        OutputMode::from(*mode).refresh,
        mode.mode_type().contains(ModeTypeFlags::PREFERRED),
        mode.clock(),
    )
}

pub(super) fn default_output_layout(sizes: &[(i32, i32)]) -> Result<Vec<Rect>> {
    let mut x: i32 = 0;
    let mut rectangles = Vec::with_capacity(sizes.len());
    for (width, height) in sizes.iter().copied() {
        let right = x
            .checked_add(width)
            .context("combined horizontal output layout exceeds i32")?;
        rectangles.push(Rect {
            x,
            y: 0,
            width,
            height,
        });
        x = right;
    }
    Ok(rectangles)
}

pub(super) fn select_drm_mode(modes: &[DrmMode]) -> Option<DrmMode> {
    select_ranked_mode(
        modes,
        resolution_rank,
        |mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED),
        refresh_rank,
    )
}

pub(super) fn select_ranked_mode<T: Copy>(
    modes: &[T],
    resolution: impl Fn(&T) -> ResolutionRank,
    preferred: impl Fn(&T) -> bool,
    refresh: impl Fn(&T) -> RefreshRank,
) -> Option<T> {
    let target_resolution = modes
        .iter()
        .filter(|mode| preferred(mode))
        .map(&resolution)
        .max()
        .or_else(|| modes.iter().map(&resolution).max())?;
    modes
        .iter()
        .copied()
        .filter(|mode| resolution(mode) == target_resolution)
        .max_by_key(refresh)
}

pub(super) struct StoredArrangement<T> {
    pub(super) mode: T,
    pub(super) scale_percent: u32,
    pub(super) primary: bool,
    pub(super) position: Option<(i32, i32)>,
    pub(super) orientation: DisplayOrientation,
    pub(super) mirror_of: Option<String>,
    pub(super) adaptive_sync: DisplayAdaptiveSync,
}

pub(super) const UNARRANGED_SCALE_PERCENT: u32 = 100;

/// Resolves stored display config per-field against current modes (e.g. a dropped refresh rate
/// still keeps a valid scale). Does not validate overall layout usability; rebuild_output_layout
/// handles full-layout fallback.
pub(super) fn stored_display_arrangement<T: Copy>(
    stored: Option<&DisplayConfiguration>,
    advertised: &[T],
    discovered: T,
    reported: impl Fn(&T) -> DisplayMode,
) -> StoredArrangement<T> {
    let unarranged = StoredArrangement {
        mode: discovered,
        scale_percent: UNARRANGED_SCALE_PERCENT,
        primary: false,
        position: None,
        orientation: DisplayOrientation::Landscape,
        mirror_of: None,
        adaptive_sync: DisplayAdaptiveSync::Off,
    };
    let Some(stored) = stored else {
        return unarranged;
    };
    let mode = advertised
        .iter()
        .copied()
        .find(|candidate| reported(candidate) == stored.mode)
        .unwrap_or(discovered);
    let scale_percent = if valid_scale_percent(stored.scale_percent)
        && oriented_display_size(reported(&mode), stored.scale_percent, stored.orientation)
            .is_some()
    {
        stored.scale_percent
    } else {
        unarranged.scale_percent
    };
    StoredArrangement {
        mode,
        scale_percent,
        primary: stored.primary,
        position: Some((stored.x, stored.y)),
        orientation: stored.orientation,
        mirror_of: stored.mirror_of.clone(),
        adaptive_sync: stored.adaptive_sync,
    }
}

/// The Smithay output transform the broker draws each of the generation's
/// display orientations with. The orientation is shared code; Smithay is the
/// broker's alone.
pub(super) trait OrientationTransform {
    fn transform(self) -> Transform;
}

impl OrientationTransform for DisplayOrientation {
    fn transform(self) -> Transform {
        match self {
            Self::Landscape => Transform::Normal,
            Self::Portrait => Transform::_270,
            Self::Inverted => Transform::_180,
            Self::PortraitLeft => Transform::_90,
        }
    }
}
