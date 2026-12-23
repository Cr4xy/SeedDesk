//! Broker-side hot-reloadable Render Daemon Host and direct-scanout bypass policy
//! (`docs/agents/reference/RENDER_ENGINE.md` §3 & §4).
//!
//! Owns the stable broker's half of the Broker <-> `seeddesk-renderer` boundary:
//! - Clean subprocess launch with strict FD hygiene (`FD_CLOEXEC` cleared only on
//!   the pre-connected `SOCK_SEQPACKET` channel and the sealed 4 MiB `SceneRing`
//!   memfd; every DRM, libseat, and Wayland client descriptor stays closed across
//!   `exec`).
//! - Broker-allocated 3-slot swapchains in either zero-copy `DmaBuf`
//!   (GBM `SCANOUT | RENDERING` with modifiers negotiated between the primary
//!   plane and the renderer, `DRM_FORMAT_MOD_LINEAR` last and forced only for a
//!   foreign render node; `RENDERING` alone, negotiated with the broker's own
//!   renderer, for a rotated or mirrored display) or bounded `MemfdShm` (`HeadlessSession`,
//!   VKMS, `lavapipe`, and Tier 0 software mode).
//! - Warmup-before-swap hot reload (`begin_candidate_reload` /
//!   `commit_candidate_on_vblank`) that replays live outputs, color transforms,
//!   and registered client buffers into candidate B before atomically swapping
//!   at a vblank boundary and draining old daemon A. A staged candidate takes
//!   every later change through one fan-out, which abandons it when it cannot.
//! - Named watchdogs on every daemon answer (250 ms while a frame is drawn,
//!   2 s for a one-off request or a warmup answer), read on their own clock,
//!   and crash isolation that never disconnects a Wayland client. A failed frame is drawn by the
//!   broker's own renderer (the lock screen included), and the last-known-good
//!   binary is respawned within a bounded budget.
//! - Every start, respawn and candidate warmup runs off the broker's event
//!   loop (`daemon_warmup.rs`); the loop keeps drawing with the broker's
//!   renderer and swaps the warmed daemon in once it holds everything.
//! - Pre-IPC [`DirectScanoutPolicy`] so eligible fullscreen VRR, `ALLOW_TEARING`,
//!   or zero-composition video/game buffers scan out directly through KMS.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use rustix::io::fcntl_dupfd_cloexec;
use rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};
use seeddesk_core::clock::Watchdog;
use seeddesk_core::desktop_protocol::CustomParticleSprite;
use seeddesk_core::pixel_region::{PixelRect, PixelRegion};
use seeddesk_core::renderer_protocol::{
    configure_seqpacket_buffers, encode_frame_particles, encode_frame_particles_with_sprites,
    encode_transfer_luts_blob, frame_surfaces_wire_upper_bound, renderer_message_fits_limit,
    ClientBufferBacking, ClientBufferDamage, CompositedSurfacePlacement, DamageRectF,
    DmaBufPlaneDesc, DrmFormatModifier, FrameParticle, FrameParticleSprite, FrameStatus, RecvEvent,
    RendererBackendKind, RendererMessage, RendererPassTimings, RingSlice, ScenePlaneKind,
    SealedMemfd, SeqpacketEndpoint, SurfaceDeformLattice, SwapchainSlotDesc, ThemeBundleTrustMode,
    TransportKind, WireWorldEvent, MAX_RASTER_IMAGES, MAX_RENDERER_MESSAGE_BYTES,
    MAX_RENDERER_MESSAGE_FDS, MAX_SHM_UPLOAD_SLOTS, RENDERER_BACKGROUND_ONLY_MINOR,
    RENDERER_CHROME_SLOTS_MINOR, RENDERER_COMBINED_SURFACE_EFFECTS_MINOR,
    RENDERER_CUSTOM_PARTICLES_MINOR, RENDERER_FRAME_PARTICLES_MINOR, RENDERER_MORPH_CHROME_MINOR,
    RENDERER_PROTOCOL_MINOR, RENDERER_SURFACE_EFFECTS_MINOR, RENDERER_WHOLE_WINDOW_EFFECT_MINOR,
    RENDERER_WINDOW_CHROME_MINOR, RENDERER_WORLD_VM_MINOR, RENDER_TIER_FLAG, SCENE_RING_BYTES,
};
use smithay::backend::allocator::{
    dmabuf::AsDmabuf,
    gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags},
    Buffer as _, Fourcc, Modifier,
};
use smithay::backend::drm::gbm::{framebuffer_from_bo, framebuffer_from_dmabuf, GbmFramebuffer};
use smithay::backend::drm::DrmDeviceFd;
use smithay::reexports::drm::control::framebuffer;
use smithay::reexports::wayland_server::backend::ObjectId;
use tracing::{info, warn};

#[path = "daemon_reload.rs"]
pub(in crate::compositor) mod reload;
#[path = "daemon_warmup.rs"]
mod warmup;
use super::world_feed::{WorldAnswer, WorldFacts, WorldFeed};
use warmup::{ReplayItem, ReplayKey, WarmupOutcome, WarmupRequest};

/// Maximum time the broker's loop waits for one answer the render daemon owes
/// while a frame is drawn — `SubmitFrame`, `SubmitCapture`, a `SceneRing`
/// sync, or a client buffer — before declaring it stalled
/// (`RENDER_ENGINE.md` §3.1).
pub(in crate::compositor) const DAEMON_FRAME_WATCHDOG: Duration = Duration::from_millis(250);

/// Maximum time the broker's loop waits for the answer to a one-off request
/// that makes the daemon create resources outside any frame: a swapchain
/// configured for an output, or a desktop raster uploaded into its atlas.
/// Creating GPU images for three slots or uploading a 4K raster can take
/// longer than a frame on a software or loaded device, and a daemon failed
/// for it would be failed again by every respawn's first such request.
pub(in crate::compositor) const DAEMON_REQUEST_WATCHDOG: Duration = Duration::from_secs(2);

/// Max per-answer wait on the warmup thread (`RendererHello`, state replay, `Ping`/`Pong`), never
/// the broker loop: cold-starting driver/software Vulkan/LLVM and FP16 linear verification can take
/// seconds under contention, at the cost of delaying reload commit if a candidate hangs.
pub(in crate::compositor) const DAEMON_WARMUP_WATCHDOG: Duration = Duration::from_secs(10);

pub(in crate::compositor) const LOOP_FRAME_ANSWER: Watchdog =
    Watchdog::named("broker.render_daemon_loop_frame");

pub(in crate::compositor) const LOOP_REQUEST_ANSWER: Watchdog =
    Watchdog::named("broker.render_daemon_loop_request");

pub(in crate::compositor) const WARMUP_THREAD_ANSWER: Watchdog =
    Watchdog::named("broker.render_daemon_warmup_thread");

/// Named wait bound for daemon answers: uses the wall clock in production, and is disabled under
/// the test harness unless opted into mocked time ([`seeddesk_core::clock`]) so loaded machines
/// never flake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct AnswerWatchdog {
    pub(in crate::compositor) watchdog: Watchdog,
    pub(in crate::compositor) limit: Duration,
}

impl AnswerWatchdog {
    /// Starts one wait's deadline, once its request is sent: a send that
    /// waits for room in the socket is bounded by the protocol's own send
    /// watchdog, and never eats into the time the daemon has to answer.
    fn arm(self) -> ArmedAnswer {
        ArmedAnswer {
            until: self.watchdog.within(self.limit),
            limit: self.limit,
        }
    }
}

struct ArmedAnswer {
    until: seeddesk_core::clock::Until,
    limit: Duration,
}

impl seeddesk_wait::Bound for ArmedAnswer {
    /// Whether the answer's deadline passed is asked of its watchdog first;
    /// only a wait still within it gets a kernel wait, whose timeout merely
    /// ends that one wait and has the watchdog asked again.
    fn remaining(&self) -> Option<Duration> {
        let remaining = seeddesk_wait::Bound::remaining(&self.until)?;
        #[cfg(test)]
        if kernel_wait::ends_at_once() {
            return Some(Duration::ZERO);
        }
        Some(remaining)
    }

    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
        seeddesk_wait::Bound::moved(&self.until)
    }
}

/// A test's stand-in for the kernel wait under every daemon answer: it can
/// make the next waits time out at once, as a kernel wait cut short would,
/// so a test proves a timeout of the kernel's never decides an answer.
#[cfg(test)]
mod kernel_wait {
    use std::sync::{Arc, Mutex, PoisonError};

    static AT_ONCE: Mutex<Option<(usize, Arc<seeddesk_wait::Flag>)>> = Mutex::new(None);

    pub(super) fn end_at_once(count: usize, done: Arc<seeddesk_wait::Flag>) {
        if count == 0 {
            done.raise();
            return;
        }
        *AT_ONCE.lock().unwrap_or_else(PoisonError::into_inner) = Some((count, done));
    }

    pub(super) fn ends_at_once() -> bool {
        let mut at_once = AT_ONCE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((left, done)) = at_once.as_mut() else {
            return false;
        };
        *left -= 1;
        if *left == 0 {
            done.raise();
            *at_once = None;
        }
        true
    }
}

/// Bounded grace period for a superseded daemon to exit after `DrainAndExit`
/// before `SIGKILL` fallback.
pub(in crate::compositor) const DAEMON_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum number of automatic respawns of the last-known-good daemon within
/// [`RESPAWN_COOLDOWN`]; the broker's renderer draws every display meanwhile.
pub(in crate::compositor) const MAX_CONSECUTIVE_RESPAWNS: u32 = 3;

/// Sliding cooldown window bounding automatic daemon respawns.
pub(in crate::compositor) const RESPAWN_COOLDOWN: Duration = Duration::from_secs(10);

/// Number of broker-allocated scanout swapchain slots per output.
pub(in crate::compositor) const SWAPCHAIN_SLOT_COUNT: usize = 3;

/// Reserved header bytes at the start of the 4 MiB `SceneRing` memfd.
const SCENE_RING_DATA_START: usize = 64;

const DAEMON_REAP_WATCHDOG: Watchdog = Watchdog::named("broker.render_daemon_reap");

/// Linux `close_range(2)` flag requesting `FD_CLOEXEC` on all descriptors in the
/// range rather than closing them immediately before `exec`.
const CLOSE_RANGE_CLOEXEC_FLAG: u32 = 1 << 2;

#[derive(Clone, Debug)]
pub(in crate::compositor) struct RenderDaemonConfig {
    pub(in crate::compositor) preferred_transport: TransportKind,
    pub(in crate::compositor) allow_software_vulkan: bool,
    pub(in crate::compositor) color_managed: bool,
    pub(in crate::compositor) frame_watchdog: AnswerWatchdog,
    pub(in crate::compositor) request_watchdog: AnswerWatchdog,
    pub(in crate::compositor) warmup_watchdog: AnswerWatchdog,
    pub(in crate::compositor) drain_timeout: Duration,
    pub(in crate::compositor) max_consecutive_respawns: u32,
    pub(in crate::compositor) respawn_cooldown: Duration,
    /// The device this host renders for, as its logs name it.
    pub(in crate::compositor) device: String,
    /// The one tier every daemon this host launches must run
    /// ([`RENDER_TIER_FLAG`]), from the render-mode file; `None` lets the
    /// daemon walk its ladder.
    pub(in crate::compositor) forced_tier: Option<RendererBackendKind>,
}

impl Default for RenderDaemonConfig {
    fn default() -> Self {
        Self {
            preferred_transport: TransportKind::DmaBufSyncFile,
            allow_software_vulkan: true,
            color_managed: false,
            frame_watchdog: AnswerWatchdog {
                watchdog: LOOP_FRAME_ANSWER,
                limit: DAEMON_FRAME_WATCHDOG,
            },
            request_watchdog: AnswerWatchdog {
                watchdog: LOOP_REQUEST_ANSWER,
                limit: DAEMON_REQUEST_WATCHDOG,
            },
            warmup_watchdog: AnswerWatchdog {
                watchdog: WARMUP_THREAD_ANSWER,
                limit: DAEMON_WARMUP_WATCHDOG,
            },
            drain_timeout: DAEMON_DRAIN_TIMEOUT,
            max_consecutive_respawns: MAX_CONSECUTIVE_RESPAWNS,
            respawn_cooldown: RESPAWN_COOLDOWN,
            device: String::new(),
            forced_tier: None,
        }
    }
}

/// Capabilities reported by a warmed `seeddesk-renderer` daemon in `RendererReady`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct DaemonCapabilities {
    pub(in crate::compositor) backend: RendererBackendKind,
    pub(in crate::compositor) transport: TransportKind,
    pub(in crate::compositor) device_identity: String,
    pub(in crate::compositor) fp16_linear_verified: bool,
    pub(in crate::compositor) importable_formats: Vec<DrmFormatModifier>,
    pub(in crate::compositor) build_id: String,
}

#[cfg(test)]
pub(in crate::compositor) trait InProcessDaemonHandle: Send {
    fn wait_exit(&mut self, timeout: Duration) -> bool;
    fn kill_and_reap(&mut self);
    fn id(&self) -> u32 {
        0
    }
}

pub(in crate::compositor) enum DaemonProcessHandle {
    ChildProcess(Child),
    #[cfg(test)]
    InProcess(Box<dyn InProcessDaemonHandle>),
}

impl std::fmt::Debug for DaemonProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChildProcess(child) => f
                .debug_struct("ChildProcess")
                .field("pid", &child.id())
                .finish(),
            #[cfg(test)]
            Self::InProcess(peer) => f.debug_struct("InProcess").field("id", &peer.id()).finish(),
        }
    }
}

impl DaemonProcessHandle {
    fn drain_and_reap(&mut self, timeout: Duration) {
        match self {
            Self::ChildProcess(child) => {
                let bound = DAEMON_REAP_WATCHDOG.within(timeout);
                match seeddesk_wait::child_exit(child, &bound) {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
            }
            #[cfg(test)]
            Self::InProcess(peer) => {
                if !peer.wait_exit(timeout) {
                    peer.kill_and_reap();
                }
            }
        }
    }

    fn kill_and_reap(&mut self) {
        match self {
            Self::ChildProcess(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            #[cfg(test)]
            Self::InProcess(peer) => peer.kill_and_reap(),
        }
    }
}

pub(in crate::compositor) struct DaemonConnection {
    pub(in crate::compositor) endpoint: DaemonEndpoint,
    pub(in crate::compositor) ring: SealedMemfd,
    pub(in crate::compositor) lifecycle: DaemonProcessHandle,
}

impl std::fmt::Debug for DaemonConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonConnection")
            .field("ring_len", &self.ring.len())
            .field("lifecycle", &self.lifecycle)
            .finish()
    }
}

pub(in crate::compositor) trait DaemonLauncher: Send {
    fn launch(
        &mut self,
        binary: &Path,
        forced_tier: Option<RendererBackendKind>,
    ) -> Result<DaemonConnection>;
}

#[derive(Clone, Debug, Default)]
pub(in crate::compositor) struct SubprocessDaemonLauncher;

impl DaemonLauncher for SubprocessDaemonLauncher {
    fn launch(
        &mut self,
        binary: &Path,
        forced_tier: Option<RendererBackendKind>,
    ) -> Result<DaemonConnection> {
        spawn_renderer_subprocess(binary, &renderer_tier_args(forced_tier))
    }
}

fn renderer_tier_args(forced_tier: Option<RendererBackendKind>) -> Vec<String> {
    forced_tier
        .map(|tier| vec![RENDER_TIER_FLAG.to_owned(), tier.word().to_owned()])
        .unwrap_or_default()
}

/// Ensures `fd` is numbered `>= 3` (never colliding with stdin/stdout/stderr)
/// while preserving `FD_CLOEXEC`.
fn ensure_non_stdio_fd(fd: OwnedFd) -> Result<OwnedFd> {
    if fd.as_raw_fd() >= 3 {
        return Ok(fd);
    }
    fcntl_dupfd_cloexec(&fd, 3).context("duplicate renderer descriptor above stdio")
}

/// Spawns `binary` with a fresh `SOCK_SEQPACKET` channel and sealed 4 MiB
/// `SceneRing` memfd, clearing `FD_CLOEXEC` only on those two inherited FDs in
/// `pre_exec` so DRM master, libseat, and Wayland client FDs never leak.
pub(in crate::compositor) fn spawn_renderer_subprocess(
    binary: &Path,
    extra_args: &[String],
) -> Result<DaemonConnection> {
    spawn_renderer(binary, |command, socket, ring| {
        command
            .arg("--seeddesk-renderer-fd")
            .arg(socket.to_string())
            .arg("--seeddesk-ring-fd")
            .arg(ring.to_string())
            .args(extra_args);
    })
}

/// [`spawn_renderer_subprocess`], whose arguments `name` adds from the
/// numbers the socket and the ring have in the child.
pub(in crate::compositor) fn spawn_renderer(
    binary: &Path,
    name: impl FnOnce(&mut Command, RawFd, RawFd),
) -> Result<DaemonConnection> {
    // Use plain OwnedFd (not EndOnDrop) so dropping parent's child_sock_fd calls close(2), not
    // shutdown(SHUT_RDWR).
    let (parent_sock_fd, child_sock_fd) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
    .context("create Broker <-> Renderer SOCK_SEQPACKET pair")?;

    let child_sock_fd = ensure_non_stdio_fd(child_sock_fd)?;
    configure_seqpacket_buffers(child_sock_fd.as_fd());
    let endpoint = DaemonEndpoint::from_owned_fd(parent_sock_fd)
        .context("adopt parent SOCK_SEQPACKET endpoint")?;

    let ring = SealedMemfd::create("seeddesk-scene-ring", SCENE_RING_BYTES, true)
        .context("allocate sealed 4 MiB SceneRing memfd")?;
    let child_ring_fd = ensure_non_stdio_fd(
        ring.try_clone_fd()
            .context("duplicate SceneRing FD for render daemon")?,
    )?;

    let sock_raw: RawFd = child_sock_fd.as_raw_fd();
    let ring_raw: RawFd = child_ring_fd.as_raw_fd();
    ensure!(
        sock_raw >= 3 && ring_raw >= 3 && sock_raw != ring_raw,
        "invalid inherited render daemon descriptors sock={sock_raw} ring={ring_raw}"
    );

    let mut command = Command::new(binary);
    name(&mut command, sock_raw, ring_raw);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    // SAFETY: The `pre_exec` closure runs in the forked child before `exec` and
    // invokes only async-signal-safe POSIX/Linux syscalls (`close_range` and
    // `fcntl`) on integer descriptor numbers captured by value.
    unsafe {
        command.pre_exec(move || {
            // Defensively set CLOEXEC on FDs >= 3 (ignoring ENOSYS on older kernels) so
            // DRM/libseat/Wayland FDs cannot leak.
            let close_rc = libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                CLOSE_RANGE_CLOEXEC_FLAG,
            );
            if close_rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::ENOSYS) {
                    return Err(err);
                }
            }
            for fd in [sock_raw, ring_raw] {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }

    let child = seeddesk_core::descriptor_limit::for_child(&mut command)
        .spawn()
        .with_context(|| format!("spawn render daemon {}", binary.display()))?;

    // Explicitly close parent copies of child-inherited descriptors (plain close,
    // never shutdown).
    drop(child_sock_fd);
    drop(child_ring_fd);

    Ok(DaemonConnection {
        endpoint,
        ring,
        lifecycle: DaemonProcessHandle::ChildProcess(child),
    })
}

pub(in crate::compositor) struct DmaBufSlotBacking {
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
    pub(in crate::compositor) fourcc: u32,
    pub(in crate::compositor) modifier: u64,
    pub(in crate::compositor) planes: Vec<DmaBufPlaneDesc>,
    /// Exported DMA-BUF FDs indexed by `planes[i].fd_index`.
    pub(in crate::compositor) fds: Vec<OwnedFd>,
    /// Optional owning GBM scanout buffer kept alive alongside exported FDs.
    pub(in crate::compositor) _gbm_bo: Option<GbmBuffer>,
    /// KMS framebuffer exported once for this slot on the scanout device, so
    /// an atomic commit of the daemon's frame costs no per-frame export.
    pub(in crate::compositor) framebuffer: Option<GbmFramebuffer>,
}

impl std::fmt::Debug for DmaBufSlotBacking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmaBufSlotBacking")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("fourcc", &self.fourcc)
            .field("modifier", &self.modifier)
            .field("planes", &self.planes)
            .field("fd_count", &self.fds.len())
            .field(
                "framebuffer",
                &self.framebuffer.as_ref().map(|fb| *fb.as_ref()),
            )
            .finish()
    }
}

#[derive(Debug)]
pub(in crate::compositor) struct MemfdSlotBacking {
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
    pub(in crate::compositor) stride: u32,
    pub(in crate::compositor) memfd: SealedMemfd,
}

#[derive(Debug)]
pub(in crate::compositor) enum SwapchainBacking {
    /// 3 broker-allocated GBM BOs ([`SCANOUT_SWAPCHAIN_FLAGS`], or
    /// [`OFFSCREEN_SWAPCHAIN_FLAGS`] on a display that never scans them out)
    /// in a negotiated modifier; `linear_fallback` records that the swapchain
    /// ended up `DRM_FORMAT_MOD_LINEAR`.
    DmaBuf {
        linear_fallback: bool,
        slots: Vec<DmaBufSlotBacking>,
    },
    /// 3 sealed `SealedMemfd` RGBA8 slots for `HeadlessSession`, VKMS,
    /// `lavapipe`, and Tier 0 software mode.
    MemfdShm { slots: Vec<MemfdSlotBacking> },
}

impl SwapchainBacking {
    pub(in crate::compositor) fn allocate_memfd_shm(
        width: u32,
        height: u32,
        stride: Option<u32>,
    ) -> Result<Self> {
        ensure!(
            width > 0 && height > 0,
            "MemfdShm swapchain dimensions must be positive, got {width}x{height}"
        );
        let min_stride = width
            .checked_mul(4)
            .context("MemfdShm swapchain stride overflow")?;
        let stride = stride.unwrap_or(min_stride);
        ensure!(
            stride >= min_stride,
            "MemfdShm swapchain stride {stride} smaller than width*4 ({min_stride})"
        );
        let size_bytes = (stride as usize)
            .checked_mul(height as usize)
            .context("MemfdShm swapchain byte size overflow")?;

        let mut slots = Vec::with_capacity(SWAPCHAIN_SLOT_COUNT);
        for slot_idx in 0..SWAPCHAIN_SLOT_COUNT {
            let memfd = SealedMemfd::create(
                &format!("seeddesk-swapchain-slot-{slot_idx}"),
                size_bytes,
                true,
            )
            .with_context(|| format!("allocate MemfdShm swapchain slot {slot_idx}"))?;
            slots.push(MemfdSlotBacking {
                width,
                height,
                stride,
                memfd,
            });
        }
        Ok(Self::MemfdShm { slots })
    }

    /// Refuse BOs whose exported modifier wasn't requested (driver implicit fallback), as the
    /// renderer only imports explicit modifiers it advertised.
    pub(in crate::compositor) fn allocate_gbm_dmabuf(
        allocator: &mut GbmAllocator<DrmDeviceFd>,
        width: u32,
        height: u32,
        candidates: &[ScanoutFormatCandidate],
        flags: GbmBufferFlags,
    ) -> Result<Self> {
        ensure!(
            width > 0 && height > 0,
            "GBM swapchain dimensions must be positive, got {width}x{height}"
        );
        Self::allocate_by_attempts(candidates, flags, |attempt| {
            create_gbm_slot(allocator, width, height, attempt)
        })
    }

    /// Walks the attempts for `candidates` until one yields a whole swapchain
    /// from `create_slot`, the driver's answer for one buffer.
    fn allocate_by_attempts(
        candidates: &[ScanoutFormatCandidate],
        flags: GbmBufferFlags,
        mut create_slot: impl FnMut(&GbmAllocationAttempt) -> Result<DmaBufSlotBacking>,
    ) -> Result<Self> {
        let attempts = gbm_allocation_attempts(candidates, flags);
        ensure!(
            !attempts.is_empty(),
            "the renderer shares no format and modifier with what its frames are shown by"
        );
        let mut failures = Vec::with_capacity(attempts.len());
        for attempt in &attempts {
            match allocate_slots(attempt, &mut create_slot) {
                Ok(slots) => {
                    if !failures.is_empty() {
                        info!(
                            event = "swapchain_gbm_attempt_fallback",
                            fourcc = ?attempt.fourcc,
                            linear = attempt.linear,
                            refused = %failures.join("; "),
                            "GBM swapchain allocated after earlier attempts were refused"
                        );
                    }
                    return Self::from_dmabuf_slots(slots, attempt.linear);
                }
                Err(error) => failures.push(format!(
                    "{:?} {} modifiers {:?}: {error:#}",
                    attempt.fourcc,
                    [
                        (GbmBufferFlags::SCANOUT, "SCANOUT"),
                        (GbmBufferFlags::RENDERING, "RENDERING"),
                        (GbmBufferFlags::LINEAR, "LINEAR"),
                    ]
                    .into_iter()
                    .filter_map(|(flag, name)| attempt.flags.contains(flag).then_some(name))
                    .collect::<Vec<_>>()
                    .join("|"),
                    attempt.modifiers
                )),
            }
        }
        bail!(
            "every GBM allocation attempt was refused: {}",
            failures.join("; ")
        )
    }

    pub(in crate::compositor) fn from_dmabuf_slots(
        slots: Vec<DmaBufSlotBacking>,
        linear_fallback: bool,
    ) -> Result<Self> {
        ensure!(
            !slots.is_empty() && slots.len() <= MAX_RENDERER_MESSAGE_FDS,
            "DMA-BUF swapchain slot count {} outside 1..={MAX_RENDERER_MESSAGE_FDS}",
            slots.len()
        );
        let mut total_fds = 0usize;
        for (slot_idx, slot) in slots.iter().enumerate() {
            ensure!(
                slot.width > 0 && slot.height > 0 && !slot.planes.is_empty(),
                "DMA-BUF swapchain slot {slot_idx} has invalid geometry or zero planes"
            );
            for plane in &slot.planes {
                ensure!(
                    (plane.fd_index as usize) < slot.fds.len(),
                    "DMA-BUF swapchain slot {slot_idx} plane fd_index {} out of bounds (fds={})",
                    plane.fd_index,
                    slot.fds.len()
                );
            }
            total_fds = total_fds
                .checked_add(slot.fds.len())
                .context("DMA-BUF swapchain total FD count overflow")?;
        }
        ensure!(
            total_fds <= MAX_RENDERER_MESSAGE_FDS,
            "DMA-BUF swapchain requires {total_fds} FDs, exceeding MAX_RENDERER_MESSAGE_FDS ({MAX_RENDERER_MESSAGE_FDS})"
        );
        Ok(Self::DmaBuf {
            linear_fallback,
            slots,
        })
    }

    #[must_use]
    pub(in crate::compositor) fn slot_count(&self) -> usize {
        match self {
            Self::DmaBuf { slots, .. } => slots.len(),
            Self::MemfdShm { slots } => slots.len(),
        }
    }

    #[must_use]
    pub(in crate::compositor) fn transport_kind(&self) -> TransportKind {
        match self {
            Self::DmaBuf { .. } => TransportKind::DmaBufSyncFile,
            Self::MemfdShm { .. } => TransportKind::MemfdShm,
        }
    }

    #[must_use]
    pub(in crate::compositor) fn is_linear_fallback(&self) -> bool {
        match self {
            Self::DmaBuf {
                linear_fallback, ..
            } => *linear_fallback,
            Self::MemfdShm { .. } => false,
        }
    }

    /// same_device exports FBs directly via GEM handles; foreign render nodes require importing
    /// each DMA-BUF into drm's GBM device first.
    pub(in crate::compositor) fn attach_framebuffers(
        &mut self,
        drm: &DrmDeviceFd,
        same_device: bool,
    ) -> Result<()> {
        let Self::DmaBuf { slots, .. } = self else {
            return Ok(());
        };
        let foreign_gbm = if same_device {
            None
        } else {
            Some(
                smithay::backend::allocator::gbm::GbmDevice::new(drm.clone())
                    .context("open GBM device on the scanout device for swapchain import")?,
            )
        };
        for (slot_idx, slot) in slots.iter_mut().enumerate() {
            if slot.framebuffer.is_some() {
                continue;
            }
            let bo = slot
                ._gbm_bo
                .as_ref()
                .with_context(|| format!("swapchain slot {slot_idx} has no GBM buffer"))?;
            let framebuffer = match &foreign_gbm {
                None => framebuffer_from_bo(drm, bo, true).map_err(|err| {
                    anyhow::anyhow!("export swapchain slot {slot_idx} framebuffer: {err}")
                })?,
                Some(gbm) => {
                    let dmabuf = bo.export().map_err(|err| {
                        anyhow::anyhow!("export swapchain slot {slot_idx} DMA-BUF: {err}")
                    })?;
                    framebuffer_from_dmabuf(drm, gbm, &dmabuf, true, false).map_err(|err| {
                        anyhow::anyhow!(
                            "import swapchain slot {slot_idx} into the scanout device: {err}"
                        )
                    })?
                }
            };
            slot.framebuffer = Some(framebuffer);
        }
        Ok(())
    }

    #[must_use]
    pub(in crate::compositor) fn has_framebuffers(&self) -> bool {
        match self {
            Self::DmaBuf { slots, .. } => {
                !slots.is_empty() && slots.iter().all(|slot| slot.framebuffer.is_some())
            }
            Self::MemfdShm { .. } => false,
        }
    }

    /// Builds wire [`SwapchainSlotDesc`] entries and the flattened `SCM_RIGHTS`
    /// descriptor slice for [`RendererMessage::ConfigureOutputSwapchain`].
    fn to_wire(&self) -> Result<(Vec<SwapchainSlotDesc>, Vec<BorrowedFd<'_>>)> {
        match self {
            Self::MemfdShm { slots } => {
                let mut descs = Vec::with_capacity(slots.len());
                let mut fds = Vec::with_capacity(slots.len());
                for slot in slots {
                    descs.push(SwapchainSlotDesc::MemfdShm {
                        width: slot.width,
                        height: slot.height,
                        stride: slot.stride,
                        size_bytes: slot.memfd.len() as u64,
                    });
                    fds.push(slot.memfd.fd());
                }
                ensure!(
                    fds.len() <= MAX_RENDERER_MESSAGE_FDS,
                    "MemfdShm swapchain FD count exceeds MAX_RENDERER_MESSAGE_FDS"
                );
                Ok((descs, fds))
            }
            Self::DmaBuf { slots, .. } => {
                let mut descs = Vec::with_capacity(slots.len());
                let mut fds = Vec::new();
                for slot in slots {
                    let base_fd = fds.len() as u32;
                    for fd in &slot.fds {
                        fds.push(fd.as_fd());
                    }
                    let adjusted_planes = slot
                        .planes
                        .iter()
                        .map(|p| DmaBufPlaneDesc {
                            fd_index: base_fd + p.fd_index,
                            offset: p.offset,
                            stride: p.stride,
                        })
                        .collect();
                    descs.push(SwapchainSlotDesc::DmaBuf {
                        width: slot.width,
                        height: slot.height,
                        fourcc: slot.fourcc,
                        modifier: slot.modifier,
                        planes: adjusted_planes,
                    });
                }
                ensure!(
                    fds.len() <= MAX_RENDERER_MESSAGE_FDS,
                    "DMA-BUF swapchain FD count {} exceeds MAX_RENDERER_MESSAGE_FDS",
                    fds.len()
                );
                Ok((descs, fds))
            }
        }
    }

    #[must_use]
    pub(in crate::compositor) fn memfd_slot(&self, slot: u32) -> Option<&MemfdSlotBacking> {
        match self {
            Self::MemfdShm { slots } => slots.get(slot as usize),
            Self::DmaBuf { .. } => None,
        }
    }
}

/// Scanout swapchain formats in preference order: alpha first, because the
/// renderer composes premultiplied ARGB, then the opaque layout every primary
/// plane supports when a driver offers no shared ARGB modifier.
pub(in crate::compositor) const SCANOUT_SWAPCHAIN_FOURCCS: [Fourcc; 2] =
    [Fourcc::Argb8888, Fourcc::Xrgb8888];

/// What one swapchain format can be allocated with so that both the CRTC's
/// primary plane can scan it out and the renderer can import and draw into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct ScanoutFormatCandidate {
    pub(in crate::compositor) fourcc: Fourcc,
    /// Explicit tiled or compressed modifiers both sides accept, in the plane's
    /// own order. Never contains `Linear` or `Invalid`.
    pub(in crate::compositor) optimal_modifiers: Vec<Modifier>,
    /// `DRM_FORMAT_MOD_LINEAR` is shared, or forced for a foreign render node.
    pub(in crate::compositor) linear: bool,
    /// Neither side names an explicit modifier, so only the driver's implicit
    /// layout (`DRM_FORMAT_MOD_INVALID`) is left.
    pub(in crate::compositor) implicit: bool,
}

impl ScanoutFormatCandidate {
    fn is_empty(&self) -> bool {
        self.optimal_modifiers.is_empty() && !self.linear && !self.implicit
    }
}

/// Prefer tiled modifiers (NVIDIA refuses GBM_BO_USE_LINEAR with EINVAL); require_linear restricts
/// to Linear for cross-GPU scanout.
pub(in crate::compositor) fn negotiate_scanout_formats(
    scanout_formats: impl IntoIterator<Item = smithay::backend::allocator::Format>,
    importable: &[DrmFormatModifier],
    require_linear: bool,
) -> Vec<ScanoutFormatCandidate> {
    let scanout_formats: Vec<_> = scanout_formats.into_iter().collect();
    let mut candidates = Vec::with_capacity(SCANOUT_SWAPCHAIN_FOURCCS.len());
    for fourcc in SCANOUT_SWAPCHAIN_FOURCCS {
        let mut scanout_modifiers: Vec<Modifier> = Vec::new();
        for format in scanout_formats
            .iter()
            .filter(|format| format.code == fourcc)
        {
            if !scanout_modifiers.contains(&format.modifier) {
                scanout_modifiers.push(format.modifier);
            }
        }
        if scanout_modifiers.is_empty() {
            continue;
        }
        let render_modifiers: Vec<Modifier> = importable
            .iter()
            .filter(|entry| entry.renderable && entry.fourcc == fourcc as u32)
            .map(|entry| Modifier::from(entry.modifier))
            .collect();
        let scanout_explicit: Vec<Modifier> = scanout_modifiers
            .iter()
            .copied()
            .filter(|modifier| *modifier != Modifier::Invalid)
            .collect();
        let optimal_modifiers = if require_linear {
            Vec::new()
        } else {
            scanout_explicit
                .iter()
                .copied()
                .filter(|modifier| {
                    *modifier != Modifier::Linear && render_modifiers.contains(modifier)
                })
                .collect()
        };
        // A plane without an IN_FORMATS blob names no explicit modifier, and
        // such a plane scans out a linear buffer.
        let linear = render_modifiers.contains(&Modifier::Linear)
            && (scanout_explicit.is_empty() || scanout_explicit.contains(&Modifier::Linear));
        let implicit = !require_linear
            && scanout_explicit.is_empty()
            && !linear
            && render_modifiers.contains(&Modifier::Invalid);
        let candidate = ScanoutFormatCandidate {
            fourcc,
            optimal_modifiers,
            linear,
            implicit,
        };
        if !candidate.is_empty() {
            candidates.push(candidate);
        }
    }
    candidates
}

/// One `gbm_bo_create_with_modifiers2` attempt for a whole swapchain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct GbmAllocationAttempt {
    pub(in crate::compositor) fourcc: Fourcc,
    pub(in crate::compositor) modifiers: Vec<Modifier>,
    pub(in crate::compositor) flags: GbmBufferFlags,
    pub(in crate::compositor) linear: bool,
}

/// What a swapchain KMS scans out is allocated for.
pub(in crate::compositor) const SCANOUT_SWAPCHAIN_FLAGS: GbmBufferFlags =
    GbmBufferFlags::SCANOUT.union(GbmBufferFlags::RENDERING);

/// What a swapchain only the broker's renderer samples is allocated for: a
/// rotated or mirrored display never scans out the daemon's upright picture.
pub(in crate::compositor) const OFFSCREEN_SWAPCHAIN_FLAGS: GbmBufferFlags =
    GbmBufferFlags::RENDERING;

/// Exhausts each format before the next: optimal modifiers (`base_flags`), `Linear` with
/// same flags, `Linear` + `GBM_BO_USE_LINEAR` (needed by some drivers, refused by NVIDIA), then
/// implicit layout.
pub(in crate::compositor) fn gbm_allocation_attempts(
    candidates: &[ScanoutFormatCandidate],
    base_flags: GbmBufferFlags,
) -> Vec<GbmAllocationAttempt> {
    let mut attempts = Vec::new();
    for candidate in candidates {
        if !candidate.optimal_modifiers.is_empty() {
            attempts.push(GbmAllocationAttempt {
                fourcc: candidate.fourcc,
                modifiers: candidate.optimal_modifiers.clone(),
                flags: base_flags,
                linear: false,
            });
        }
        if candidate.linear {
            attempts.push(GbmAllocationAttempt {
                fourcc: candidate.fourcc,
                modifiers: vec![Modifier::Linear],
                flags: base_flags,
                linear: true,
            });
            attempts.push(GbmAllocationAttempt {
                fourcc: candidate.fourcc,
                modifiers: vec![Modifier::Linear],
                flags: base_flags | GbmBufferFlags::LINEAR,
                linear: true,
            });
        }
        if candidate.implicit {
            attempts.push(GbmAllocationAttempt {
                fourcc: candidate.fourcc,
                modifiers: vec![Modifier::Invalid],
                flags: base_flags,
                linear: false,
            });
        }
    }
    attempts
}

fn allocate_slots(
    attempt: &GbmAllocationAttempt,
    create_slot: &mut impl FnMut(&GbmAllocationAttempt) -> Result<DmaBufSlotBacking>,
) -> Result<Vec<DmaBufSlotBacking>> {
    let mut slots = Vec::with_capacity(SWAPCHAIN_SLOT_COUNT);
    for slot_idx in 0..SWAPCHAIN_SLOT_COUNT {
        let slot =
            create_slot(attempt).with_context(|| format!("GBM scanout BO slot {slot_idx}"))?;
        let modifier = Modifier::from(slot.modifier);
        ensure!(
            slot.fourcc == attempt.fourcc as u32 && attempt.modifiers.contains(&modifier),
            "GBM scanout BO slot {slot_idx} came back as {:#010x}/{modifier:?}, which was not requested",
            slot.fourcc
        );
        slots.push(slot);
    }
    Ok(slots)
}

fn create_gbm_slot(
    allocator: &mut GbmAllocator<DrmDeviceFd>,
    width: u32,
    height: u32,
    attempt: &GbmAllocationAttempt,
) -> Result<DmaBufSlotBacking> {
    let bo = allocator
        .create_buffer_with_flags(
            width,
            height,
            attempt.fourcc,
            &attempt.modifiers,
            attempt.flags,
        )
        .context("allocate")?;
    let dmabuf = bo
        .export()
        .map_err(|err| anyhow::anyhow!("export: {err}"))?;
    let fmt = dmabuf.format();
    let mut fds = Vec::with_capacity(dmabuf.num_planes());
    let mut planes = Vec::with_capacity(dmabuf.num_planes());
    for (plane_idx, ((handle, offset), stride)) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .enumerate()
    {
        let dup_fd = fcntl_dupfd_cloexec(handle, 0)
            .with_context(|| format!("dup exported DMA-BUF plane {plane_idx} FD"))?;
        fds.push(dup_fd);
        planes.push(DmaBufPlaneDesc {
            fd_index: plane_idx as u32,
            offset,
            stride,
        });
    }
    Ok(DmaBufSlotBacking {
        width,
        height,
        fourcc: fmt.code as u32,
        modifier: u64::from(fmt.modifier),
        planes,
        fds,
        _gbm_bo: Some(bo),
        framebuffer: None,
    })
}

#[derive(Debug)]
struct ShmUploadSlot {
    memfd: SealedMemfd,
    /// The buffer whose pixels it holds while a daemon may still read them;
    /// a slot naming one is never written.
    holds: Option<u64>,
    /// Moves on every commit staged here, so the oldest is known.
    staged: u64,
    /// What the surface changed since the memfd was last written. Once this is
    /// copied it holds the whole of the newest commit.
    stale: PixelRegion,
}

/// How the pixels of a `wl_shm` commit lie in memory. A commit laid out
/// otherwise than the one before shares nothing with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShmUploadShape {
    width: u32,
    height: u32,
    stride: u32,
    fourcc: u32,
}

pub(in crate::compositor) struct ClientShmCommit<'a> {
    /// Wayland ObjectIds are reused after surface close, so damage diffs must verify matching
    /// surface.
    pub(in crate::compositor) surface: Option<ObjectId>,
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
    pub(in crate::compositor) stride: u32,
    pub(in crate::compositor) fourcc: u32,
    /// `height` rows, `stride` bytes apart.
    pub(in crate::compositor) pixels: &'a [u8],
    /// Where the surface stands: moves on with every commit that changed it.
    pub(in crate::compositor) commit: u64,
    /// What the surface changed since it stood at an earlier commit, or
    /// `None` when that is not known any more.
    pub(in crate::compositor) changed_since: &'a dyn Fn(u64) -> Option<Vec<PixelRect>>,
}

impl ClientShmCommit<'_> {
    fn shape(&self) -> ShmUploadShape {
        ShmUploadShape {
            width: self.width,
            height: self.height,
            stride: self.stride,
            fourcc: self.fourcc,
        }
    }
}

/// The commit staged last: changes are counted from it.
#[derive(Debug)]
struct StagedShmCommit {
    buffer_id: u64,
    surface: Option<ObjectId>,
    commit: u64,
}

/// Reusable `wl_shm` upload memfds of one shape (at most [`MAX_SHM_UPLOAD_SLOTS`]). Each commit
/// adds its damage to every slot's `stale` and the daemon's `unregistered` so each only
/// copies/receives what it missed.
#[derive(Debug)]
struct ShmUploadPool {
    shape: ShmUploadShape,
    slots: Vec<ShmUploadSlot>,
    staged: u64,
    newest: Option<StagedShmCommit>,
    /// The buffer the active daemon last took, and what changed since.
    registered: Option<u64>,
    unregistered: PixelRegion,
    #[cfg(test)]
    copied_bytes: u64,
}

impl ShmUploadPool {
    fn new(shape: ShmUploadShape) -> Self {
        Self {
            shape,
            slots: Vec::new(),
            staged: 0,
            newest: None,
            registered: None,
            unregistered: PixelRegion::full(shape.width, shape.height),
            #[cfg(test)]
            copied_bytes: 0,
        }
    }

    fn size_bytes(&self) -> usize {
        self.shape.stride as usize * self.shape.height as usize
    }

    /// Takes note of what `commit` changed, which nothing holds yet. A buffer
    /// that says it changed nothing is another buffer all the same, so it is
    /// taken as changed whole.
    fn changed(&mut self, buffer_id: u64, commit: &ClientShmCommit<'_>) {
        let changed = self
            .newest
            .as_ref()
            .filter(|newest| newest.surface.is_some() && newest.surface == commit.surface)
            .and_then(|newest| (commit.changed_since)(newest.commit))
            .filter(|rects| !rects.is_empty());
        let mut region = PixelRegion::empty(self.shape.width, self.shape.height);
        match changed {
            Some(rects) => rects.into_iter().for_each(|rect| region.add(rect)),
            None => region.add_everything(),
        }
        for slot in &mut self.slots {
            slot.stale.add_region(&region);
        }
        self.unregistered.add_region(&region);
        self.newest = Some(StagedShmCommit {
            buffer_id,
            surface: commit.surface.clone(),
            commit: commit.commit,
        });
    }

    /// Evicting the oldest slot allocates a fresh memfd rather than overwriting it so daemons still
    /// reading the old FD are unaffected.
    fn free_slot(&mut self) -> Result<usize> {
        if let Some(index) = self.slots.iter().position(|slot| slot.holds.is_none()) {
            return Ok(index);
        }
        let slot = ShmUploadSlot {
            memfd: SealedMemfd::create("seeddesk-client-shm", self.size_bytes(), true)
                .context("allocate client SHM upload memfd")?,
            holds: None,
            staged: 0,
            stale: PixelRegion::full(self.shape.width, self.shape.height),
        };
        if self.slots.len() < MAX_SHM_UPLOAD_SLOTS {
            self.slots.push(slot);
            return Ok(self.slots.len() - 1);
        }
        let oldest = self
            .slots
            .iter()
            .enumerate()
            .min_by_key(|(_, slot)| slot.staged)
            .map_or(0, |(index, _)| index);
        self.slots[oldest] = slot;
        Ok(oldest)
    }

    /// Writes what slot `index` missed out of the newest commit's `pixels`.
    fn fill(&mut self, index: usize, pixels: &[u8]) {
        let stride = self.shape.stride as usize;
        let slot = &mut self.slots[index];
        let memory = slot.memfd.as_mut_slice();
        for rect in slot.stale.rects() {
            // Rows reaching from edge to edge are one piece, padding included.
            let (rows, row_bytes) = if rect.width == self.shape.width {
                (1, stride * rect.height as usize)
            } else {
                (rect.height as usize, rect.width as usize * 4)
            };
            let start = rect.y as usize * stride + rect.x as usize * 4;
            for row in 0..rows {
                let at = start + row * stride;
                memory[at..at + row_bytes].copy_from_slice(&pixels[at..at + row_bytes]);
            }
            #[cfg(test)]
            {
                self.copied_bytes += (rows * row_bytes) as u64;
            }
        }
        slot.stale.clear();
    }

    /// What to tell the daemons `buffer_id` changed: nothing when that is
    /// everything, or counted from no buffer they were given.
    fn damage_of(&self, buffer_id: u64) -> Option<ClientBufferDamage> {
        let newest = self.newest.as_ref()?;
        if newest.buffer_id != buffer_id || self.unregistered.is_full() {
            return None;
        }
        Some(ClientBufferDamage {
            base_buffer_id: self.registered?,
            rects: self.unregistered.rects().to_vec(),
        })
    }

    /// A daemon took `buffer_id` over and may still read `reading`: every
    /// other slot is free. Nothing else of the surface can be read any more,
    /// for a daemon reads only a surface's newest buffer anew.
    fn taken_over(&mut self, buffer_id: u64, reading: &BTreeSet<u64>) {
        for slot in &mut self.slots {
            slot.holds = slot
                .holds
                .filter(|held| *held == buffer_id || reading.contains(held));
        }
        if self
            .newest
            .as_ref()
            .is_some_and(|newest| newest.buffer_id == buffer_id)
        {
            self.registered = Some(buffer_id);
            self.unregistered.clear();
        }
    }
}

/// Output color parameters retained by the broker for automatic hot-reload replay.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::compositor) struct OutputColorState {
    pub(in crate::compositor) linear_mode: bool,
    pub(in crate::compositor) matrix_3x3: [[f32; 3]; 3],
    pub(in crate::compositor) encode_luts: Option<[Vec<u16>; 3]>,
    pub(in crate::compositor) opacity: f32,
}

/// Source color description retained by the broker for hot-reload replay.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::compositor) struct SourceColorState {
    pub(in crate::compositor) matrix_3x3: [[f32; 3]; 3],
    pub(in crate::compositor) decode_luts: Option<[Vec<u16>; 3]>,
    pub(in crate::compositor) premultiplied: bool,
}

/// What the daemon draws into for one display: the upright picture's own
/// pixels and scale, which on a rotated display are its mode's turned, and on
/// a mirror its source's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct OutputShape {
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
    pub(in crate::compositor) refresh_mhz: u32,
    pub(in crate::compositor) scale_percent: u16,
    /// KMS may show the slots as they are. Two shapes of one size differ in
    /// this after a half turn, and need different buffers.
    pub(in crate::compositor) scans_out: bool,
}

#[derive(Debug)]
struct TrackedOutput {
    shape: OutputShape,
    backing: SwapchainBacking,
    next_slot: u32,
    output_color: Option<OutputColorState>,
    /// Slot KMS is scanning out right now; never rendered into until a later
    /// flip replaces it.
    displayed_slot: Option<u32>,
    /// Slot queued in an atomic commit whose flip has not completed yet.
    pending_slot: Option<u32>,
    /// Slot holding the background the broker drew its own last frame over.
    /// The GPU may read it until that frame's flip, so the next background
    /// goes elsewhere, or names it again when nothing in it changed.
    background_slot: Option<u32>,
    /// Old swapchain kept alive until a new frame displays, because destroying an active KMS FB
    /// turns the plane off.
    retired: Option<SwapchainBacking>,
    /// Distinguishes this swapchain from every earlier one of the output, so
    /// a scanout refusal is remembered for exactly the buffers it refused.
    generation: u64,
}

impl TrackedOutput {
    /// The next ring slot that is neither on screen, queued for the next flip
    /// nor behind the broker's own last frame. With three slots at most two
    /// are pinned, so one is always free: the broker draws no frame while a
    /// flip is queued.
    fn next_free_slot(&mut self) -> u32 {
        let slot_count = (self.backing.slot_count() as u32).max(1);
        for step in 0..slot_count {
            let candidate = (self.next_slot + step) % slot_count;
            let pinned = [self.displayed_slot, self.pending_slot, self.background_slot];
            if !pinned.contains(&Some(candidate)) {
                self.next_slot = (candidate + 1) % slot_count;
                return candidate;
            }
        }
        let fallback = self.next_slot % slot_count;
        self.next_slot = (fallback + 1) % slot_count;
        fallback
    }
}

/// A theme bundle's `(theme_name, bundle_dir)`: what a quarantine refuses
/// under any trust.
type ThemeBundleKey = (String, Option<String>);

/// The Theme Bundle 2.0 the render daemon was last asked to stage
/// (`StageThemeBundle`), replayed into every candidate or respawned daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct TrackedThemeBundle {
    pub(in crate::compositor) theme_name: String,
    pub(in crate::compositor) bundle_dir: Option<String>,
    pub(in crate::compositor) trust_mode: ThemeBundleTrustMode,
}

impl TrackedThemeBundle {
    fn original() -> Self {
        Self {
            theme_name: "original".to_owned(),
            bundle_dir: None,
            trust_mode: ThemeBundleTrustMode::Clear,
        }
    }

    fn is(
        &self,
        theme_name: &str,
        bundle_dir: Option<&str>,
        trust_mode: ThemeBundleTrustMode,
    ) -> bool {
        self.theme_name == theme_name
            && self.bundle_dir.as_deref() == bundle_dir
            && self.trust_mode == trust_mode
    }

    fn key(&self) -> ThemeBundleKey {
        (self.theme_name.clone(), self.bundle_dir.clone())
    }

    /// Only quarantine a bundle the peer was actually asked to prepare.
    fn key_for(&self, minor: u16) -> Option<ThemeBundleKey> {
        (self.trust_mode.for_peer(minor) != ThemeBundleTrustMode::Clear).then(|| self.key())
    }

    /// Downgrading to Original clears bundle_dir, while an explicit Clear preserves it so protocol
    /// validation still runs.
    fn message_for(&self, minor: u16) -> RendererMessage {
        let trust_mode = self.trust_mode.for_peer(minor);
        if trust_mode == ThemeBundleTrustMode::Clear && trust_mode != self.trust_mode {
            return RendererMessage::StageThemeBundle {
                theme_name: "original".to_owned(),
                bundle_dir: None,
                trust_mode,
            };
        }
        RendererMessage::StageThemeBundle {
            theme_name: self.theme_name.clone(),
            bundle_dir: self.bundle_dir.clone(),
            trust_mode,
        }
    }
}

#[derive(Debug)]
struct TrackedClientBuffer {
    surface_id: u64,
    refusal_key: u64,
    backing: ClientBufferBacking,
    fds: Vec<OwnedFd>,
}

impl TrackedClientBuffer {
    fn try_clone(&self) -> Result<Self> {
        let fds: Vec<BorrowedFd<'_>> = self.fds.iter().map(AsFd::as_fd).collect();
        Ok(Self {
            surface_id: self.surface_id,
            refusal_key: self.refusal_key,
            backing: self.backing.clone(),
            fds: warmup::duplicate_fds(&fds)?,
        })
    }
}

/// Classification of a render daemon runtime failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum DaemonFailureReason {
    NotRunning,
    WatchdogTimeout { limit: Duration },
    PeerClosed,
    ProtocolError(String),
    DeviceLost,
    SendFailed(String),
}

pub(in crate::compositor) struct FrameSubmitRequest<'a> {
    pub(in crate::compositor) output_id: u32,
    pub(in crate::compositor) target_present_ns: u64,
    /// Explicit swapchain slot index, or `None` to advance the output's 3-slot ring.
    pub(in crate::compositor) swapchain_slot: Option<u32>,
    /// The display shows the daemon's last frame, so an unchanged one shows
    /// its slot again: the daemon is told which that is and may draw nothing.
    /// Off whenever anything else may be on screen.
    pub(in crate::compositor) reshows_displayed: bool,
    pub(in crate::compositor) plane: ScenePlaneKind,
    /// Optional binary `SceneDeltaBatch` payload written into the shared `SceneRing`.
    pub(in crate::compositor) scene_delta_bytes: &'a [u8],
    /// Broker-simulated particle snapshots for this output's frame, front to back.
    pub(in crate::compositor) frame_particles: &'a [FrameParticle],
    /// Deduplicated custom particle sprite templates referenced by `frame_particles`.
    /// Only sprites absent or changed on the active daemon session are copied into `SDP2`.
    pub(in crate::compositor) frame_particle_sprites: &'a [CustomParticleSprite],
    pub(in crate::compositor) background_rgba: [f32; 4],
    pub(in crate::compositor) pointer_pos: [f32; 2],
    pub(in crate::compositor) pointer_vel: [f32; 2],
    pub(in crate::compositor) reduce_motion: bool,
    pub(in crate::compositor) high_contrast: bool,
    pub(in crate::compositor) screen_effects_off: bool,
    /// Whether a window shown on any output shows one of SeedDesk's own cards.
    pub(in crate::compositor) host_card_shown: bool,
    /// Asks for the desktop's background layer alone, which the broker puts
    /// behind a frame it draws itself. Only for a daemon that
    /// [draws such frames](RenderDaemonHost::supports_background_only).
    pub(in crate::compositor) background_only: bool,
}

#[derive(Debug)]
pub(in crate::compositor) enum FrameOutcome {
    /// Active daemon rendered (or reused an idle frame) inside the 250 ms watchdog.
    Presented {
        output_id: u32,
        /// The slot holding the frame: the one asked for, or the displayed
        /// one where that holds it already.
        swapchain_slot: u32,
        status: FrameStatus,
        damage: Vec<DamageRectF>,
        render_done_fence: Option<OwnedFd>,
        has_active_animations: bool,
        reused_idle_frame: bool,
        timings: RendererPassTimings,
        world: WorldAnswer,
    },
    /// Nothing presented; caller falls back to the broker renderer (which draws the lock screen on
    /// `Exclusive` so no normal-plane pixel shows and no Wayland client disconnects). Failed daemon
    /// is torn down and replaced off-loop.
    DaemonFailed {
        output_id: u32,
        swapchain_slot: u32,
        plane: ScenePlaneKind,
        reason: DaemonFailureReason,
        /// A replacement daemon is warming up (or already was).
        recovering: bool,
    },
}

/// Parameters for one canonical SDR [`RenderDaemonHost::submit_capture`] call.
pub(in crate::compositor) struct CaptureRequest<'a> {
    pub(in crate::compositor) output_id: u32,
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
    pub(in crate::compositor) scene_delta_bytes: &'a [u8],
    pub(in crate::compositor) background_rgba: [f32; 4],
    pub(in crate::compositor) target_present_ns: u64,
    pub(in crate::compositor) pointer_pos: [f32; 2],
    pub(in crate::compositor) reduce_motion: bool,
    pub(in crate::compositor) high_contrast: bool,
    pub(in crate::compositor) screen_effects_off: bool,
    pub(in crate::compositor) host_card_shown: bool,
    pub(in crate::compositor) composite_desktop: bool,
}

#[derive(Debug)]
pub(in crate::compositor) enum CaptureOutcome {
    Captured {
        output_id: u32,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        bytes_written: u64,
    },
    Rejected {
        output_id: u32,
        error: String,
    },
    DaemonFailed {
        output_id: u32,
        reason: DaemonFailureReason,
        /// A replacement daemon is warming up (or already was).
        recovering: bool,
    },
}

/// One `SceneRing` slice a message references, which the daemon may not
/// have read yet: written for the message numbered `seq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RingClaim {
    seq: u64,
    start: usize,
    end: usize,
}

/// Daemon processes messages in order, so a reply for seq proves all SceneRing slices <= seq are
/// consumed.
#[derive(Clone, Debug)]
struct RingWriter {
    capacity: usize,
    cursor: usize,
    unread: VecDeque<RingClaim>,
}

impl RingWriter {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            cursor: SCENE_RING_DATA_START,
            unread: VecDeque::new(),
        }
    }

    fn max_payload(&self) -> usize {
        self.capacity.saturating_sub(SCENE_RING_DATA_START)
    }

    fn has_unread(&self) -> bool {
        !self.unread.is_empty()
    }

    /// The offset a slice of `len` bytes can be written at without touching
    /// any slice the daemon may still read, if there is one.
    fn place(&self, len: usize) -> Option<usize> {
        if len > self.max_payload() {
            return None;
        }
        let fits_at_cursor = self
            .cursor
            .checked_add(len)
            .is_some_and(|end| end <= self.capacity);
        let (Some(oldest), Some(newest)) = (self.unread.front(), self.unread.back()) else {
            return Some(if fits_at_cursor {
                self.cursor
            } else {
                SCENE_RING_DATA_START
            });
        };
        let tail = oldest.start;
        if newest.start < oldest.start {
            // The unread slices wrapped: only the gap between the newest's end
            // and the oldest's start is free.
            return (self.cursor + len <= tail).then_some(self.cursor);
        }
        if fits_at_cursor {
            Some(self.cursor)
        } else if SCENE_RING_DATA_START + len <= tail {
            Some(SCENE_RING_DATA_START)
        } else {
            None
        }
    }

    fn fits_all(&self, lens: impl IntoIterator<Item = usize>) -> bool {
        let mut trial = self.clone();
        for len in lens {
            if len == 0 {
                continue;
            }
            let Some(start) = trial.place(len) else {
                return false;
            };
            trial.claim(0, start, len);
        }
        true
    }

    fn claim(&mut self, seq: u64, start: usize, len: usize) {
        self.unread.push_back(RingClaim {
            seq,
            start,
            end: start + len,
        });
        self.cursor = start + len;
    }

    /// The daemon answered the message numbered `seq`: every slice written
    /// for a message up to it has been read. Once none is left unread, the
    /// next slice starts at the ring's beginning again.
    fn answered(&mut self, seq: u64) {
        while self.unread.front().is_some_and(|claim| claim.seq <= seq) {
            self.unread.pop_front();
        }
        if self.unread.is_empty() {
            self.cursor = SCENE_RING_DATA_START;
        }
    }
}

#[derive(Debug)]
enum RingWriteError {
    TooLarge(anyhow::Error),
    /// The daemon could not be reached while waiting for it to read.
    Transport(anyhow::Error),
}

/// A client buffer a daemon refused while it warmed up or stood staged.
struct RefusedReplay {
    buffer_id: u64,
    refusal_key: u64,
    reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UploadedCustomParticleSprite {
    width: u32,
    height: u32,
    tumble_shade: bool,
    digest: u64,
}

fn custom_particle_sprite_digest(rgba: &[u8]) -> u64 {
    let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in rgba {
        digest = (digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    digest
}

struct DaemonInstance {
    binary: PathBuf,
    conn: DaemonConnection,
    capabilities: DaemonCapabilities,
    /// The protocol minor version this daemon was built with, as its
    /// `RendererReady` states it; 0 until it answered.
    protocol_minor: u16,
    next_seq: u64,
    ring: RingWriter,
    /// Custom particle sprite bitmaps guaranteed present on this daemon session (`SDP2` minor 16).
    /// Maintained as an inductive subset `H ⊆ D` of the daemon's 16-entry cache: cleared on any
    /// `Rejected` frame, narrowed to `active_ids` whenever new/changed sprites are uploaded, and
    /// reset automatically when a fresh daemon replaces this instance.
    uploaded_custom_particle_sprites: BTreeMap<u64, UploadedCustomParticleSprite>,
    /// The daemon was sent a request carrying another source's content (a
    /// client buffer or desktop raster) and has not answered
    /// it yet. A daemon that dies or hangs meanwhile died of that content.
    content_request_in_flight: bool,
    /// The client buffers this daemon refused to import while warming up,
    /// which the host forgets once it takes over.
    refused_replays: Vec<RefusedReplay>,
    reaped: bool,
    /// The eventfd this daemon handed over in `RendererReady`, readable when
    /// a frame it drew left out a pipeline that has since been built; taken
    /// into the host's [`FrameWakeRelay`] when the daemon becomes active.
    frame_wake: Option<OwnedFd>,
}

/// Stable epoll fd watched by the broker event loop holding the active daemon's frame wake. Respawn
/// or hot reload swaps the inner fd without changing the loop descriptor.
struct FrameWakeRelay {
    epoll: OwnedFd,
    member: Option<OwnedFd>,
}

impl FrameWakeRelay {
    fn new() -> io::Result<Self> {
        Ok(Self {
            epoll: rustix::event::epoll::create(rustix::event::epoll::CreateFlags::CLOEXEC)?,
            member: None,
        })
    }

    fn watch(&mut self, wake: Option<OwnedFd>) {
        if let Some(old) = self.member.take() {
            let _ = rustix::event::epoll::delete(&self.epoll, &old);
        }
        let Some(wake) = wake else {
            return;
        };
        // Reading it must never block the event loop.
        let nonblocking = rustix::fs::fcntl_getfl(&wake)
            .and_then(|flags| rustix::fs::fcntl_setfl(&wake, flags | rustix::fs::OFlags::NONBLOCK));
        let added = nonblocking.and_then(|()| {
            rustix::event::epoll::add(
                &self.epoll,
                &wake,
                rustix::event::epoll::EventData::new_u64(0),
                rustix::event::epoll::EventFlags::IN,
            )
        });
        match added {
            Ok(()) => self.member = Some(wake),
            Err(error) => warn!(
                event = "render_daemon_frame_wake_refused",
                %error,
                "the render daemon's frame wake cannot be watched; frames missing a pipeline wait for other damage"
            ),
        }
    }

    /// Stop watching if still readable after draining (not a valid eventfd), preventing an epoll
    /// busy-loop.
    fn take(&mut self) -> bool {
        let Some(member) = &self.member else {
            return false;
        };
        let mut counter = [0_u8; 8];
        let woke = matches!(rustix::io::read(member, &mut counter), Ok(8));
        if seeddesk_wait::ready(
            member,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now,
        )
        .unwrap_or(true)
        {
            warn!(
                event = "render_daemon_frame_wake_refused",
                "the render daemon's frame wake stays readable; it is no longer watched"
            );
            self.watch(None);
        }
        woke
    }
}

impl std::fmt::Debug for DaemonInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonInstance")
            .field("binary", &self.binary)
            .field("capabilities", &self.capabilities)
            .field("next_seq", &self.next_seq)
            .finish()
    }
}

impl DaemonInstance {
    fn new(binary: PathBuf, conn: DaemonConnection) -> Self {
        let ring = RingWriter::new(conn.ring.len());
        Self {
            binary,
            conn,
            capabilities: DaemonCapabilities {
                backend: RendererBackendKind::Cpu,
                transport: TransportKind::MemfdShm,
                device_identity: String::new(),
                fp16_linear_verified: false,
                importable_formats: Vec::new(),
                build_id: String::new(),
            },
            protocol_minor: 0,
            next_seq: 1,
            ring,
            uploaded_custom_particle_sprites: BTreeMap::new(),
            content_request_in_flight: false,
            refused_replays: Vec::new(),
            frame_wake: None,
            reaped: false,
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    fn ring_answered(&mut self, seq: u64) {
        self.ring.answered(seq);
    }

    /// Writes `bytes` into the `SceneRing` for the message sent next, or
    /// answers `None` when no free bytes are left without overwriting a slice
    /// the daemon may still read.
    fn try_write_ring_bytes(&mut self, bytes: &[u8]) -> Option<RingSlice> {
        if bytes.is_empty() {
            return Some(RingSlice::EMPTY);
        }
        let offset = self.ring.place(bytes.len())?;
        self.conn.ring.as_mut_slice()[offset..offset + bytes.len()].copy_from_slice(bytes);
        // The message this slice belongs to is the next one numbered.
        self.ring.claim(self.next_seq, offset, bytes.len());
        Some(RingSlice {
            offset: offset as u32,
            len: bytes.len() as u32,
        })
    }

    /// Writes `bytes` into the `SceneRing` for the message sent next. When
    /// unread slices fill the ring, waits (bounded by `watchdog`) for the
    /// daemon to read them first, so no slice is ever overwritten unread.
    fn write_ring_bytes(
        &mut self,
        bytes: &[u8],
        watchdog: AnswerWatchdog,
    ) -> std::result::Result<RingSlice, RingWriteError> {
        if bytes.len() > self.ring.max_payload() {
            return Err(RingWriteError::TooLarge(anyhow::anyhow!(
                "SceneRing write of {} bytes exceeds available capacity {}",
                bytes.len(),
                self.ring.max_payload()
            )));
        }
        if let Some(slice) = self.try_write_ring_bytes(bytes) {
            return Ok(slice);
        }
        self.sync_ring(watchdog)
            .map_err(RingWriteError::Transport)?;
        self.try_write_ring_bytes(bytes).ok_or_else(|| {
            RingWriteError::TooLarge(anyhow::anyhow!(
                "SceneRing write of {} bytes did not fit an empty ring",
                bytes.len()
            ))
        })
    }

    fn max_payload_bytes(&self) -> usize {
        self.conn.endpoint.max_payload_bytes()
    }

    fn send_one_way(&mut self, msg: &RendererMessage) -> Result<()> {
        let seq = self.alloc_seq();
        self.conn.endpoint.send_message(seq, msg, &[])
    }

    /// Sends one request message, awaits a matching-sequence reply bounded by
    /// `watchdog`, validates the reply with `parse`, and marks the `SceneRing`
    /// answered. When `content_request` is true, `content_request_in_flight`
    /// stays set while waiting for the daemon's reply so a crash or hang on
    /// client/desktop content does not quarantine an unverified theme bundle.
    #[allow(clippy::too_many_arguments)]
    fn request_reply<T>(
        &mut self,
        msg: &RendererMessage,
        fds: &[BorrowedFd<'_>],
        watchdog: AnswerWatchdog,
        request_name: &str,
        reply_name: &str,
        content_request: bool,
        parse: impl FnOnce(RendererMessage) -> Result<T>,
    ) -> Result<T> {
        let seq = self.alloc_seq();
        self.conn.endpoint.send_message(seq, msg, fds)?;
        if content_request {
            self.content_request_in_flight = true;
        }
        // Armed once the request is sent: a send waiting for room has its own bound.
        let answer = watchdog.arm();
        let (reply_seq, reply_msg, _) = recv_reply_bounded(&self.conn.endpoint, &answer)
            .map_err(|reason| anyhow::anyhow!("{request_name} failed: {reason:?}"))?;
        if content_request {
            self.content_request_in_flight = false;
        }
        ensure!(
            reply_seq == seq,
            "{reply_name} seq mismatch: expected {seq}, got {reply_seq}"
        );
        let result = parse(reply_msg)?;
        // Any answered request sent after earlier fire-and-forget SceneRing
        // slices proves the daemon has already consumed them.
        self.ring_answered(seq);
        Ok(result)
    }

    fn write_ring_for_frame(
        &mut self,
        bytes: &[u8],
        watchdog: AnswerWatchdog,
    ) -> std::result::Result<RingSlice, DaemonFailureReason> {
        self.write_ring_bytes(bytes, watchdog)
            .map_err(|err| match err {
                RingWriteError::TooLarge(err) => {
                    DaemonFailureReason::ProtocolError(format!("{err:#}"))
                }
                RingWriteError::Transport(err) => {
                    DaemonFailureReason::SendFailed(format!("{err:#}"))
                }
            })
    }

    fn write_ring_pair_for_frame(
        &mut self,
        first: &[u8],
        second: &[u8],
        watchdog: AnswerWatchdog,
    ) -> std::result::Result<(RingSlice, Option<RingSlice>), DaemonFailureReason> {
        if second.is_empty() {
            return self
                .write_ring_for_frame(first, watchdog)
                .map(|slice| (slice, None));
        }
        let max_payload = self.ring.max_payload();
        if first.len().saturating_add(second.len()) > max_payload {
            return Err(DaemonFailureReason::ProtocolError(format!(
                "SceneRing pair of {} + {} bytes exceeds available capacity {max_payload}",
                first.len(),
                second.len()
            )));
        }
        if !self.ring.fits_all([first.len(), second.len()]) {
            self.sync_ring(watchdog)
                .map_err(|err| DaemonFailureReason::SendFailed(format!("{err:#}")))?;
        }
        let first_slice = self.try_write_ring_bytes(first).ok_or_else(|| {
            DaemonFailureReason::ProtocolError(format!(
                "SceneRing write of {} bytes did not fit after sync",
                first.len()
            ))
        })?;
        let second_slice = self.try_write_ring_bytes(second).ok_or_else(|| {
            DaemonFailureReason::ProtocolError(format!(
                "SceneRing write of {} bytes did not fit with {} bytes",
                second.len(),
                first.len()
            ))
        })?;
        Ok((first_slice, Some(second_slice)))
    }

    fn request_frame_reply(
        &mut self,
        msg: &RendererMessage,
        fds: &[BorrowedFd<'_>],
        watchdog: AnswerWatchdog,
        reply_name: &str,
    ) -> std::result::Result<(RendererMessage, Vec<OwnedFd>), DaemonFailureReason> {
        let seq = self.alloc_seq();
        self.conn
            .endpoint
            .send_message(seq, msg, fds)
            .map_err(|err| DaemonFailureReason::SendFailed(format!("{err:#}")))?;
        // Armed once the request is sent: a send waiting for room has its own bound.
        let answer = watchdog.arm();
        let (reply_seq, reply_msg, reply_fds) = recv_reply_bounded(&self.conn.endpoint, &answer)?;
        if reply_seq != seq {
            return Err(DaemonFailureReason::ProtocolError(format!(
                "{reply_name} sequence mismatch: expected {seq}, got {reply_seq}"
            )));
        }
        self.ring_answered(seq);
        Ok((reply_msg, reply_fds))
    }

    /// One bounded `Ping`/`Pong` round trip, after which the daemon has read
    /// every `SceneRing` slice written before it.
    fn sync_ring(&mut self, watchdog: AnswerWatchdog) -> Result<()> {
        let nonce = self.next_seq ^ 0x5EED_D35C_0000_0001;
        self.request_reply(
            &RendererMessage::Ping { nonce },
            &[],
            watchdog,
            "SceneRing sync Ping",
            "SceneRing sync Pong",
            false,
            |reply| match reply {
                RendererMessage::Pong { nonce: reply_nonce } if reply_nonce == nonce => Ok(()),
                other => bail!("expected matching Pong for SceneRing sync, got {other:?}"),
            },
        )
    }

    fn drain_and_reap(mut self, timeout: Duration) {
        let _ = self.send_one_way(&RendererMessage::DrainAndExit);
        self.conn.lifecycle.drain_and_reap(timeout);
        self.reaped = true;
    }

    fn kill_and_reap(mut self) {
        self.conn.lifecycle.kill_and_reap();
        self.reaped = true;
    }
}

impl Drop for DaemonInstance {
    fn drop(&mut self) {
        if !self.reaped {
            self.conn.lifecycle.kill_and_reap();
            self.reaped = true;
        }
    }
}

/// Maximum intermediate retained-scene deltas buffered per `(plane, for_capture, scene_id)`
/// before forcing a clean `is_full_reset` from `seeddesk-desktop`.
pub(in crate::compositor) const MAX_QUEUED_RETAINED_DELTAS: usize = 256;

/// One broker-adopted `RetainedScenePayload` together with the broker-adopted
/// revision that immediately preceded it on the same stream.
#[derive(Clone, Debug)]
pub(in crate::compositor) struct QueuedRetainedDelta {
    pub(in crate::compositor) payload: crate::desktop_protocol::RetainedScenePayload,
    pub(in crate::compositor) prev_revision: Option<u64>,
}

#[derive(Clone, Debug)]
pub(in crate::compositor) enum PendingSceneDeltas {
    UpToDate,
    /// Apply every delta in order ahead of `SubmitFrame` / `SubmitCapture`.
    Deltas(Vec<QueuedRetainedDelta>),
    /// The daemon's base revision is absent or behind the retained history
    /// (e.g., fresh/respawned daemon or queue overflow); ask `seeddesk-desktop`
    /// for a fresh `is_full_reset` batch.
    NeedsFullReset,
}

/// (epoch, revision): revisions restart when the desktop restarts, so revisions only match within
/// the same epoch.
pub(in crate::compositor) type SceneStreamStamp = (u64, u64);

/// Broker-side history of adopted `RetainedScenePayload` deltas per `(plane, for_capture,
/// scene_id)` so intermediate compositions between VBlanks/captures reach `seeddesk-renderer`. Each
/// full reset clears that stream's queue and opens a new epoch.
#[derive(Clone, Debug, Default)]
pub(in crate::compositor) struct RetainedSceneStreamHistory {
    queues: BTreeMap<(ScenePlaneKind, bool, u32), VecDeque<QueuedRetainedDelta>>,
    last_adopted: BTreeMap<(ScenePlaneKind, bool, u32), SceneStreamStamp>,
    /// Last adopted full-reset bytes per stream, so duplicate identical resets are no-ops instead
    /// of bumping the epoch.
    last_adopted_reset: BTreeMap<(ScenePlaneKind, bool, u32), std::sync::Arc<[u8]>>,
    visible_reset_requested: bool,
    capture_reset_requested: bool,
}

impl RetainedSceneStreamHistory {
    /// Records one broker-adopted payload in exact causal order. Returns `true`
    /// if the bounded queue overflowed: its deltas are dropped, and the caller
    /// asks the desktop for a fresh full reset, waking it to send one.
    pub(in crate::compositor) fn record(
        &mut self,
        plane: ScenePlaneKind,
        for_capture: bool,
        payload: &crate::desktop_protocol::RetainedScenePayload,
    ) -> bool {
        let key = (plane, for_capture, payload.scene_id);
        let previous = self.last_adopted.get(&key).copied();
        let reset_pending = if for_capture {
            self.capture_reset_requested
        } else {
            self.visible_reset_requested
        };
        if previous.is_some_and(|(_, revision)| revision == payload.revision) {
            if !payload.is_full_reset {
                return false;
            }
            if !reset_pending
                && self.last_adopted_reset.get(&key).is_some_and(|prev_bytes| {
                    std::sync::Arc::ptr_eq(prev_bytes, &payload.delta_bytes)
                        || *prev_bytes == payload.delta_bytes
                })
            {
                return false;
            }
        }
        let epoch = previous.map_or(0, |(epoch, _)| epoch);
        let (epoch, prev_revision) = if payload.is_full_reset {
            if for_capture {
                self.capture_reset_requested = false;
            } else {
                self.visible_reset_requested = false;
            }
            self.last_adopted_reset
                .insert(key, std::sync::Arc::clone(&payload.delta_bytes));
            (epoch.wrapping_add(1), None)
        } else {
            self.last_adopted_reset.remove(&key);
            (epoch, previous.map(|(_, revision)| revision))
        };
        let queue = self.queues.entry(key).or_default();
        if payload.is_full_reset {
            queue.clear();
        }
        queue.push_back(QueuedRetainedDelta {
            payload: payload.clone(),
            prev_revision,
        });
        self.last_adopted.insert(key, (epoch, payload.revision));
        if queue.len() > MAX_QUEUED_RETAINED_DELTAS {
            queue.clear();
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(in crate::compositor) fn queued(
        &self,
        plane: ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
    ) -> usize {
        self.queues
            .get(&(plane, for_capture, scene_id))
            .map_or(0, VecDeque::len)
    }

    /// The stamp a daemon that applied `revision` of `(plane, for_capture,
    /// scene_id)` now holds: the stream's current epoch with that revision.
    #[must_use]
    pub(in crate::compositor) fn stamp(
        &self,
        plane: ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
        revision: u64,
    ) -> SceneStreamStamp {
        let epoch = self
            .last_adopted
            .get(&(plane, for_capture, scene_id))
            .map_or(0, |(epoch, _)| *epoch);
        (epoch, revision)
    }

    /// Computes the exact ordered deltas `daemon` must apply to catch up from
    /// `daemon_applied` to the latest broker-adopted revision on `(plane, for_capture, scene_id)`.
    /// A daemon holding an earlier epoch only ever starts from a full reset.
    #[must_use]
    pub(in crate::compositor) fn pending_for_daemon(
        &self,
        plane: ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
        daemon_applied: Option<SceneStreamStamp>,
    ) -> PendingSceneDeltas {
        let key = (plane, for_capture, scene_id);
        let Some(latest) = self.last_adopted.get(&key).copied() else {
            return PendingSceneDeltas::NeedsFullReset;
        };
        if daemon_applied == Some(latest) {
            return PendingSceneDeltas::UpToDate;
        }
        let Some(queue) = self.queues.get(&key) else {
            return PendingSceneDeltas::NeedsFullReset;
        };
        if queue.is_empty() {
            return PendingSceneDeltas::NeedsFullReset;
        }
        if let Some((_, rev)) = daemon_applied.filter(|(epoch, _)| *epoch == latest.0) {
            if let Some(start) = queue.iter().position(|entry| entry.payload.revision > rev) {
                let first = &queue[start];
                if first.payload.is_full_reset || first.prev_revision == Some(rev) {
                    return PendingSceneDeltas::Deltas(queue.iter().skip(start).cloned().collect());
                }
            }
        }
        // Fresh/respawned daemon, one from an earlier epoch, or one behind
        // pruned history: start from the latest full reset still in the queue
        // if one exists, otherwise request a reset.
        if let Some(reset_pos) = queue.iter().rposition(|entry| entry.payload.is_full_reset) {
            return PendingSceneDeltas::Deltas(queue.iter().skip(reset_pos).cloned().collect());
        }
        PendingSceneDeltas::NeedsFullReset
    }

    /// Drops deltas already applied by every running daemon (at or before
    /// `min_applied`). A daemon still in an earlier epoch has applied none of
    /// the current epoch's, so nothing is dropped for it.
    pub(in crate::compositor) fn prune_applied(
        &mut self,
        plane: ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
        min_applied: SceneStreamStamp,
    ) {
        let key = (plane, for_capture, scene_id);
        let Some(&(epoch, _)) = self.last_adopted.get(&key) else {
            return;
        };
        if let Some(queue) = self.queues.get_mut(&key) {
            while queue
                .front()
                .is_some_and(|entry| (epoch, entry.payload.revision) <= min_applied)
            {
                queue.pop_front();
            }
        }
    }

    /// Asks `seeddesk-desktop` for a fresh full-reset visible scene. Answers
    /// `true` only when this newly raised the request, so the caller wakes
    /// an idle desktop once rather than on every refusal while it waits.
    #[must_use]
    pub(in crate::compositor) fn request_visible_reset(&mut self) -> bool {
        !std::mem::replace(&mut self.visible_reset_requested, true)
    }

    /// Asks for a fresh full-reset capture scene; see [`Self::request_visible_reset`].
    #[must_use]
    pub(in crate::compositor) fn request_capture_reset(&mut self) -> bool {
        !std::mem::replace(&mut self.capture_reset_requested, true)
    }

    #[must_use]
    pub(in crate::compositor) fn visible_reset_requested(&self) -> bool {
        self.visible_reset_requested
    }

    #[must_use]
    pub(in crate::compositor) fn capture_reset_requested(&self) -> bool {
        self.capture_reset_requested
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WarmupPurpose {
    /// The host's first daemon: active once warm.
    Start,
    /// The last-known-good binary again, after the active daemon failed.
    Respawn,
    /// A hot-reload candidate, staged beside the active daemon once warm.
    Candidate,
    /// The renderer a committed generation brought, replacing the active
    /// daemon ([`RenderDaemonHost::restart_on`]): active once warm; a failure
    /// gives that renderer up for the device, as a failed first start does.
    Restart,
}

struct WarmupJob {
    purpose: WarmupPurpose,
    binary: PathBuf,
    thread: seeddesk_wait::Thread<WarmupOutcome>,
    /// Retained state that changed while this round ran, which a further
    /// round replays before the daemon takes over.
    journal: BTreeSet<ReplayKey>,
    /// A candidate whose reload was given up: it is stopped once warm.
    abandoned: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct SentFrameSurfaces {
    shell_above_clients: bool,
    surfaces: Vec<CompositedSurfacePlacement>,
    deform_lattices: Vec<SurfaceDeformLattice>,
}

/// Broker-side host managing the active `seeddesk-renderer` daemon, staged
/// hot-reload candidate, 3-slot scanout swapchains, and crash/watchdog fallback.
pub(in crate::compositor) struct RenderDaemonHost {
    config: RenderDaemonConfig,
    /// Shared with a warmup's thread, which launches through it.
    launcher: Arc<Mutex<Box<dyn DaemonLauncher>>>,
    warmup: Option<WarmupJob>,
    /// Called from a warmup's thread once it ends, to wake the loop.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The active daemon failed and has not been replaced yet.
    recovery_wanted: bool,
    /// The render mode is `broker`: no daemon runs or starts here, and the
    /// broker draws every display, until the mode names a daemon again
    /// ([`Self::apply_render_mode`]).
    suspended: bool,
    /// Counts the daemons that took over drawing on this host, so a frame
    /// can tell which one drew it ([`Self::daemon_serial`]).
    daemon_serial: u64,
    /// The restart [`Self::restart_wanted`] names moves the device to
    /// another render mode, not to a generation's renderer.
    restart_for_render_mode: bool,
    /// Why the first daemon could not start, until its owner takes it.
    start_failure: Option<(PathBuf, anyhow::Error)>,
    /// Why the last candidate could not warm up, until the reload takes it.
    candidate_failure: Option<anyhow::Error>,
    /// The staged candidate's reload committed ([`Self::release_staged_candidate`]).
    candidate_released: bool,
    /// The binary of a candidate abandoned before its reload released it: a
    /// release that finds it turns it into [`Self::restart_wanted`], since
    /// that reload committed counting on this device.
    abandoned_candidate: Option<PathBuf>,
    /// Renderer required after a reload committed with an abandoned candidate: served before the
    /// next frame ([`Self::serve_restart`]) and preserved across later reload starts or aborts.
    restart_wanted: Option<PathBuf>,
    /// A restart served while another warmup ran, which warms the moment that
    /// one ends.
    pending_restart: Option<PathBuf>,
    /// Why the renderer a restart moved to could not start, until its owner
    /// takes it ([`Self::take_restart_failure`]), with that renderer.
    restart_failure: Option<(PathBuf, anyhow::Error)>,
    /// A candidate asked for while another warmup ran, which starts warming
    /// the moment that one ends ([`Self::begin_candidate_reload`]).
    pending_candidate: Option<PathBuf>,
    last_known_good_binary: Option<PathBuf>,
    active: Option<DaemonInstance>,
    staged_candidate: Option<DaemonInstance>,
    outputs: BTreeMap<u32, TrackedOutput>,
    source_colors: BTreeMap<u64, SourceColorState>,
    client_buffers: BTreeMap<u64, TrackedClientBuffer>,
    /// Reusable upload memfds per `wl_shm` surface, so a surface committing
    /// frames of one size costs a copy and no memfd creation or mapping.
    client_shm_uploads: BTreeMap<u64, ShmUploadPool>,
    /// Last accepted `(scene_id, revision)` per `(output_id, ScenePlaneKind)` on
    /// the current active daemon; cleared whenever a new daemon takes over.
    submitted_scene_revisions: BTreeMap<(u32, ScenePlaneKind), (u32, u64)>,
    /// Last accepted `(scene_id, revision)` for `capture_retained_scene` per
    /// `output_id` on the current active daemon; cleared on daemon switch.
    submitted_capture_revisions: BTreeMap<u32, (u32, u64)>,
    /// Daemon-wide last applied `(stream epoch, revision)` per `(plane,
    /// for_capture, scene_id)` across all outputs sharing this daemon;
    /// cleared on daemon switch.
    applied_scene_revisions: BTreeMap<(ScenePlaneKind, bool, u32), SceneStreamStamp>,
    /// Logical desktop origin and scale per output, replayed into every
    /// candidate or respawned daemon during warmup.
    output_viewports: BTreeMap<u32, (f32, f32, u16)>,
    /// Desktop raster image IDs the current active daemon holds. Pixels are
    /// not retained here: a daemon switch clears the set and the next raster
    /// sync uploads every still-live image again.
    registered_rasters: BTreeSet<u64>,
    /// Raster IDs refused by the active daemon so they are not re-copied and re-offered every
    /// frame.
    /// Any release (freeing atlas budget) or daemon switch clears the set to let each refused
    /// raster retry once.
    refused_rasters: BTreeSet<u64>,
    /// Refusal keys (`Self::register_client_buffer`) and reasons for client buffers the active
    /// daemon refused; cleared on daemon switch.
    /// Unchanged buffers are not re-offered, and displays showing them fall back to the broker's
    /// renderer (which imports every `zwp_linux_dmabuf_v1` buffer).
    refused_client_buffers: BTreeMap<u64, String>,
    /// Last `(shell_above_clients, surfaces, deform_lattices)` sent per `(output_id, plane)` to
    /// the current active daemon, so an unchanged frame costs no IPC.
    sent_frame_surfaces: BTreeMap<(u32, ScenePlaneKind), SentFrameSurfaces>,
    /// The theme bundle every daemon is asked to draw with, replayed into
    /// every candidate or respawned daemon during warmup.
    active_theme_bundle: Option<TrackedThemeBundle>,
    /// The theme bundle last asked for, which differs from the active one
    /// only while it is quarantined; asking for it again costs nothing.
    requested_theme_bundle: Option<TrackedThemeBundle>,
    /// The bundle staged most recently on the active daemon that has not yet
    /// been followed by a presented frame. A daemon that dies or hangs while
    /// one is set is taken to have died of it.
    unverified_theme: Option<ThemeBundleKey>,
    /// Theme spared once after a content-request failure; a second failure while unsettled
    /// quarantines it.
    spared_theme: Option<ThemeBundleKey>,
    /// Theme withheld during a one-shot Original restart retry; restored unless retry takes over or
    /// another theme is picked.
    withheld_theme: Option<TrackedThemeBundle>,
    /// The restart warming up is the one retry of a restart whose warmup
    /// died after taking the retained bundle.
    restart_retry: bool,
    /// Bundles an active daemon died or hung on before presenting a frame:
    /// never staged again while this broker runs, so a bundle that crashes
    /// the renderer cannot crash every respawned daemon in turn.
    quarantined_themes: BTreeSet<ThemeBundleKey>,
    recent_respawns: VecDeque<Instant>,
    total_failures: u64,
    total_hot_reloads: u64,
    swapchain_generations: u64,
    /// The active daemon's frame wake, behind the one descriptor the event
    /// loop watches ([`Self::frame_wake`]); `None` only when no epoll set
    /// could be created.
    frame_wake: Option<FrameWakeRelay>,
    /// What the active daemon's world module is told. Nothing of it goes to a
    /// staged candidate, whose own world begins once it takes over.
    world: WorldFeed,
    /// Displays whose last frame the active daemon drew.
    drawn_outputs: BTreeSet<u32>,
    /// Displays whose last daemon frame the active daemon holds against its
    /// world, for what it showed, until told otherwise.
    lockdown_outputs: BTreeSet<u32>,
    /// Displays cleared of that since, which the daemon was not told because no world ran that
    /// could be held back.
    stale_outputs: BTreeSet<u32>,
}

impl std::fmt::Debug for RenderDaemonHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderDaemonHost")
            .field("last_known_good_binary", &self.last_known_good_binary)
            .field("active", &self.active)
            .field("staged_candidate", &self.staged_candidate)
            .field("output_count", &self.outputs.len())
            .field("client_buffer_count", &self.client_buffers.len())
            .field("total_failures", &self.total_failures)
            .field("total_hot_reloads", &self.total_hot_reloads)
            .finish()
    }
}

impl RenderDaemonHost {
    #[must_use]
    pub(in crate::compositor) fn new(config: RenderDaemonConfig) -> Self {
        Self::with_launcher(config, Box::new(SubprocessDaemonLauncher))
    }

    #[must_use]
    pub(in crate::compositor) fn with_launcher(
        config: RenderDaemonConfig,
        launcher: Box<dyn DaemonLauncher>,
    ) -> Self {
        Self {
            config,
            launcher: Arc::new(Mutex::new(launcher)),
            warmup: None,
            wake: None,
            recovery_wanted: false,
            suspended: false,
            daemon_serial: 0,
            restart_for_render_mode: false,
            start_failure: None,
            candidate_failure: None,
            candidate_released: false,
            abandoned_candidate: None,
            restart_wanted: None,
            pending_restart: None,
            restart_failure: None,
            pending_candidate: None,
            last_known_good_binary: None,
            active: None,
            staged_candidate: None,
            outputs: BTreeMap::new(),
            source_colors: BTreeMap::new(),
            client_buffers: BTreeMap::new(),
            client_shm_uploads: BTreeMap::new(),
            submitted_scene_revisions: BTreeMap::new(),
            submitted_capture_revisions: BTreeMap::new(),
            applied_scene_revisions: BTreeMap::new(),
            output_viewports: BTreeMap::new(),
            registered_rasters: BTreeSet::new(),
            refused_rasters: BTreeSet::new(),
            refused_client_buffers: BTreeMap::new(),
            sent_frame_surfaces: BTreeMap::new(),
            active_theme_bundle: None,
            requested_theme_bundle: None,
            unverified_theme: None,
            spared_theme: None,
            withheld_theme: None,
            restart_retry: false,
            quarantined_themes: BTreeSet::new(),
            recent_respawns: VecDeque::new(),
            total_failures: 0,
            total_hot_reloads: 0,
            swapchain_generations: 0,
            world: WorldFeed::default(),
            drawn_outputs: BTreeSet::new(),
            lockdown_outputs: BTreeSet::new(),
            stale_outputs: BTreeSet::new(),
            frame_wake: FrameWakeRelay::new()
                .inspect_err(|error| {
                    warn!(
                        event = "render_daemon_frame_wake_unavailable",
                        %error,
                        "no epoll set for render daemon frame wakes; frames missing a pipeline wait for other damage"
                    );
                })
                .ok(),
        }
    }

    /// Readable when the active daemon finishes a deferred pipeline and needs a redraw; FD stays
    /// stable across reloads.
    pub(in crate::compositor) fn frame_wake(&self) -> Option<BorrowedFd<'_>> {
        self.frame_wake.as_ref().map(|relay| relay.epoll.as_fd())
    }

    pub(in crate::compositor) fn take_frame_wake(&mut self) -> bool {
        self.frame_wake.as_mut().is_some_and(FrameWakeRelay::take)
    }

    fn watch_active_frame_wake(&mut self) {
        let wake = self
            .active
            .as_mut()
            .and_then(|active| active.frame_wake.take());
        if let Some(relay) = self.frame_wake.as_mut() {
            relay.watch(wake);
        }
    }

    /// Starts warming the host's first daemon from `binary` off the loop
    /// ([`Self::poll_warmup`] makes it active once warm). While it warms,
    /// [`Self::is_running`] answers `false` and the broker draws every frame.
    pub(in crate::compositor) fn start(&mut self, binary: PathBuf) -> Result<()> {
        ensure!(
            self.warmup.is_none(),
            "a render daemon is already warming up on this device"
        );
        self.start_failure = None;
        self.spawn_warmup(WarmupPurpose::Start, binary, None, None)
    }

    /// Calls `wake` from a warmup's thread each time a warmup round ends, so
    /// the loop runs [`Self::poll_warmup`] without waiting for it.
    pub(in crate::compositor) fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = Some(wake);
    }

    #[must_use]
    pub(in crate::compositor) fn candidate_warming(&self) -> bool {
        self.pending_candidate.is_some()
            || self
                .warmup
                .as_ref()
                .is_some_and(|job| job.purpose == WarmupPurpose::Candidate && !job.abandoned)
    }

    /// Whether the first daemon or a respawn is warming up: a daemon that
    /// will run once warm, though none runs yet.
    #[must_use]
    pub(in crate::compositor) fn daemon_warming(&self) -> bool {
        self.warmup.as_ref().is_some_and(|job| {
            matches!(
                job.purpose,
                WarmupPurpose::Start | WarmupPurpose::Respawn | WarmupPurpose::Restart
            ) && !job.abandoned
        })
    }

    pub(in crate::compositor) fn take_start_failure(&mut self) -> Option<(PathBuf, anyhow::Error)> {
        self.start_failure.take()
    }

    pub(in crate::compositor) fn take_candidate_failure(&mut self) -> Option<anyhow::Error> {
        self.candidate_failure.take()
    }

    /// Polls a finished warmup non-blockingly: replays if state changed mid-round, activates or
    /// stages warm daemons, and retries failed respawns or active daemons within budget and
    /// cooldown.
    /// Returns whether a daemon took over or was given up so the caller redraws.
    pub(in crate::compositor) fn poll_warmup(&mut self) -> bool {
        self.serve_restart();
        let finished = self
            .warmup
            .as_ref()
            .is_some_and(|job| job.thread.is_finished());
        if !finished {
            if self.warmup.is_none()
                && self.active.is_none()
                && self.recovery_wanted
                && self.request_respawn()
            {
                info!(
                    event = "render_daemon_respawn_retried",
                    "the respawn budget allows another attempt; the broker draws every display meanwhile"
                );
            }
            return false;
        }
        let job = self.warmup.take().expect("finished warmup just inspected");
        let WarmupJob {
            purpose,
            binary,
            thread,
            journal,
            abandoned,
        } = job;
        let outcome = thread.join().unwrap_or_else(|_| WarmupOutcome {
            result: Err(anyhow::anyhow!("the render daemon warmup thread panicked")),
            theme_sent: None,
            failed_after_theme: false,
        });
        match outcome.result {
            Ok(instance) if abandoned => {
                instance.drain_and_reap(self.config.drain_timeout);
                self.after_warmup_ended();
                false
            }
            Ok(instance) if !journal.is_empty() => {
                // Something changed while this round ran: replay it before
                // the daemon takes over.
                match self.replay_items(Some(&journal)) {
                    Ok(items) => {
                        if let Err(err) =
                            self.spawn_warmup(purpose, binary.clone(), Some(instance), Some(items))
                        {
                            self.warmup_failed(purpose, &binary, err, None);
                            return true;
                        }
                        false
                    }
                    Err(err) => {
                        instance.kill_and_reap();
                        self.warmup_failed(purpose, &binary, err, None);
                        true
                    }
                }
            }
            Ok(instance) => {
                self.take_over(purpose, binary, instance);
                true
            }
            // A warmup given up on decides nothing: its failure blames no
            // theme and refuses no reload.
            Err(_) if abandoned => {
                self.after_warmup_ended();
                false
            }
            Err(err) => {
                let blamed_theme = if outcome.failed_after_theme {
                    outcome.theme_sent
                } else {
                    None
                };
                self.warmup_failed(purpose, &binary, err, blamed_theme);
                true
            }
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn wait_for_warmup(&mut self) {
        while let Some(job) = self.warmup.as_ref() {
            job.thread
                .wait(&seeddesk_wait::Forever)
                .expect("wait for the render daemon warmup thread");
            self.poll_warmup();
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn wait_for_one_warmup(&mut self) {
        if let Some(job) = self.warmup.as_ref() {
            job.thread
                .wait(&seeddesk_wait::Forever)
                .expect("wait for the render daemon warmup thread");
        }
        self.poll_warmup();
    }

    #[cfg(test)]
    pub(in crate::compositor) fn begin_candidate_reload_and_wait(
        &mut self,
        binary: PathBuf,
    ) -> Result<&DaemonCapabilities> {
        self.begin_candidate_reload(binary)?;
        self.wait_for_warmup();
        if let Some(err) = self.take_candidate_failure() {
            return Err(err);
        }
        self.staged_candidate_capabilities()
            .context("the candidate render daemon was not staged")
    }

    #[cfg(test)]
    pub(in crate::compositor) fn start_and_wait(
        &mut self,
        binary: PathBuf,
    ) -> Result<&DaemonCapabilities> {
        self.start(binary)?;
        self.wait_for_warmup();
        if let Some((_, err)) = self.take_start_failure() {
            return Err(err);
        }
        self.active_capabilities()
            .context("the render daemon did not become active")
    }

    /// Starts one warmup round on its own thread: of `binary`, launched and
    /// greeted, with every piece of retained state (`items: None`), or of
    /// `instance` with just `items`.
    fn spawn_warmup(
        &mut self,
        purpose: WarmupPurpose,
        binary: PathBuf,
        instance: Option<DaemonInstance>,
        items: Option<Vec<ReplayItem>>,
    ) -> Result<()> {
        ensure!(
            !self.suspended,
            "the render mode is broker, so no render daemon starts"
        );
        let items = match items {
            Some(items) => items,
            None => self.replay_items(None)?,
        };
        let request = WarmupRequest {
            launcher: Arc::clone(&self.launcher),
            config: self.config.clone(),
            binary: binary.clone(),
            instance,
            items,
        };
        let thread = warmup::spawn(request, self.wake.clone())
            .context("start the render daemon warmup thread")?;
        self.warmup = Some(WarmupJob {
            purpose,
            binary,
            thread,
            journal: BTreeSet::new(),
            abandoned: false,
        });
        Ok(())
    }

    fn note_changed(&mut self, key: ReplayKey) {
        if let Some(job) = self.warmup.as_mut() {
            job.journal.insert(key);
        }
    }

    /// Owned copies of the retained state a warming daemon must hold: all
    /// of it (`keys: None`), or what `keys` name as it stands now, a key
    /// whose state is gone answered by its release.
    fn replay_items(&self, keys: Option<&BTreeSet<ReplayKey>>) -> Result<Vec<ReplayItem>> {
        let all;
        let keys = match keys {
            Some(keys) => keys,
            None => {
                let mut every = BTreeSet::new();
                every.extend(self.outputs.keys().map(|&id| ReplayKey::Output(id)));
                every.extend(
                    self.output_viewports
                        .keys()
                        .map(|&id| ReplayKey::Viewport(id)),
                );
                every.extend(
                    self.source_colors
                        .keys()
                        .map(|&id| ReplayKey::SourceColor(id)),
                );
                every.extend(
                    self.client_buffers
                        .keys()
                        .map(|&id| ReplayKey::ClientBuffer(id)),
                );
                every.insert(ReplayKey::Theme);
                all = every;
                &all
            }
        };
        let mut items = Vec::with_capacity(keys.len());
        for &key in keys {
            match key {
                ReplayKey::Output(output_id) => {
                    if let Some(output) = self.outputs.get(&output_id) {
                        let (slots, fds) = output.backing.to_wire()?;
                        items.push(ReplayItem::Output(warmup::OutputReplay {
                            output_id,
                            width: output.shape.width,
                            height: output.shape.height,
                            refresh_mhz: output.shape.refresh_mhz,
                            scale_percent: output.shape.scale_percent,
                            slots,
                            fds: warmup::duplicate_fds(&fds)?,
                            color: output.output_color.clone(),
                        }));
                    } else {
                        items.push(ReplayItem::DropOutput(output_id));
                    }
                }
                ReplayKey::OutputColor(output_id) => {
                    if let Some(color) = self
                        .outputs
                        .get(&output_id)
                        .and_then(|output| output.output_color.clone())
                    {
                        items.push(ReplayItem::OutputColor(output_id, color));
                    }
                }
                ReplayKey::Viewport(output_id) => {
                    if let Some(&viewport) = self.output_viewports.get(&output_id) {
                        items.push(ReplayItem::Viewport(output_id, viewport));
                    }
                }
                ReplayKey::SourceColor(id) => items.push(match self.source_colors.get(&id) {
                    Some(color) => ReplayItem::SourceColor(id, color.clone()),
                    None => ReplayItem::DropSourceColor(id),
                }),
                ReplayKey::ClientBuffer(id) => items.push(match self.client_buffers.get(&id) {
                    Some(buffer) => ReplayItem::ClientBuffer(id, buffer.try_clone()?),
                    None => ReplayItem::ReleaseClientBuffer(id),
                }),
                ReplayKey::Theme => {
                    if let Some(theme) = &self.active_theme_bundle {
                        items.push(ReplayItem::Theme(theme.clone()));
                    }
                }
            }
        }
        Ok(items)
    }

    fn take_over(&mut self, purpose: WarmupPurpose, binary: PathBuf, instance: DaemonInstance) {
        match purpose {
            WarmupPurpose::Start | WarmupPurpose::Respawn | WarmupPurpose::Restart => {
                info!(
                    event = match purpose {
                        WarmupPurpose::Respawn => "render_daemon_respawned",
                        WarmupPurpose::Restart => "render_daemon_restarted",
                        _ => "render_daemon_warmed",
                    },
                    attempts_in_window = self.recent_respawns.len(),
                    build_id = %instance.capabilities.build_id,
                    "a warmed render daemon takes over drawing"
                );
                if let Some(old) = self.active.replace(instance) {
                    old.drain_and_reap(self.config.drain_timeout);
                }
                self.daemon_serial += 1;
                self.watch_active_frame_wake();
                self.forget_active_daemon_state();
                self.adopt_refused_replays();
                self.arm_active_theme_unverified();
                self.recovery_wanted = false;
                if matches!(purpose, WarmupPurpose::Start | WarmupPurpose::Restart) {
                    self.last_known_good_binary = Some(binary);
                    self.recent_respawns.clear();
                }
                if purpose == WarmupPurpose::Restart {
                    self.restart_retry = false;
                    // The renderer runs without the bundle it died taking:
                    // the bundle was the cause, and Original stays.
                    if let Some(withheld) = self.withheld_theme.take() {
                        let key = withheld.key();
                        warn!(
                            event = "render_daemon_theme_bundle_quarantined",
                            theme = %key.0,
                            "the new renderer failed taking this theme and runs without it; it draws Original until SeedDesk restarts"
                        );
                        self.quarantined_themes.insert(key);
                    }
                }
            }
            WarmupPurpose::Candidate => {
                info!(
                    event = "render_daemon_candidate_warmed",
                    backend = ?instance.capabilities.backend,
                    transport = ?instance.capabilities.transport,
                    fp16_linear_verified = instance.capabilities.fp16_linear_verified,
                    build_id = %instance.capabilities.build_id,
                    "staged warmed candidate render daemon beside active daemon"
                );
                self.staged_candidate = Some(instance);
            }
        }
        self.after_warmup_ended();
    }

    fn warmup_failed(
        &mut self,
        purpose: WarmupPurpose,
        binary: &Path,
        err: anyhow::Error,
        blamed_theme: Option<ThemeBundleKey>,
    ) {
        match purpose {
            WarmupPurpose::Start => {
                warn!(
                    event = "render_daemon_start_failed",
                    error = %format_args!("{err:#}"),
                    "render daemon startup failed; the broker keeps drawing every display"
                );
                self.start_failure = Some((binary.to_path_buf(), err));
            }
            WarmupPurpose::Respawn => {
                if let Some(key) = blamed_theme {
                    self.unverified_theme = Some(key);
                    self.quarantine_unverified_theme();
                }
                warn!(
                    event = "render_daemon_respawn_failed",
                    attempts_in_window = self.recent_respawns.len(),
                    error = %format_args!("{err:#}"),
                    "render daemon respawn failed; the broker keeps drawing every display"
                );
                self.recovery_wanted = true;
            }
            WarmupPurpose::Candidate => {
                warn!(
                    event = "render_daemon_candidate_warmup_failed",
                    error = %format_args!("{err:#}"),
                    "candidate render daemon failed warmup; keeping the active daemon"
                );
                self.candidate_failure = Some(err);
            }
            WarmupPurpose::Restart => {
                if !self.restart_retry && self.withhold_blamed_theme(blamed_theme.as_ref()) {
                    warn!(
                        event = "render_daemon_restart_retried_without_theme",
                        error = %format_args!("{err:#}"),
                        "the new renderer failed after taking the theme; it is started once more with Original"
                    );
                    self.restart_retry = true;
                    if let Err(err) =
                        self.spawn_warmup(WarmupPurpose::Restart, binary.to_path_buf(), None, None)
                    {
                        self.restart_failed(binary.to_path_buf(), err);
                    }
                } else {
                    // Gives up the renderer permanently for this device (like a failed first
                    // start).
                    // A retry's withheld bundle is restored (`Self::stop_old_renderer`) because the
                    // renderer failed without it, so it is not blamed.
                    self.restart_failed(binary.to_path_buf(), err);
                }
            }
        }
        self.after_warmup_ended();
    }

    /// Withholds the blamed bundle so the restart's one retry runs with Original instead.
    /// Returns `true` only when `blamed` is `Some` and still matches the retained theme.
    fn withhold_blamed_theme(&mut self, blamed: Option<&ThemeBundleKey>) -> bool {
        let Some(blamed) = blamed else {
            return false;
        };
        if !self
            .active_theme_bundle
            .as_ref()
            .is_some_and(|retained| &retained.key() == blamed)
        {
            return false;
        }
        self.withheld_theme = self
            .active_theme_bundle
            .replace(TrackedThemeBundle::original());
        self.note_changed(ReplayKey::Theme);
        true
    }

    fn end_restart_retry(&mut self) {
        self.restart_retry = false;
        if let Some(withheld) = self.withheld_theme.take() {
            self.active_theme_bundle = Some(withheld);
            self.note_changed(ReplayKey::Theme);
        }
    }

    /// With no warmup running, a candidate asked for meanwhile starts
    /// warming; otherwise a daemon that failed meanwhile is replaced (and is
    /// once the candidate's warmup ends, too).
    fn after_warmup_ended(&mut self) {
        if self.warmup.is_some() {
            return;
        }
        // The committed generation's renderer comes before a later reload's
        // candidate.
        if let Some(binary) = self.pending_restart.take() {
            self.spawn_restart(binary);
            return;
        }
        if let Some(binary) = self.pending_candidate.take() {
            if let Err(err) =
                self.spawn_warmup(WarmupPurpose::Candidate, binary.clone(), None, None)
            {
                self.warmup_failed(WarmupPurpose::Candidate, &binary, err, None);
            }
            return;
        }
        if self.active.is_none() && self.recovery_wanted {
            let _ = self.request_respawn();
        }
    }

    /// The client buffers the new active daemon refused while warming up
    /// are forgotten and their refusals remembered, as if it had refused
    /// them on a frame.
    fn adopt_refused_replays(&mut self) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        for refused in std::mem::take(&mut active.refused_replays) {
            self.client_buffers.remove(&refused.buffer_id);
            self.refused_client_buffers
                .insert(refused.refusal_key, refused.reason);
        }
    }

    #[must_use]
    pub(in crate::compositor) fn active_capabilities(&self) -> Option<&DaemonCapabilities> {
        self.active.as_ref().map(|d| &d.capabilities)
    }

    /// Which daemon draws now: a number that changes whenever another
    /// daemon takes over, by a start, respawn, restart or hot reload. Each
    /// daemon's frame damage counts from its own previous frame.
    #[must_use]
    pub(in crate::compositor) fn daemon_serial(&self) -> u64 {
        self.daemon_serial
    }

    #[must_use]
    pub(in crate::compositor) fn is_running(&self) -> bool {
        self.active.is_some()
    }

    #[must_use]
    pub(in crate::compositor) fn supports_frame_particles(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.protocol_minor >= RENDERER_FRAME_PARTICLES_MINOR)
    }

    #[must_use]
    pub(in crate::compositor) fn supports_custom_particle_sprites(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.protocol_minor >= RENDERER_CUSTOM_PARTICLES_MINOR)
    }

    /// Whether the daemon draws the desktop's background layer alone
    /// ([`FrameSubmitRequest::background_only`]).
    #[must_use]
    pub(in crate::compositor) fn supports_background_only(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.protocol_minor >= RENDERER_BACKGROUND_ONLY_MINOR)
    }

    /// Whether the daemon renders per-surface deformation lattices and window effects directly
    /// (`CompositedSurfacePlacement::deform` / `effect`).
    #[must_use]
    pub(in crate::compositor) fn supports_surface_effects(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.protocol_minor >= RENDERER_SURFACE_EFFECTS_MINOR)
    }

    /// Whether the daemon draws a deformation and a window effect together on one surface. An
    /// earlier one refuses a placement carrying both, so the broker draws such a window itself.
    #[must_use]
    pub(in crate::compositor) fn supports_combined_surface_effects(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.protocol_minor >= RENDERER_COMBINED_SURFACE_EFFECTS_MINOR)
    }

    /// Whether the daemon draws a window's chrome with the window, moved, faded or bent
    /// (`CompositedSurfacePlacement::chrome`). Enabled for any daemon supporting
    /// [`RENDERER_WINDOW_CHROME_MINOR`], whether or not the active theme runs a world module,
    /// so non-world themes with window transitions and `effect_material` keep SSD windows on
    /// the daemon instead of falling back to `ShellArtPresented`.
    #[must_use]
    pub(in crate::compositor) fn moves_window_chrome(&self) -> bool {
        self.active_protocol_minor()
            .is_some_and(|minor| minor >= RENDERER_WINDOW_CHROME_MINOR)
    }

    /// Whether the daemon applies `SurfaceWindowChrome::{clip, opacity}` for native morph-crop
    /// transitions regardless of whether the active theme runs a world module.
    #[must_use]
    pub(in crate::compositor) fn clips_window_chrome(&self) -> bool {
        self.active_protocol_minor()
            .is_some_and(|minor| minor >= RENDERER_MORPH_CHROME_MINOR)
    }

    /// Whether the daemon runs a window effect over the whole window it is told of
    /// (`SurfaceWindowEffect::frame`): the surface with its carried chrome composited into the
    /// shader's window, that chrome drawn nowhere else.
    #[must_use]
    pub(in crate::compositor) fn effects_whole_windows(&self) -> bool {
        self.active_protocol_minor()
            .is_some_and(|minor| minor >= RENDERER_WHOLE_WINDOW_EFFECT_MINOR)
    }

    /// Effective maximum serialized JSON payload bytes the active daemon socket accepts for one
    /// `SetFrameSurfaces` datagram (`<= MAX_RENDERER_MESSAGE_BYTES` and `<= SO_SNDBUF` headroom).
    #[must_use]
    pub(in crate::compositor) fn max_frame_surfaces_payload_bytes(&self) -> usize {
        self.active
            .as_ref()
            .map_or(MAX_RENDERER_MESSAGE_BYTES, |active| {
                active.max_payload_bytes()
            })
    }

    /// Whether the active daemon runs a theme's world module, as its last frame said. Nothing about
    /// the session is gathered or sent for one while this is `false`.
    #[must_use]
    pub(in crate::compositor) fn runs_world(&self) -> bool {
        self.world.active() && self.active.is_some()
    }

    /// The world module's input, for the events that arrive between frames.
    pub(in crate::compositor) fn world_mut(&mut self) -> &mut WorldFeed {
        &mut self.world
    }

    /// Whether `output_id` shows, or is about to show, a frame the active daemon drew.
    #[must_use]
    pub(in crate::compositor) fn drew_output(&self, output_id: u32) -> bool {
        self.drawn_outputs.contains(&output_id)
    }

    /// Tells the world module how the session stands, ahead of the `SubmitFrame` that steps it.
    /// Sends nothing without a world module, nor when it knows all of it already. Answers whether
    /// one more frame is owed.
    pub(in crate::compositor) fn send_world_step(&mut self, facts: &WorldFacts) -> Result<bool> {
        if !self.runs_world() {
            return Ok(false);
        }
        if !facts.withheld && !facts.pointer_withheld {
            for output_id in std::mem::take(&mut self.stale_outputs) {
                self.send_to_active(&RendererMessage::ClearOutputLockdown { output_id })?;
            }
        }
        let (message, owes) = self.world.step(facts);
        let Some(mut message) = message else {
            return Ok(owes);
        };
        if self
            .active_protocol_minor()
            .is_some_and(|minor| minor < RENDERER_WINDOW_CHROME_MINOR)
        {
            if let RendererMessage::WorldStepInput {
                lattice_requests, ..
            } = &mut message
            {
                for request in lattice_requests {
                    request.toward = None;
                }
            }
        }
        // A daemon before chrome slots could neither confine a control's changing to themes
        // granted linking controls nor draw a slot: it is told of neither.
        if self
            .active_protocol_minor()
            .is_none_or(|minor| minor < RENDERER_CHROME_SLOTS_MINOR)
        {
            if let RendererMessage::WorldStepInput {
                events,
                chrome_slots,
                allow_link_controls,
                allow_window_title_slots,
                ..
            } = &mut message
            {
                events.retain(|event| !matches!(event, WireWorldEvent::ControlStateChanged { .. }));
                chrome_slots.clear();
                *allow_link_controls = false;
                *allow_window_title_slots = false;
            }
        }
        message.validate()?;
        let max_payload = self.max_frame_surfaces_payload_bytes();
        let fitted = self.world.fit(message, |message| {
            renderer_message_fits_limit(message, max_payload)
        })?;
        let Some(message) = fitted else {
            // What withholds is short and always fits, so the daemon keeps no
            // permission it should have lost.
            warn!(
                event = "render_daemon_world_step_dropped",
                max_payload, "a theme's world was not told of one frame's input, too long to send"
            );
            return Ok(owes);
        };
        self.send_to_active(&message)?;
        Ok(owes)
    }

    /// `output_id` is drawn without the daemon from now on: by direct scanout or by the broker's
    /// own renderer. The daemon keeps holding the world back for what its last frame there showed,
    /// until that is known to be gone: only a display that is `unprotected`, showing nothing any
    /// protection may apply to, has its lockdown cleared. The swapchain stays for its return.
    /// Answers whether the world on the other displays was told and they owe a frame.
    pub(in crate::compositor) fn output_left_daemon(
        &mut self,
        output_id: u32,
        unprotected: bool,
    ) -> bool {
        self.world.output_gone(output_id);
        if self.drawn_outputs.remove(&output_id) {
            self.world.withhold_pointer();
        }
        if !unprotected || !self.lockdown_outputs.remove(&output_id) {
            return false;
        }
        if !self.runs_world() {
            self.stale_outputs.insert(output_id);
            return false;
        }
        self.send_to_active(&RendererMessage::ClearOutputLockdown { output_id })
            .is_ok()
    }

    #[must_use]
    pub(in crate::compositor) fn active_protocol_minor(&self) -> Option<u16> {
        self.active.as_ref().map(|active| active.protocol_minor)
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn has_staged_candidate(&self) -> bool {
        self.staged_candidate.is_some()
    }

    /// Ends the active daemon as a crash would: the host finds out on the
    /// next message it sends it.
    #[cfg(test)]
    pub(in crate::compositor) fn crash_active(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.conn.lifecycle.kill_and_reap();
        }
    }

    /// Ends the staged candidate's daemon as a crash would: the host finds
    /// out on the next change it sends it.
    #[cfg(test)]
    pub(in crate::compositor) fn crash_staged_candidate(&mut self) {
        if let Some(candidate) = self.staged_candidate.as_mut() {
            candidate.conn.lifecycle.kill_and_reap();
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn retained_output_color(
        &self,
        output_id: u32,
    ) -> Option<&OutputColorState> {
        self.outputs.get(&output_id)?.output_color.as_ref()
    }

    #[cfg(test)]
    pub(in crate::compositor) fn retained_source_color(
        &self,
        description_id: u64,
    ) -> Option<&SourceColorState> {
        self.source_colors.get(&description_id)
    }

    /// The reload that warmed the staged candidate committed: it takes over
    /// on the next vblank ([`Self::candidate_due`]). A candidate warms up
    /// while the reload is still being prepared, and must not swap in on a
    /// vblank before then.
    pub(in crate::compositor) fn release_staged_candidate(&mut self) {
        self.candidate_released = self.staged_candidate.is_some();
        // Abandoned after the reload staged it: the reload committed anyway,
        // so this device moves to its renderer before the next frame.
        if !self.candidate_released {
            if let Some(binary) = self.abandoned_candidate.take() {
                self.candidate_failure = None;
                self.restart_wanted = Some(binary);
            }
        }
    }

    #[must_use]
    pub(in crate::compositor) fn candidate_due(&self) -> bool {
        self.candidate_released && self.staged_candidate.is_some()
    }

    #[must_use]
    pub(in crate::compositor) fn total_failures(&self) -> u64 {
        self.total_failures
    }

    #[must_use]
    pub(in crate::compositor) fn total_hot_reloads(&self) -> u64 {
        self.total_hot_reloads
    }

    #[must_use]
    pub(in crate::compositor) fn output_swapchain(
        &self,
        output_id: u32,
    ) -> Option<&SwapchainBacking> {
        self.outputs.get(&output_id).map(|o| &o.backing)
    }

    #[must_use]
    pub(in crate::compositor) fn output_matches(
        &self,
        output_id: u32,
        shape: &OutputShape,
    ) -> bool {
        self.outputs
            .get(&output_id)
            .is_some_and(|output| output.shape == *shape)
    }

    #[must_use]
    pub(in crate::compositor) fn output_color_state(
        &self,
        output_id: u32,
    ) -> Option<&OutputColorState> {
        self.outputs
            .get(&output_id)
            .and_then(|o| o.output_color.as_ref())
    }

    #[must_use]
    pub(in crate::compositor) fn source_color_ids(&self) -> Vec<u64> {
        self.source_colors.keys().copied().collect()
    }

    #[must_use]
    pub(in crate::compositor) fn client_buffer_ids(&self) -> Vec<u64> {
        self.client_buffers.keys().copied().collect()
    }

    /// Returns the opaque `SceneDeltaBatch` bytes to forward for `(output_id, plane)`:
    /// empty (`RingSlice::EMPTY`) when the current active daemon already accepted
    /// `(payload.scene_id, payload.revision)`, or `&payload.delta_bytes` otherwise.
    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn delta_bytes_for_frame<'a>(
        &self,
        output_id: u32,
        plane: ScenePlaneKind,
        payload: &'a crate::desktop_protocol::RetainedScenePayload,
    ) -> &'a [u8] {
        let key = (output_id, plane);
        let target = (payload.scene_id, payload.revision);
        if self.submitted_scene_revisions.get(&key) == Some(&target) {
            &[]
        } else {
            &payload.delta_bytes
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn record_submitted_scene_revision(
        &mut self,
        output_id: u32,
        plane: ScenePlaneKind,
        scene_id: u32,
        revision: u64,
    ) {
        self.submitted_scene_revisions
            .insert((output_id, plane), (scene_id, revision));
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn delta_bytes_for_capture<'a>(
        &self,
        output_id: u32,
        payload: &'a crate::desktop_protocol::RetainedScenePayload,
    ) -> &'a [u8] {
        let target = (payload.scene_id, payload.revision);
        if self.submitted_capture_revisions.get(&output_id) == Some(&target) {
            &[]
        } else {
            &payload.delta_bytes
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn record_submitted_capture_revision(
        &mut self,
        output_id: u32,
        scene_id: u32,
        revision: u64,
    ) {
        self.submitted_capture_revisions
            .insert(output_id, (scene_id, revision));
    }

    /// Registers or reconfigures a 3-slot output swapchain, pushing it to the
    /// active daemon (and staged candidate if present) and retaining it for
    /// automatic replay on future hot reloads or respawns.
    pub(in crate::compositor) fn configure_output_swapchain(
        &mut self,
        output_id: u32,
        shape: OutputShape,
        backing: SwapchainBacking,
    ) -> Result<()> {
        ensure!(
            shape.width > 0
                && shape.height > 0
                && shape.scale_percent >= 1
                && backing.slot_count() > 0,
            "invalid output swapchain configuration for output {output_id}"
        );
        self.note_changed(ReplayKey::Output(output_id));
        let preserved_color = self
            .outputs
            .get(&output_id)
            .and_then(|prev| prev.output_color.clone());
        let output = TrackedOutput {
            shape,
            backing,
            next_slot: 0,
            output_color: preserved_color,
            displayed_slot: None,
            pending_slot: None,
            background_slot: None,
            retired: None,
            generation: {
                self.swapchain_generations = self.swapchain_generations.wrapping_add(1);
                self.swapchain_generations
            },
        };

        let request_watchdog = self.config.request_watchdog;
        let frame_watchdog = self.config.frame_watchdog;
        if let Some(active) = self.active.as_mut() {
            match send_configure_tracked_output(active, output_id, &output, request_watchdog) {
                Ok(ConfigureOutputOutcome::Accepted) => {}
                Ok(ConfigureOutputOutcome::Refused(reason)) => {
                    bail!("render daemon rejected swapchain for output {output_id}: {reason}");
                }
                Err(err) => {
                    self.fail_active_daemon_and_respawn();
                    return Err(err);
                }
            }
        }
        if let Some(color) = &output.output_color {
            self.send_color_to_active(|active, watchdog| {
                send_output_color(active, output_id, color, watchdog)
            })?;
        }
        self.fan_out_to_candidate(
            format_args!("the swapchain of output {output_id}"),
            |candidate| {
                if let ConfigureOutputOutcome::Refused(reason) =
                    send_configure_tracked_output(candidate, output_id, &output, request_watchdog)?
                {
                    bail!("it refused the swapchain: {reason}");
                }
                if let Some(color) = &output.output_color {
                    send_output_color(candidate, output_id, color, frame_watchdog)
                        .map_err(ColorSendError::into_anyhow)?;
                }
                Ok(())
            },
        );
        let mut output = output;
        if let Some(mut previous) = self.outputs.remove(&output_id) {
            // Keep `previous.backing` in `retired` until replaced on glass if a slot may still be
            // displayed or queued.
            // If replaced before showing anything, carry forward `previous.retired` so the earlier
            // framebuffer still on glass stays alive.
            if previous.displayed_slot.is_some() || previous.pending_slot.is_some() {
                output.retired = Some(previous.backing);
            } else {
                output.retired = previous.retired.take();
            }
        }
        self.outputs.insert(output_id, output);
        Ok(())
    }

    pub(in crate::compositor) fn attach_output_framebuffers(
        &mut self,
        output_id: u32,
        drm: &DrmDeviceFd,
        same_device: bool,
    ) -> Result<()> {
        let output = self
            .outputs
            .get_mut(&output_id)
            .with_context(|| format!("output {output_id} has no render daemon swapchain"))?;
        output.backing.attach_framebuffers(drm, same_device)
    }

    #[must_use]
    pub(in crate::compositor) fn output_uses_dmabuf_framebuffers(&self, output_id: u32) -> bool {
        self.outputs
            .get(&output_id)
            .is_some_and(|output| output.backing.has_framebuffers())
    }

    /// The KMS framebuffer of one swapchain slot, which an atomic commit scans
    /// out once [`FrameOutcome::Presented`] names the slot.
    pub(in crate::compositor) fn swapchain_slot_framebuffer(
        &self,
        output_id: u32,
        slot: u32,
    ) -> Result<framebuffer::Handle> {
        let output = self
            .outputs
            .get(&output_id)
            .with_context(|| format!("output {output_id} has no render daemon swapchain"))?;
        let SwapchainBacking::DmaBuf { slots, .. } = &output.backing else {
            bail!("output {output_id} swapchain uses MemfdShm, which KMS cannot scan out");
        };
        let backing = slots
            .get(slot as usize)
            .with_context(|| format!("output {output_id} has no swapchain slot {slot}"))?;
        backing
            .framebuffer
            .as_ref()
            .map(|fb| *fb.as_ref())
            .with_context(|| format!("output {output_id} slot {slot} has no KMS framebuffer"))
    }

    /// Records that `slot` was queued in an atomic commit for `output_id`, so
    /// it is not rendered into before its flip completes and is replaced.
    pub(in crate::compositor) fn mark_slot_queued(&mut self, output_id: u32, slot: u32) {
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.pending_slot = Some(slot);
        }
    }

    /// Records that the flip showing `slot` completed: it becomes the
    /// displayed slot, unpinning the one it replaced, and a replaced
    /// swapchain's framebuffers are released now nothing shows them.
    pub(in crate::compositor) fn mark_slot_displayed(&mut self, output_id: u32, slot: u32) {
        if let Some(output) = self.outputs.get_mut(&output_id) {
            if output.pending_slot == Some(slot) {
                output.pending_slot = None;
            }
            output.displayed_slot = Some(slot);
            output.retired = None;
        }
    }

    /// Hands `output_id` back to the broker's renderer by clearing `pending_slot` while keeping
    /// `displayed_slot` and retired FBs pinned.
    /// Removing an actively scanned-out FB would blank the display until the broker's replacing
    /// flip completes (`Self::clear_scanout_slots`).
    pub(in crate::compositor) fn begin_leaving_scanout(&mut self, output_id: u32) {
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.pending_slot = None;
        }
    }

    /// Forgets which slots KMS holds for `output_id` and releases a replaced
    /// swapchain's framebuffers, once nothing scans them out: the broker's
    /// replacing flip completed, the VT was released, or the display is gone.
    pub(in crate::compositor) fn clear_scanout_slots(&mut self, output_id: u32) {
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.displayed_slot = None;
            output.pending_slot = None;
            output.retired = None;
        }
    }

    /// Drops all swapchains (including retired) and per-output caches for an unplugged or disabled
    /// `output_id`.
    /// Releases buffers immediately instead of waiting for daemon replacement, and prevents
    /// respawns from reconfiguring it.
    ///
    /// Every daemon that could hold the display is told to let go of it, so none keeps its buffers,
    /// nor its lock screen against the world on the displays that remain.
    pub(in crate::compositor) fn remove_output_swapchain(&mut self, output_id: u32) {
        let known = self.outputs.remove(&output_id).is_some();
        self.drawn_outputs.remove(&output_id);
        self.lockdown_outputs.remove(&output_id);
        self.stale_outputs.remove(&output_id);
        if known {
            self.note_changed(ReplayKey::Output(output_id));
            let message = RendererMessage::DropOutput { output_id };
            if self
                .active_protocol_minor()
                .is_some_and(|minor| minor >= RENDERER_WORLD_VM_MINOR)
            {
                // A daemon that cannot take it is replaced, and its successor
                // never hears of the display.
                let _ = self.send_to_active(&message);
            }
            self.fan_out_to_candidate(
                format_args!("the removal of output {output_id}"),
                |candidate| {
                    if candidate.protocol_minor < RENDERER_WORLD_VM_MINOR {
                        return Ok(());
                    }
                    candidate.send_one_way(&message)
                },
            );
        }
        self.world.output_gone(output_id);
        self.output_viewports.remove(&output_id);
        self.submitted_capture_revisions.remove(&output_id);
        self.submitted_scene_revisions
            .retain(|(output, _), _| *output != output_id);
        self.sent_frame_surfaces
            .retain(|(output, _), _| *output != output_id);
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn holds_retired_swapchain(&self, output_id: u32) -> bool {
        self.outputs
            .get(&output_id)
            .is_some_and(|output| output.retired.is_some())
    }

    #[must_use]
    pub(in crate::compositor) fn swapchain_generation(&self, output_id: u32) -> Option<u64> {
        self.outputs.get(&output_id).map(|output| output.generation)
    }

    #[must_use]
    pub(in crate::compositor) fn displayed_slot(&self, output_id: u32) -> Option<u32> {
        self.outputs
            .get(&output_id)
            .and_then(|output| output.displayed_slot)
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn scanout_slots(
        &self,
        output_id: u32,
    ) -> (Option<u32>, Option<u32>) {
        self.outputs.get(&output_id).map_or((None, None), |output| {
            (output.displayed_slot, output.pending_slot)
        })
    }

    fn forget_active_daemon_state(&mut self) {
        self.submitted_scene_revisions.clear();
        self.submitted_capture_revisions.clear();
        self.applied_scene_revisions.clear();
        self.registered_rasters.clear();
        self.refused_rasters.clear();
        self.refused_client_buffers.clear();
        self.sent_frame_surfaces.clear();
        self.world.daemon_replaced();
        self.drawn_outputs.clear();
        self.lockdown_outputs.clear();
        self.stale_outputs.clear();
        // The daemon that goes may still be read from by its last frames, and
        // its successor cannot say so: their memory is never written again.
        self.client_shm_uploads.clear();
    }

    #[must_use]
    pub(in crate::compositor) fn applied_scene_revision(
        &self,
        plane: ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
    ) -> Option<SceneStreamStamp> {
        self.applied_scene_revisions
            .get(&(plane, for_capture, scene_id))
            .copied()
    }

    pub(in crate::compositor) fn record_applied_scene_revision(
        &mut self,
        plane: ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
        applied: SceneStreamStamp,
    ) {
        self.applied_scene_revisions
            .insert((plane, for_capture, scene_id), applied);
    }

    /// Clears the tracked applied revision after a rejection so the broker
    /// requires a fresh `is_full_reset` batch.
    pub(in crate::compositor) fn clear_applied_scene_revision(
        &mut self,
        plane: ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
    ) {
        self.applied_scene_revisions
            .remove(&(plane, for_capture, scene_id));
    }

    /// Returns `true` if the active daemon has read all `SceneRing` slices so the writer rewinds to
    /// the start for this submission.
    /// Unread slices (e.g. a fire-and-forget color table sent since the last answer) keep their
    /// bytes and later slices wrap around them.
    pub(in crate::compositor) fn reset_ring_cursor(&mut self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| !active.ring.has_unread())
    }

    fn fail_active_daemon_and_respawn(&mut self) {
        self.total_failures = self.total_failures.saturating_add(1);
        let content_failure = self
            .active
            .as_ref()
            .is_some_and(|active| active.content_request_in_flight);
        if let Some(dead) = self.active.take() {
            dead.kill_and_reap();
        }
        if content_failure {
            self.keep_unverified_theme_after_content_failure();
        } else {
            self.quarantine_unverified_theme();
        }
        self.recovery_wanted = true;
        let _ = self.request_respawn();
    }

    /// Spares an unsettled theme once when the daemon dies on another content request
    /// (`content_request_in_flight`), replaying it on respawn. A second death while unsettled
    /// quarantines it, since the daemon still does part of a theme's work itself.
    fn keep_unverified_theme_after_content_failure(&mut self) {
        if self.unverified_theme.is_some() && self.spared_theme == self.unverified_theme {
            self.quarantine_unverified_theme();
            return;
        }
        if let Some(key) = self.unverified_theme.take() {
            self.spared_theme = Some(key.clone());
            info!(
                event = "render_daemon_theme_bundle_not_blamed",
                theme = %key.0,
                "the render daemon failed on a client's or the desktop's content; the theme it had not yet drawn is tried again"
            );
        }
    }

    /// Marks the currently retained non-`Clear` theme bundle as unverified on the
    /// active daemon until `FrameReady` reports `theme_settled: true` on a drawn
    /// `Normal` frame.
    fn arm_active_theme_unverified(&mut self) {
        self.unverified_theme = self
            .active_theme_bundle
            .as_ref()
            .zip(self.active.as_ref())
            .and_then(|(theme, active)| theme.key_for(active.protocol_minor));
    }

    /// Quarantines an unsettled theme when the active daemon dies or hangs so the respawn warms up
    /// with Original instead of replaying it into a crash loop.
    fn quarantine_unverified_theme(&mut self) {
        self.spared_theme = None;
        let Some(key) = self.unverified_theme.take() else {
            return;
        };
        warn!(
            event = "render_daemon_theme_bundle_quarantined",
            theme = %key.0,
            "the render daemon failed right after taking this theme; it draws Original until SeedDesk restarts"
        );
        if self
            .active_theme_bundle
            .as_ref()
            .is_some_and(|active| active.theme_name == key.0 && active.bundle_dir == key.1)
        {
            self.active_theme_bundle = Some(TrackedThemeBundle::original());
            self.note_changed(ReplayKey::Theme);
        }
        self.quarantined_themes.insert(key);
    }

    /// Synchronizes with the active daemon via a bounded `Ping`/`Pong` round trip
    /// so every earlier fire-and-forget `SceneRing` slice (such as an output color
    /// LUT) is known to be consumed and the whole ring is free again.
    fn sync_and_rewind_ring(&mut self) -> Result<bool> {
        let watchdog = self.config.frame_watchdog;
        let sync_result = match self.active.as_mut() {
            Some(active) => active.sync_ring(watchdog),
            None => Err(anyhow::anyhow!("no active render daemon")),
        };
        match sync_result {
            Ok(()) => Ok(true),
            Err(err) => {
                warn!(
                    event = "render_daemon_ring_sync_failed",
                    error = %format_args!("{err:#}"),
                    "render daemon failed during SceneRing rewind Ping; tearing down and respawning"
                );
                self.fail_active_daemon_and_respawn();
                Ok(false)
            }
        }
    }

    /// Pipelines scene deltas via fire-and-forget `ApplySceneDelta` (0 extra round trips); returns
    /// `Ok(false)` so the caller requests `is_full_reset` rather than overwriting unread slices,
    /// performing one bounded `Ping`/`Pong` sync first if prior fire-and-forget writes (e.g. color
    /// LUTs) block rewind to avoid livelock.
    pub(in crate::compositor) fn apply_scene_deltas(
        &mut self,
        plane: ScenePlaneKind,
        for_capture: bool,
        deltas: &[QueuedRetainedDelta],
    ) -> Result<bool> {
        if deltas.is_empty() {
            return Ok(true);
        }
        let lens = || deltas.iter().map(|delta| delta.payload.delta_bytes.len());
        let Some((fits, fits_once_read)) = self.active.as_ref().map(|active| {
            (
                active.ring.fits_all(lens()),
                RingWriter::new(active.ring.capacity).fits_all(lens()),
            )
        }) else {
            return Ok(false);
        };
        if !fits {
            // Prior unread slices (e.g. a color table sent since the last answer) may block rewind,
            // so wait via `Ping`/`Pong` sync only if freeing the whole ring would fit the burst;
            // larger bursts are refused without waiting.
            if !fits_once_read || !self.sync_and_rewind_ring()? {
                return Ok(false);
            }
        }
        let Some(active) = self.active.as_mut() else {
            return Ok(false);
        };
        if !active.ring.fits_all(lens()) {
            return Ok(false);
        }
        for delta in deltas {
            let ring_slice = active
                .try_write_ring_bytes(&delta.payload.delta_bytes)
                .context("SceneRing burst no longer fits after the fit check")?;
            let msg = RendererMessage::ApplySceneDelta {
                plane,
                for_capture,
                ring_slice,
                expected_prev_sequence: if delta.payload.is_full_reset {
                    None
                } else {
                    delta.prev_revision
                },
            };
            if let Err(err) = active.send_one_way(&msg) {
                warn!(
                    event = "render_daemon_apply_delta_send_failed",
                    error = %format_args!("{err:#}"),
                    "render daemon socket failed during ApplySceneDelta; tearing down and respawning"
                );
                self.fail_active_daemon_and_respawn();
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Sets `output_id`'s logical desktop origin and scale on the active daemon
    /// (and a staged candidate), retained for warmup replay. Unchanged values
    /// cost no IPC.
    pub(in crate::compositor) fn set_output_viewport(
        &mut self,
        output_id: u32,
        origin_x: f32,
        origin_y: f32,
        scale_percent: u16,
    ) -> Result<()> {
        let viewport = (origin_x, origin_y, scale_percent);
        if self.output_viewports.get(&output_id) == Some(&viewport) {
            return Ok(());
        }
        let message = RendererMessage::SetOutputViewport {
            output_id,
            origin_x,
            origin_y,
            scale_percent,
        };
        // Validate before caching so a refused value is never replayed.
        message.validate()?;
        self.note_changed(ReplayKey::Viewport(output_id));
        if let Some(active) = self.active.as_mut() {
            if let Err(err) = active.send_one_way(&message) {
                self.fail_active_daemon_and_respawn();
                return Err(err);
            }
        }
        self.fan_out_to_candidate(
            format_args!("the viewport of output {output_id}"),
            |candidate| candidate.send_one_way(&message),
        );
        self.output_viewports.insert(output_id, viewport);
        Ok(())
    }

    /// Stages `theme_name` off the drawing thread for vblank swap (or clears on
    /// `ThemeBundleTrustMode::Clear`), retaining for warmup replay and eliding unchanged or refused
    /// messages; unreachable active daemons are replaced, and quarantined bundles fall back to
    /// Original.
    pub(in crate::compositor) fn stage_theme_bundle(
        &mut self,
        theme_name: &str,
        bundle_dir: Option<&str>,
        trust_mode: ThemeBundleTrustMode,
    ) -> Result<()> {
        if self
            .requested_theme_bundle
            .as_ref()
            .is_some_and(|requested| requested.is(theme_name, bundle_dir, trust_mode))
        {
            return Ok(());
        }
        let requested = TrackedThemeBundle {
            theme_name: theme_name.to_owned(),
            bundle_dir: bundle_dir.map(str::to_owned),
            trust_mode,
        };
        requested.message_for(RENDERER_PROTOCOL_MINOR).validate()?;
        let next = if trust_mode != ThemeBundleTrustMode::Clear
            && self.quarantined_themes.contains(&requested.key())
        {
            warn!(
                event = "render_daemon_theme_bundle_refused_quarantined",
                theme = %requested.theme_name,
                "this theme made the render daemon fail before; Original is drawn instead"
            );
            TrackedThemeBundle::original()
        } else {
            requested.clone()
        };
        self.requested_theme_bundle = Some(requested);
        // Another pick ends what a restart's retry would do with the bundle
        // withheld from it: nothing puts it back or quarantines it, and the
        // pick stays retained however the retry ends.
        self.withheld_theme = None;
        if self.active_theme_bundle.as_ref() == Some(&next) {
            return Ok(());
        }
        // Another bundle is staged: a death spared for the previous one
        // says nothing about it.
        self.spared_theme = None;
        // Retained before sending, so a daemon respawned for a failed send
        // warms up with it.
        self.active_theme_bundle = Some(next.clone());
        self.world.theme_staged();
        self.note_changed(ReplayKey::Theme);
        let sent = if let Some(active) = self.active.as_mut() {
            // Validated with the request; Original always is valid.
            let message = next.message_for(active.protocol_minor);
            let sent = active.send_one_way(&message);
            if sent.is_err() {
                self.fail_active_daemon_and_respawn();
            } else {
                // The active daemon has received the bundle (or Clear) and has
                // not yet reported `theme_settled: true` on a drawn `Normal`
                // frame.
                self.unverified_theme = next.key_for(active.protocol_minor);
            }
            sent
        } else {
            self.unverified_theme = None;
            Ok(())
        };
        // The bundle is retained whatever the active daemon did, so the
        // staged candidate takes it too: one that cannot must never take over.
        self.fan_out_to_candidate(format_args!("the theme bundle"), |candidate| {
            let message = next.message_for(candidate.protocol_minor);
            candidate.send_one_way(&message)
        });
        sent
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn active_theme_bundle(&self) -> Option<&TrackedThemeBundle> {
        self.active_theme_bundle.as_ref()
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn output_viewport(&self, output_id: u32) -> Option<(f32, f32, u16)> {
        self.output_viewports.get(&output_id).copied()
    }

    /// Uploads an RGBA8 raster via sealed memfd (no-op if already held; unrecorded if no daemon is
    /// active so the next sync uploads it). Daemon refusals are cached to avoid copies and round
    /// trips until a release frees budget or another daemon takes over.
    pub(in crate::compositor) fn register_raster_image(
        &mut self,
        resource_id: u64,
        width: u32,
        height: u32,
        pixels: &[u8],
        premultiplied: bool,
    ) -> Result<bool> {
        if self.registered_rasters.contains(&resource_id) {
            return Ok(true);
        }
        if self.refused_rasters.contains(&resource_id) {
            return Ok(false);
        }
        let size_bytes = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|count| count.checked_mul(4))
            .context("raster image byte size overflow")?;
        ensure!(
            pixels.len() as u64 == size_bytes,
            "raster image {resource_id} carries {} bytes, expected {size_bytes} for {width}x{height}",
            pixels.len()
        );
        ensure!(
            self.registered_rasters.len() < MAX_RASTER_IMAGES,
            "raster image limit {MAX_RASTER_IMAGES} reached"
        );
        let message = RendererMessage::RegisterRasterImage {
            resource_id,
            width,
            height,
            size_bytes,
            premultiplied,
        };
        message.validate()?;
        let Some(active) = self.active.as_mut() else {
            return Ok(true);
        };
        let mut memfd = SealedMemfd::create("seeddesk-raster-image", pixels.len(), true)
            .context("allocate raster image memfd")?;
        memfd.as_mut_slice()[..pixels.len()].copy_from_slice(pixels);
        let request_watchdog = self.config.request_watchdog;
        let ipc_result = active.request_reply(
            &message,
            &[memfd.fd()],
            request_watchdog,
            "RegisterRasterImage",
            "RasterImageStatus",
            true,
            |reply_msg| match reply_msg {
                RendererMessage::RasterImageStatus {
                    resource_id: reply_id,
                    ok,
                    error,
                } => {
                    ensure!(
                        reply_id == resource_id,
                        "RasterImageStatus named raster {reply_id}, expected {resource_id}"
                    );
                    if ok {
                        Ok(Ok(()))
                    } else {
                        Ok(Err(error.unwrap_or_else(|| "no reason given".to_owned())))
                    }
                }
                other => bail!("expected RasterImageStatus, got {other:?}"),
            },
        );
        match ipc_result {
            Ok(Ok(())) => {
                self.registered_rasters.insert(resource_id);
                Ok(true)
            }
            Ok(Err(reason)) => {
                self.refused_rasters.insert(resource_id);
                warn!(
                    event = "render_daemon_raster_refused",
                    resource_id,
                    width,
                    height,
                    %reason,
                    "render daemon refused a desktop raster image; the broker draws frames showing it until a release frees room"
                );
                Ok(false)
            }
            Err(err) => {
                // Timeout, peer close, or protocol desync: tear down the unhealthy
                // daemon and attempt a bounded respawn instead of blocking every
                // subsequent frame or copying rasters into a dead socket.
                self.fail_active_daemon_and_respawn();
                Err(err)
            }
        }
    }

    /// Releases one desktop raster image from the active daemon. Releasing
    /// one it held frees budget, so every raster it refused may be tried once
    /// more.
    pub(in crate::compositor) fn release_raster_image(&mut self, resource_id: u64) -> Result<()> {
        if !self.registered_rasters.remove(&resource_id) {
            return Ok(());
        }
        self.refused_rasters.clear();
        self.send_to_active(&RendererMessage::ReleaseRasterImage { resource_id })
    }

    #[must_use]
    pub(in crate::compositor) fn raster_image_ids(&self) -> Vec<u64> {
        self.registered_rasters.iter().copied().collect()
    }

    /// Sets the ordered live Wayland surface placements composited on
    /// `(output_id, plane)`. The same list sent again costs no IPC; an
    /// `Exclusive` plane always carries none. Refuses an oversized message
    /// (> `MAX_RENDERER_MESSAGE_BYTES`) before socket send so a healthy daemon
    /// is never killed or respawned for a crowded frame.
    pub(in crate::compositor) fn set_frame_surfaces(
        &mut self,
        output_id: u32,
        plane: ScenePlaneKind,
        shell_above_clients: bool,
        surfaces: Vec<CompositedSurfacePlacement>,
        deform_lattices: Vec<SurfaceDeformLattice>,
    ) -> Result<()> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        let mut surfaces = surfaces;
        if active.protocol_minor < RENDERER_WINDOW_CHROME_MINOR {
            for placement in &mut surfaces {
                placement.chrome = None;
            }
        }
        if active.protocol_minor < RENDERER_MORPH_CHROME_MINOR {
            for placement in &mut surfaces {
                if let Some(chrome) = placement.chrome.as_mut() {
                    chrome.clip = None;
                    chrome.opacity = None;
                }
                if let Some(effect) = placement.effect.as_mut() {
                    effect.morph_reach = None;
                }
            }
        }
        if active.protocol_minor < RENDERER_WHOLE_WINDOW_EFFECT_MINOR {
            for effect in surfaces
                .iter_mut()
                .filter_map(|placement| placement.effect.as_mut())
            {
                effect.frame = None;
            }
        }
        let (surfaces, deform_lattices) = if plane == ScenePlaneKind::Exclusive {
            (Vec::new(), Vec::new())
        } else if active.protocol_minor < RENDERER_SURFACE_EFFECTS_MINOR {
            let stripped = surfaces
                .into_iter()
                .map(|mut placement| {
                    placement.deform = None;
                    placement.effect = None;
                    placement
                })
                .collect();
            (stripped, Vec::new())
        } else {
            // Reading both on one placement would end such a daemon.
            ensure!(
                active.protocol_minor >= RENDERER_COMBINED_SURFACE_EFFECTS_MINOR
                    || !surfaces
                        .iter()
                        .any(|placement| placement.deform.is_some() && placement.effect.is_some()),
                "this render daemon does not combine a deformation with a window effect"
            );
            (surfaces, deform_lattices)
        };
        let key = (output_id, plane);
        if self.sent_frame_surfaces.get(&key).is_some_and(|sent| {
            sent.shell_above_clients == shell_above_clients
                && sent.surfaces == surfaces
                && sent.deform_lattices == deform_lattices
        }) {
            return Ok(());
        }
        let max_payload = active.max_payload_bytes();
        let needs_exact_check =
            frame_surfaces_wire_upper_bound(&surfaces, &deform_lattices) > max_payload;
        let message = RendererMessage::SetFrameSurfaces {
            output_id,
            plane,
            shell_above_clients,
            surfaces,
            deform_lattices,
        };
        message.validate()?;
        if needs_exact_check {
            ensure!(
                renderer_message_fits_limit(&message, max_payload)?,
                "SetFrameSurfaces payload exceeds effective socket limit ({max_payload} bytes)"
            );
        }
        if let Err(err) = active.send_one_way(&message) {
            self.fail_active_daemon_and_respawn();
            return Err(err);
        }
        let RendererMessage::SetFrameSurfaces {
            shell_above_clients,
            surfaces,
            deform_lattices,
            ..
        } = message
        else {
            unreachable!("message was built as SetFrameSurfaces");
        };
        self.sent_frame_surfaces.insert(
            key,
            SentFrameSurfaces {
                shell_above_clients,
                surfaces,
                deform_lattices,
            },
        );
        Ok(())
    }

    /// Takes back the surfaces the last whole frame of `(output_id, plane)`
    /// placed, before a frame of its background alone.
    ///
    /// The daemon reads where private windows stand from them, so left behind
    /// they would hold a theme's world back for a card that closed since. What
    /// shows now is told with the frame (`FrameSubmitRequest::host_card_shown`),
    /// and under a repository's theme a display showing something private asks
    /// for no background, which leaves its last lockdown standing.
    fn take_back_frame_surfaces(&mut self, output_id: u32, plane: ScenePlaneKind) {
        let placed = self
            .sent_frame_surfaces
            .get(&(output_id, plane))
            .is_some_and(|sent| !sent.surfaces.is_empty());
        if placed {
            // A daemon that cannot take it is replaced, and the frame then
            // answers that none runs.
            let _ = self.set_frame_surfaces(output_id, plane, false, Vec::new(), Vec::new());
        }
    }

    /// Updates an output's SDR color transform and retains it for hot-reload replay.
    pub(in crate::compositor) fn set_output_color(
        &mut self,
        output_id: u32,
        state: OutputColorState,
    ) -> Result<()> {
        ensure!(
            state.opacity.is_finite() && (0.0..=1.0).contains(&state.opacity),
            "output color opacity must be finite and in 0.0..=1.0"
        );
        self.note_changed(ReplayKey::OutputColor(output_id));
        let frame_watchdog = self.config.frame_watchdog;
        self.send_color_to_active(|active, watchdog| {
            send_output_color(active, output_id, &state, watchdog)
        })?;
        self.fan_out_to_candidate(
            format_args!("the color transform of output {output_id}"),
            |candidate| {
                send_output_color(candidate, output_id, &state, frame_watchdog)
                    .map_err(ColorSendError::into_anyhow)
            },
        );
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.output_color = Some(state);
        }
        Ok(())
    }

    /// Registers a source color description and retains it for hot-reload replay.
    pub(in crate::compositor) fn set_source_color_description(
        &mut self,
        description_id: u64,
        state: SourceColorState,
    ) -> Result<()> {
        self.note_changed(ReplayKey::SourceColor(description_id));
        let frame_watchdog = self.config.frame_watchdog;
        self.send_color_to_active(|active, watchdog| {
            send_source_color(active, description_id, &state, watchdog)
        })?;
        self.fan_out_to_candidate(
            format_args!("source color description {description_id}"),
            |candidate| {
                send_source_color(candidate, description_id, &state, frame_watchdog)
                    .map_err(ColorSendError::into_anyhow)
            },
        );
        self.source_colors.insert(description_id, state);
        Ok(())
    }

    pub(in crate::compositor) fn drop_source_color_description(
        &mut self,
        description_id: u64,
    ) -> Result<()> {
        self.source_colors.remove(&description_id);
        self.note_changed(ReplayKey::SourceColor(description_id));
        self.send_to_active_and_candidate(
            format_args!("the drop of source color description {description_id}"),
            &RendererMessage::DropSourceColorDescription { description_id },
        )
    }

    /// Registers a Wayland client buffer and retains fds for hot-reload replay. Daemon refusals are
    /// cached under `refusal_key` (surface/size/format for DMA-BUF swapchains, commit contents for
    /// SHM) until daemon takeover so the broker draws affected displays with zero extra fds or
    /// round trips.
    pub(in crate::compositor) fn register_client_buffer(
        &mut self,
        buffer_id: u64,
        refusal_key: u64,
        surface_id: u64,
        backing: ClientBufferBacking,
        fds: Vec<OwnedFd>,
    ) -> Result<bool> {
        if self.client_buffer_refused(refusal_key) {
            return Ok(false);
        }
        ensure!(
            fds.len() <= MAX_RENDERER_MESSAGE_FDS,
            "client buffer {buffer_id} has {} FDs, exceeding MAX_RENDERER_MESSAGE_FDS",
            fds.len()
        );
        let tracked = TrackedClientBuffer {
            surface_id,
            refusal_key,
            backing,
            fds,
        };
        // Asked while drawing a frame, so bounded like the frame itself, on the
        // active daemon and the staged candidate alike.
        let frame_watchdog = self.config.frame_watchdog;
        // Counted from the buffer the active daemon last took. A daemon holding
        // another one, or a buffer it refused in between, takes all of it.
        let damage = self
            .client_shm_uploads
            .get(&surface_id)
            .and_then(|pool| pool.damage_of(buffer_id));
        // What either daemon's GPU still reads of this surface's uploads.
        let mut still_read = BTreeSet::new();
        if let Some(active) = self.active.as_mut() {
            match send_register_client_buffer(
                active,
                buffer_id,
                &tracked,
                damage.as_ref(),
                frame_watchdog,
            ) {
                Ok(ClientBufferSendOutcome::Accepted { reading }) => still_read.extend(reading),
                Ok(ClientBufferSendOutcome::Refused(reason)) => {
                    let (fourcc, modifier) = match &tracked.backing {
                        ClientBufferBacking::DmaBuf {
                            fourcc, modifier, ..
                        } => (Some(*fourcc), Some(*modifier)),
                        ClientBufferBacking::MemfdShm { .. } => (None, None),
                    };
                    warn!(
                        event = "render_daemon_client_buffer_refused",
                        buffer_id,
                        surface_id,
                        fourcc = ?fourcc.map(|code| format!("{code:#010x}")),
                        modifier = ?modifier.map(|value| format!("{value:#018x}")),
                        %reason,
                        "the render daemon cannot import this window's buffer; the broker draws the displays showing it"
                    );
                    self.refused_client_buffers.insert(refusal_key, reason);
                    return Ok(false);
                }
                Err(err) => {
                    self.fail_active_daemon_and_respawn();
                    return Err(err);
                }
            }
        }
        self.fan_out_to_candidate(format_args!("client buffer {buffer_id}"), |candidate| {
            match send_register_client_buffer(
                candidate,
                buffer_id,
                &tracked,
                damage.as_ref(),
                frame_watchdog,
            )? {
                ClientBufferSendOutcome::Accepted { reading } => still_read.extend(reading),
                // Remembered as a refusal during warmup is: once the candidate
                // takes over, the broker draws the displays showing it.
                ClientBufferSendOutcome::Refused(reason) => {
                    warn!(
                        event = "render_daemon_candidate_client_buffer_refused",
                        buffer_id,
                        %reason,
                        "the staged candidate render daemon cannot import a window's buffer; the broker draws the displays showing it once the candidate takes over"
                    );
                    candidate.refused_replays.push(RefusedReplay {
                        buffer_id,
                        refusal_key: tracked.refusal_key,
                        reason,
                    });
                }
            }
            Ok(())
        });
        match &tracked.backing {
            ClientBufferBacking::MemfdShm { .. } => {
                if let Some(pool) = self.client_shm_uploads.get_mut(&surface_id) {
                    pool.taken_over(buffer_id, &still_read);
                }
            }
            // A surface that went over to DMA-BUFs starts afresh if it comes
            // back; what still reads its memfds reads on.
            ClientBufferBacking::DmaBuf { .. } => {
                self.client_shm_uploads.remove(&surface_id);
            }
        }
        self.client_buffers.insert(buffer_id, tracked);
        self.note_changed(ReplayKey::ClientBuffer(buffer_id));
        Ok(true)
    }

    #[must_use]
    pub(in crate::compositor) fn client_buffer_refused(&self, refusal_key: u64) -> bool {
        self.refused_client_buffers.contains_key(&refusal_key)
    }

    #[must_use]
    pub(in crate::compositor) fn client_buffer_refusal(&self, refusal_key: u64) -> Option<&str> {
        self.refused_client_buffers
            .get(&refusal_key)
            .map(String::as_str)
    }

    pub(in crate::compositor) fn retain_refused_client_buffers(
        &mut self,
        live_refusal_keys: &BTreeSet<u64>,
    ) {
        self.refused_client_buffers
            .retain(|key, _| live_refusal_keys.contains(key));
    }

    pub(in crate::compositor) fn release_client_buffer(&mut self, buffer_id: u64) -> Result<()> {
        self.client_buffers.remove(&buffer_id);
        self.note_changed(ReplayKey::ClientBuffer(buffer_id));
        self.send_to_active_and_candidate(
            format_args!("the release of client buffer {buffer_id}"),
            &RendererMessage::ReleaseClientBuffer { buffer_id },
        )
    }

    /// Copies a `wl_shm` commit into a size-sealed `ShmUploadPool` slot (at most
    /// `MAX_SHM_UPLOAD_SLOTS`) read in place by the GPU; a slot is reused only once every daemon
    /// answers a later surface registration without naming it (never overwriting a still-registered
    /// buffer). Rebuilt on size/layout change or daemon takeover.
    pub(in crate::compositor) fn stage_client_shm_upload(
        &mut self,
        surface_id: u64,
        buffer_id: u64,
        commit: &ClientShmCommit<'_>,
    ) -> Result<OwnedFd> {
        let shape = commit.shape();
        ensure!(
            shape.width > 0
                && shape.height > 0
                && (shape.stride as usize) >= shape.width as usize * 4
                && commit.pixels.len() == shape.stride as usize * shape.height as usize,
            "client SHM upload of {} bytes is no {shape:?}",
            commit.pixels.len()
        );
        let pool = self
            .client_shm_uploads
            .entry(surface_id)
            .or_insert_with(|| ShmUploadPool::new(shape));
        if pool.shape != shape {
            *pool = ShmUploadPool::new(shape);
        }
        pool.changed(buffer_id, commit);
        let index = pool.free_slot()?;
        pool.fill(index, commit.pixels);
        pool.staged += 1;
        let staged = pool.staged;
        let slot = &mut pool.slots[index];
        // Held from here on: a registration that fails may have been taken.
        slot.holds = Some(buffer_id);
        slot.staged = staged;
        slot.memfd
            .try_clone_fd()
            .context("duplicate client SHM upload memfd")
    }

    pub(in crate::compositor) fn retain_client_shm_uploads(
        &mut self,
        live_surfaces: &std::collections::BTreeSet<u64>,
    ) {
        self.client_shm_uploads
            .retain(|surface_id, _| live_surfaces.contains(surface_id));
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn client_shm_upload_pool(
        &self,
        surface_id: u64,
    ) -> Option<(usize, usize)> {
        self.client_shm_uploads
            .get(&surface_id)
            .map(|pool| (pool.size_bytes(), pool.slots.len()))
    }

    /// Exports the DMA-BUF of a swapchain slot, which the broker's renderer
    /// samples a background from; KMS scans out
    /// `swapchain_slot_framebuffer`, exported once per slot.
    pub(in crate::compositor) fn swapchain_slot_dmabuf(
        &self,
        output_id: u32,
        slot: u32,
    ) -> Result<smithay::backend::allocator::dmabuf::Dmabuf> {
        let output = self
            .outputs
            .get(&output_id)
            .with_context(|| format!("output {output_id} has no render daemon swapchain"))?;
        let SwapchainBacking::DmaBuf { slots, .. } = &output.backing else {
            bail!("output {output_id} swapchain uses MemfdShm, which KMS cannot scan out");
        };
        let backing = slots
            .get(slot as usize)
            .with_context(|| format!("output {output_id} has no swapchain slot {slot}"))?;
        let bo = backing
            ._gbm_bo
            .as_ref()
            .with_context(|| format!("output {output_id} slot {slot} has no GBM buffer"))?;
        bo.export()
            .map_err(|err| anyhow::anyhow!("export output {output_id} slot {slot}: {err}"))
    }

    /// Warmup-before-swap hot reload step 1: starts warming candidate daemon
    /// B from `candidate_binary` beside running daemon A, off the loop:
    /// `RendererHello -> RendererReady` (verifying `fp16_linear_verified`
    /// when `color_managed`), the replay of every live output, color
    /// transform, client buffer and theme, and a `Ping`/`Pong`.
    /// [`Self::poll_warmup`] stages it once warm ([`Self::has_staged_candidate`]);
    /// a candidate that fails is stopped while daemon A keeps serving frames,
    /// and [`Self::take_candidate_failure`] says why.
    pub(in crate::compositor) fn begin_candidate_reload(
        &mut self,
        candidate_binary: PathBuf,
    ) -> Result<()> {
        if let Some(previous) = self.staged_candidate.take() {
            previous.drain_and_reap(self.config.drain_timeout);
        }
        self.candidate_released = false;
        self.abandoned_candidate = None;
        self.candidate_failure = None;
        self.pending_candidate = None;
        if let Some(job) = self.warmup.as_mut() {
            // Warmup threads cannot be stopped mid-flight: superseded candidates are marked
            // `abandoned` to stop once warm, while first-daemon or respawn warmups finish so
            // drawing continues until takeover.
            if job.purpose == WarmupPurpose::Candidate {
                job.abandoned = true;
            }
            info!(
                event = "render_daemon_candidate_queued",
                "the candidate render daemon warms up once the warmup in progress ends"
            );
            self.pending_candidate = Some(candidate_binary);
            return Ok(());
        }
        self.spawn_warmup(WarmupPurpose::Candidate, candidate_binary, None, None)
    }

    #[must_use]
    pub(in crate::compositor) fn staged_candidate_capabilities(
        &self,
    ) -> Option<&DaemonCapabilities> {
        self.staged_candidate
            .as_ref()
            .map(|candidate| &candidate.capabilities)
    }

    #[must_use]
    pub(in crate::compositor) fn staged_candidate_binary(&self) -> Option<&Path> {
        self.staged_candidate
            .as_ref()
            .map(|candidate| candidate.binary.as_path())
    }

    /// Sends one fire-and-forget `message` to the active daemon, if one runs.
    /// A daemon that cannot take it is failed and replaced, as on every other
    /// path: later messages then wait on no socket.
    fn send_to_active(&mut self, message: &RendererMessage) -> Result<()> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        let sent = active.send_one_way(message);
        if let Err(err) = &sent {
            warn!(
                event = "render_daemon_send_failed",
                msg_type = message.msg_type(),
                error = %format_args!("{err:#}"),
                "the render daemon could not take a message; tearing it down and respawning"
            );
            self.fail_active_daemon_and_respawn();
        }
        sent
    }

    fn send_to_active_and_candidate(
        &mut self,
        change: std::fmt::Arguments<'_>,
        message: &RendererMessage,
    ) -> Result<()> {
        let sent = self.send_to_active(message);
        self.fan_out_to_candidate(change, |candidate| candidate.send_one_way(message));
        sent
    }

    fn send_color_to_active(
        &mut self,
        send: impl FnOnce(
            &mut DaemonInstance,
            AnswerWatchdog,
        ) -> std::result::Result<(), ColorSendError>,
    ) -> Result<()> {
        let frame_watchdog = self.config.frame_watchdog;
        if let Some(active) = self.active.as_mut() {
            match send(active, frame_watchdog) {
                Ok(()) => {}
                Err(ColorSendError::Local(err)) => return Err(err),
                Err(ColorSendError::Transport(err)) => {
                    self.fail_active_daemon_and_respawn();
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    /// Sends one change the broker has taken to the staged candidate, if one
    /// is staged. Every change a staged candidate must hold before it takes
    /// over goes through here, after the active daemon was sent it: once the
    /// active daemon took it, or, for a change the broker retains before
    /// sending (a theme bundle, a dropped source colour, a released client
    /// buffer), whatever the active daemon did. A
    /// candidate that cannot take it is abandoned
    /// ([`Self::abandon_staged_candidate`]). Neither the active daemon nor the
    /// broker's own state is touched here: what the broker keeps is decided by
    /// the active daemon alone, as with no candidate staged.
    fn fan_out_to_candidate(
        &mut self,
        change: std::fmt::Arguments<'_>,
        send: impl FnOnce(&mut DaemonInstance) -> Result<()>,
    ) {
        let Some(candidate) = self.staged_candidate.as_mut() else {
            return;
        };
        if let Err(err) = send(candidate) {
            self.abandon_staged_candidate(err.context(format!(
                "the staged candidate render daemon could not take {change}"
            )));
        }
    }

    /// Stops a failing staged candidate: pre-commit reloads refuse via `take_candidate_failure`
    /// while active keeps drawing; post-commit reloads (only vblank swap left) cannot refuse and
    /// move the device to the new renderer via `serve_restart` instead.
    fn abandon_staged_candidate(&mut self, err: anyhow::Error) {
        let Some(candidate) = self.staged_candidate.take() else {
            return;
        };
        let binary = candidate.binary.clone();
        candidate.kill_and_reap();
        if std::mem::take(&mut self.candidate_released) {
            warn!(
                event = "render_daemon_released_candidate_abandoned",
                error = %format_args!("{err:#}"),
                "staged candidate render daemon failed after its reload committed; the device moves to the new renderer before its next frame"
            );
            self.restart_wanted = Some(binary);
        } else {
            warn!(
                event = "render_daemon_candidate_abandoned",
                error = %format_args!("{err:#}"),
                "staged candidate render daemon failed; keeping the active daemon and refusing its reload"
            );
            self.abandoned_candidate = Some(binary);
            self.candidate_failure = Some(err);
        }
    }

    /// Moves the device to `restart_wanted` by stopping active and warming the new daemon off-loop
    /// while the broker draws, keeping the host (pinned swapchain slots and frame wake); start
    /// failures give up via `take_restart_failure` without budget retries.
    fn serve_restart(&mut self) {
        let Some(binary) = self.restart_wanted.take() else {
            return;
        };
        if self.suspended {
            // The broker draws in this render mode: the device runs the new
            // renderer once a mode names a daemon again.
            self.last_known_good_binary = Some(binary);
            return;
        }
        self.stop_old_renderer();
        if self.warmup.is_some() {
            // It starts once the warmup still running ends
            // ([`Self::after_warmup_ended`]).
            self.pending_restart = Some(binary);
        } else {
            self.spawn_restart(binary);
        }
    }

    fn spawn_restart(&mut self, binary: PathBuf) {
        if std::mem::take(&mut self.restart_for_render_mode) {
            info!(
                event = "render_daemon_restarting_for_render_mode",
                device = %self.config.device,
                forced_tier = ?self.config.forced_tier,
                "the render mode changed: a daemon in the new mode warms up in place of the active one; the broker draws meanwhile"
            );
        } else {
            info!(
                event = "render_daemon_restarting_on_new_renderer",
                device = %self.config.device,
                binary = %binary.display(),
                "a daemon of the committed generation's renderer warms up in place of the active one; the broker draws meanwhile"
            );
        }
        if let Err(err) = self.spawn_warmup(WarmupPurpose::Restart, binary.clone(), None, None) {
            self.restart_failed(binary, err);
        }
    }

    /// Stops the active daemon and gives up a first daemon, a respawn or an
    /// earlier restart still warming: none of them may take over from the
    /// renderer a committed generation brought.
    fn stop_old_renderer(&mut self) {
        if let Some(previous) = self.active.take() {
            previous.kill_and_reap();
        }
        self.end_restart_retry();
        self.forget_active_daemon_state();
        self.recovery_wanted = false;
        self.pending_restart = None;
        if let Some(job) = self.warmup.as_mut().filter(|job| {
            matches!(
                job.purpose,
                WarmupPurpose::Start | WarmupPurpose::Respawn | WarmupPurpose::Restart
            )
        }) {
            job.abandoned = true;
        }
    }

    /// Leaves the device without a daemon when a restart binary fails or is missing; the broker
    /// draws every display until another generation brings a renderer, and no theme is blamed.
    pub(in crate::compositor) fn restart_failed(&mut self, binary: PathBuf, err: anyhow::Error) {
        self.stop_old_renderer();
        self.restart_wanted = None;
        // A first start's failure no poll took yet is moot: this failure is
        // the device's, and a poll must find it rather than detach the host.
        self.start_failure = None;
        self.restart_failure = Some((binary, err));
    }

    pub(in crate::compositor) fn take_restart_failure(
        &mut self,
    ) -> Option<(PathBuf, anyhow::Error)> {
        self.restart_failure.take()
    }

    /// Queues a move to `binary` before the next frame when a committed reload lacked a warm
    /// candidate (`serve_restart`); keeps the host with pinned swapchain slots until broker frames
    /// replace them, and moves the frame wake to the new daemon.
    pub(in crate::compositor) fn restart_on(&mut self, binary: PathBuf) {
        // An earlier renderer's failure, not yet taken, is not this one's.
        self.restart_failure = None;
        self.start_failure = None;
        self.restart_wanted = Some(binary);
        self.restart_for_render_mode = false;
    }

    /// Switches `RenderMode` keeping host/slots/clients: daemon modes restart via `restart_on`
    /// (applying the tier to all later respawns/candidates), while `broker` mode stops daemons
    /// until a daemon mode is set; any warming/staged candidate from the old mode is discarded.
    pub(in crate::compositor) fn apply_render_mode(
        &mut self,
        mode: super::render_mode::RenderMode,
        renderer: PathBuf,
    ) {
        self.abort_candidate_reload();
        if !mode.runs_daemon() {
            self.suspend();
            self.last_known_good_binary = Some(renderer);
            return;
        }
        self.suspended = false;
        self.config.forced_tier = mode.forced_tier();
        self.restart_on(renderer);
        self.restart_for_render_mode = true;
    }

    /// Stops every daemon of this host and starts none: the `broker` mode.
    fn suspend(&mut self) {
        self.suspended = true;
        self.restart_wanted = None;
        if self.active.is_some() {
            info!(
                event = "render_daemon_stopped_for_render_mode",
                "the render mode is broker: the render daemon stopped and the broker draws every display"
            );
        }
        // A first daemon, respawn or restart still warming would start
        // drawing; a restart waiting for one is dropped.
        self.stop_old_renderer();
    }

    #[cfg(test)]
    #[must_use]
    pub(in crate::compositor) fn suspended(&self) -> bool {
        self.suspended
    }

    /// Forgets why an earlier candidate failed, for a reload that does not
    /// ask this host for one.
    pub(in crate::compositor) fn forget_candidate_failure(&mut self) {
        self.candidate_failure = None;
    }

    /// Aborts a staged or still warming candidate reload without disturbing
    /// daemon A; one still warming is stopped once its round ends.
    pub(in crate::compositor) fn abort_candidate_reload(&mut self) {
        self.candidate_released = false;
        // The aborted reload was the one a failure would have refused.
        self.candidate_failure = None;
        self.abandoned_candidate = None;
        self.pending_candidate = None;
        if let Some(candidate) = self.staged_candidate.take() {
            candidate.drain_and_reap(self.config.drain_timeout);
        }
        if let Some(job) = self
            .warmup
            .as_mut()
            .filter(|job| job.purpose == WarmupPurpose::Candidate)
        {
            job.abandoned = true;
        }
    }

    /// Hot-reload step 2: atomically switches frame routing to warmed candidate B on a vblank
    /// boundary and sends `DrainAndExit` to old daemon A (reaped within `drain_timeout` with
    /// `SIGKILL` fallback).
    pub(in crate::compositor) fn commit_candidate_on_vblank(
        &mut self,
    ) -> Result<DaemonCapabilities> {
        let candidate = self
            .staged_candidate
            .take()
            .context("commit_candidate_on_vblank called without a warmed candidate daemon")?;
        self.candidate_released = false;
        // This candidate's renderer is the newest: an earlier restart is moot.
        self.restart_wanted = None;
        self.pending_restart = None;
        if let Some(job) = self
            .warmup
            .as_mut()
            .filter(|job| job.purpose == WarmupPurpose::Restart)
        {
            job.abandoned = true;
        }
        self.end_restart_retry();
        let new_caps = candidate.capabilities.clone();
        let new_binary = candidate.binary.clone();
        let old = self.active.replace(candidate);
        self.daemon_serial += 1;
        self.watch_active_frame_wake();
        // A respawn of the old binary still warming would replace it.
        if let Some(job) = self
            .warmup
            .as_mut()
            .filter(|job| job.purpose == WarmupPurpose::Respawn)
        {
            job.abandoned = true;
        }
        self.last_known_good_binary = Some(new_binary);
        self.forget_active_daemon_state();
        self.adopt_refused_replays();
        self.arm_active_theme_unverified();
        self.recovery_wanted = false;
        self.recent_respawns.clear();
        self.total_hot_reloads = self.total_hot_reloads.saturating_add(1);

        if let Some(old_daemon) = old {
            old_daemon.drain_and_reap(self.config.drain_timeout);
        }

        info!(
            event = "render_daemon_swapped",
            backend = ?new_caps.backend,
            transport = ?new_caps.transport,
            build_id = %new_caps.build_id,
            "committed atomic vblank swap to new render daemon"
        );
        Ok(new_caps)
    }

    /// Submits one frame bounded by `DAEMON_FRAME_WATCHDOG` (250 ms). On failure or timeout,
    /// returns `FrameOutcome::DaemonFailed` without dropping Wayland clients so the broker draws
    /// (including `Exclusive` lock screen) and warms a respawn (up to `max_consecutive_respawns`
    /// within `respawn_cooldown`); no running daemon counts no failure.
    pub(in crate::compositor) fn submit_frame(
        &mut self,
        request: FrameSubmitRequest<'_>,
    ) -> Result<FrameOutcome> {
        self.serve_restart();
        if request.background_only {
            self.take_back_frame_surfaces(request.output_id, request.plane);
        }
        let (slot, shown_slot) = {
            let output = self
                .outputs
                .get_mut(&request.output_id)
                .with_context(|| format!("unknown swapchain output_id {}", request.output_id))?;
            let slot_count = output.backing.slot_count() as u32;
            let chosen_slot = match request.swapchain_slot {
                Some(explicit) => {
                    ensure!(
                        explicit < slot_count,
                        "swapchain_slot {explicit} out of bounds for output {} (slots={slot_count})",
                        request.output_id
                    );
                    explicit
                }
                None => output.next_free_slot(),
            };
            let shown_slot = if request.background_only {
                output.background_slot
            } else {
                // A queued flip is about to replace what is displayed.
                output
                    .displayed_slot
                    .filter(|_| request.reshows_displayed && output.pending_slot.is_none())
            };
            (chosen_slot, shown_slot)
        };

        let attempt = self.try_submit_frame_active(&request, slot, shown_slot);
        match attempt {
            Ok((outcome, theme_settled)) => {
                if matches!(
                    outcome,
                    FrameOutcome::Presented { status, .. } if status != FrameStatus::Rejected
                ) {
                    self.stale_outputs.remove(&request.output_id);
                    self.lockdown_outputs.insert(request.output_id);
                    self.drawn_outputs.insert(request.output_id);
                }
                if let Some(output) = self.outputs.get_mut(&request.output_id) {
                    output.background_slot = match &outcome {
                        FrameOutcome::Presented {
                            swapchain_slot,
                            status,
                            ..
                        } if request.background_only && *status != FrameStatus::Rejected => {
                            Some(*swapchain_slot)
                        }
                        _ => None,
                    };
                }
                // Only clear the unverified mark once the daemon reports the
                // staged theme request settled (prepared, committed on vblank,
                // and drawn on a `Normal` frame, or cleanly refused/cleared).
                if theme_settled
                    && matches!(
                        outcome,
                        FrameOutcome::Presented { status, .. } if status != FrameStatus::Rejected
                    )
                {
                    self.unverified_theme = None;
                    self.spared_theme = None;
                }
                Ok(outcome)
            }
            Err(reason) => {
                Ok(self.handle_frame_failure(request.output_id, slot, request.plane, reason))
            }
        }
    }

    fn try_submit_frame_active(
        &mut self,
        request: &FrameSubmitRequest<'_>,
        swapchain_slot: u32,
        shown_slot: Option<u32>,
    ) -> std::result::Result<(FrameOutcome, bool), DaemonFailureReason> {
        let watchdog = self.config.frame_watchdog;
        let Some(active) = self.active.as_mut() else {
            return Err(DaemonFailureReason::NotRunning);
        };
        let send_particles = !request.frame_particles.is_empty()
            && request.plane == ScenePlaneKind::Normal
            && !request.background_only
            && active.protocol_minor >= RENDERER_FRAME_PARTICLES_MINOR;
        let needs_custom_sprites = request
            .frame_particles
            .iter()
            .any(|p| p.custom_sprite_id != 0);
        let mut newly_uploaded_sprites: Vec<(u64, UploadedCustomParticleSprite)> = Vec::new();
        let particle_bytes = if send_particles {
            if needs_custom_sprites {
                if active.protocol_minor >= RENDERER_CUSTOM_PARTICLES_MINOR {
                    let mut needed_ids = BTreeSet::new();
                    for p in request.frame_particles {
                        if p.custom_sprite_id != 0 {
                            needed_ids.insert(p.custom_sprite_id);
                        }
                    }
                    let mut unsent_sprites: Vec<FrameParticleSprite> = Vec::new();
                    let mut seen_unsent = BTreeSet::new();
                    for sprite in request.frame_particle_sprites {
                        if !needed_ids.contains(&sprite.id) || !seen_unsent.insert(sprite.id) {
                            continue;
                        }
                        let meta = UploadedCustomParticleSprite {
                            width: sprite.width,
                            height: sprite.height,
                            tumble_shade: sprite.tumble_shade,
                            digest: custom_particle_sprite_digest(&sprite.rgba),
                        };
                        if active.uploaded_custom_particle_sprites.get(&sprite.id) == Some(&meta) {
                            continue;
                        }
                        unsent_sprites.push(FrameParticleSprite {
                            id: sprite.id,
                            width: sprite.width,
                            height: sprite.height,
                            tumble_shade: sprite.tumble_shade,
                            rgba: sprite.rgba.to_vec(),
                        });
                        newly_uploaded_sprites.push((sprite.id, meta));
                    }
                    encode_frame_particles_with_sprites(request.frame_particles, &unsent_sprites)
                        .map_err(|err| DaemonFailureReason::ProtocolError(format!("{err:#}")))?
                } else {
                    Vec::new()
                }
            } else {
                encode_frame_particles(request.frame_particles)
                    .map_err(|err| DaemonFailureReason::ProtocolError(format!("{err:#}")))?
            }
        } else {
            Vec::new()
        };
        let (ring_slice, particles_ring_slice) = active.write_ring_pair_for_frame(
            request.scene_delta_bytes,
            &particle_bytes,
            watchdog,
        )?;
        let msg = RendererMessage::SubmitFrame {
            output_id: request.output_id,
            target_present_ns: request.target_present_ns,
            swapchain_slot,
            plane: request.plane,
            ring_slice,
            // No fence travels with a frame: `TrackedOutput::next_free_slot` avoids drawing into
            // slots KMS shows or queues, and `hold_commit` in Wayland core holds client commits
            // until drawn.
            background_rgba: request.background_rgba,
            pointer_pos: request.pointer_pos,
            pointer_vel: request.pointer_vel,
            reduce_motion: request.reduce_motion,
            high_contrast: request.high_contrast,
            screen_effects_off: request.screen_effects_off,
            host_card_shown: request.host_card_shown,
            shown_slot,
            particles_ring_slice,
            background_only: request.background_only,
        };
        let (reply_msg, mut reply_fds) =
            active.request_frame_reply(&msg, &[], watchdog, "FrameReady")?;

        match reply_msg {
            RendererMessage::FrameReady {
                output_id,
                swapchain_slot: reply_slot,
                status,
                damage,
                has_render_done_fence,
                has_active_animations,
                reused_idle_frame,
                timings,
                theme_settled,
                synth_voices,
                world_wake_after_ms,
                world_active,
            } => {
                // The slot on screen answers for the frame only where it was
                // named and nothing was drawn.
                let answers_shown = shown_slot == Some(reply_slot)
                    && status == FrameStatus::ReusedIdle
                    && !has_render_done_fence;
                if output_id != request.output_id
                    || (reply_slot != swapchain_slot && !answers_shown)
                {
                    return Err(DaemonFailureReason::ProtocolError(format!(
                        "FrameReady targeted output={output_id} slot={reply_slot}, expected output={} slot={swapchain_slot}",
                        request.output_id
                    )));
                }
                if status == FrameStatus::DeviceLost {
                    return Err(DaemonFailureReason::DeviceLost);
                }
                if status == FrameStatus::Rejected {
                    // Clear host-side upload tracking on any rejected frame so H = ∅ ⊆ D.
                    active.uploaded_custom_particle_sprites.clear();
                } else if !newly_uploaded_sprites.is_empty() {
                    // Whenever uploading new/changed bitmaps, conservatively retain only this
                    // frame's active sprite IDs so H ⊆ D holds inductively even when prior
                    // rejections left H a strict subset of the daemon's 16-entry cache.
                    let mut active_ids: BTreeSet<u64> = request
                        .frame_particles
                        .iter()
                        .filter_map(|p| (p.custom_sprite_id != 0).then_some(p.custom_sprite_id))
                        .collect();
                    for &(id, _) in &newly_uploaded_sprites {
                        active_ids.insert(id);
                    }
                    active
                        .uploaded_custom_particle_sprites
                        .retain(|id, _| active_ids.contains(id));
                    for (id, meta) in newly_uploaded_sprites {
                        active.uploaded_custom_particle_sprites.insert(id, meta);
                    }
                }
                let render_done_fence = if has_render_done_fence {
                    if reply_fds.len() != 1 {
                        return Err(DaemonFailureReason::ProtocolError(format!(
                            "FrameReady claimed render_done_fence but carried {} FDs",
                            reply_fds.len()
                        )));
                    }
                    Some(reply_fds.remove(0))
                } else {
                    None
                };
                // A rejected frame was never looked at and says nothing about the world.
                let world_active = world_active && active.protocol_minor >= RENDERER_WORLD_VM_MINOR;
                let began = status != FrameStatus::Rejected
                    && self.world.answered(world_active, theme_settled);
                Ok((
                    FrameOutcome::Presented {
                        output_id,
                        swapchain_slot: reply_slot,
                        status,
                        damage,
                        render_done_fence,
                        has_active_animations,
                        reused_idle_frame,
                        timings,
                        world: WorldAnswer {
                            synth_voices,
                            wake_after_ms: world_wake_after_ms,
                            began,
                        },
                    },
                    theme_settled,
                ))
            }
            other => Err(DaemonFailureReason::ProtocolError(format!(
                "expected FrameReady, got {other:?}"
            ))),
        }
    }

    fn handle_frame_failure(
        &mut self,
        output_id: u32,
        swapchain_slot: u32,
        plane: ScenePlaneKind,
        reason: DaemonFailureReason,
    ) -> FrameOutcome {
        if reason != DaemonFailureReason::NotRunning {
            self.total_failures = self.total_failures.saturating_add(1);
            warn!(
                event = "render_daemon_frame_failed",
                output_id,
                swapchain_slot,
                ?plane,
                ?reason,
                "render daemon failed during SubmitFrame; the broker draws this frame and keeps every client"
            );
            // Tear down the unhealthy daemon immediately so it cannot linger or wedge.
            if let Some(dead) = self.active.take() {
                dead.kill_and_reap();
            }
            self.quarantine_unverified_theme();
            self.recovery_wanted = true;
            let _ = self.request_respawn();
        }
        FrameOutcome::DaemonFailed {
            output_id,
            swapchain_slot,
            plane,
            reason,
            recovering: self.warmup.is_some(),
        }
    }

    /// Requests a canonical SDR sRGB capture (`Normal` plane only, omitting
    /// output LUTs, screen effects, and `Exclusive` plane), strictly bounded by
    /// `config.frame_watchdog` (`DAEMON_FRAME_WATCHDOG = 250 ms`).
    pub(in crate::compositor) fn submit_capture(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<CaptureOutcome> {
        self.serve_restart();
        ensure!(
            request.width > 0 && request.height > 0,
            "capture dimensions must be positive"
        );
        let stride = request
            .width
            .checked_mul(4)
            .context("capture stride overflow")?;
        let size_bytes = (stride as usize)
            .checked_mul(request.height as usize)
            .context("capture byte size overflow")?;
        let target_memfd = SealedMemfd::create("seeddesk-capture-target", size_bytes, true)
            .context("allocate SealedMemfd capture target")?;

        match self.try_submit_capture_active(&request, stride, &target_memfd) {
            Ok(outcome) => Ok(outcome),
            Err(reason) => {
                if reason != DaemonFailureReason::NotRunning {
                    self.total_failures = self.total_failures.saturating_add(1);
                    if let Some(dead) = self.active.take() {
                        dead.kill_and_reap();
                    }
                    self.quarantine_unverified_theme();
                    self.recovery_wanted = true;
                    let _ = self.request_respawn();
                }
                Ok(CaptureOutcome::DaemonFailed {
                    output_id: request.output_id,
                    reason,
                    recovering: self.warmup.is_some(),
                })
            }
        }
    }

    fn try_submit_capture_active(
        &mut self,
        request: &CaptureRequest<'_>,
        stride: u32,
        target_memfd: &SealedMemfd,
    ) -> std::result::Result<CaptureOutcome, DaemonFailureReason> {
        let watchdog = self.config.frame_watchdog;
        let Some(active) = self.active.as_mut() else {
            return Err(DaemonFailureReason::NotRunning);
        };
        let ring_slice = active.write_ring_for_frame(request.scene_delta_bytes, watchdog)?;
        let composited = request.composite_desktop
            && active.protocol_minor
                >= seeddesk_core::renderer_protocol::RENDERER_CAPTURE_COMPOSITED_MINOR;
        let msg = RendererMessage::SubmitCapture {
            output_id: request.output_id,
            width: request.width,
            height: request.height,
            ring_slice,
            background_rgba: request.background_rgba,
            output_stride: stride,
            output_size_bytes: target_memfd.len() as u64,
            target_present_ns: if composited {
                request.target_present_ns
            } else {
                0
            },
            pointer_pos: if composited {
                request.pointer_pos
            } else {
                [0.0; 2]
            },
            reduce_motion: composited && request.reduce_motion,
            high_contrast: composited && request.high_contrast,
            screen_effects_off: composited && request.screen_effects_off,
            host_card_shown: composited && request.host_card_shown,
            composite_desktop: composited,
        };
        let (reply_msg, _) =
            active.request_frame_reply(&msg, &[target_memfd.fd()], watchdog, "CaptureReady")?;

        match reply_msg {
            RendererMessage::CaptureReady {
                output_id,
                ok,
                bytes_written,
                error,
            } => {
                if output_id != request.output_id {
                    return Err(DaemonFailureReason::ProtocolError(format!(
                        "CaptureReady targeted output {output_id}, expected {}",
                        request.output_id
                    )));
                }
                if !ok {
                    return Ok(CaptureOutcome::Rejected {
                        output_id,
                        error: error.unwrap_or_else(|| "capture rejected".to_owned()),
                    });
                }
                Ok(CaptureOutcome::Captured {
                    output_id,
                    width: request.width,
                    height: request.height,
                    pixels: target_memfd.as_slice().to_vec(),
                    bytes_written,
                })
            }
            other => Err(DaemonFailureReason::ProtocolError(format!(
                "expected CaptureReady, got {other:?}"
            ))),
        }
    }

    pub(in crate::compositor) fn shutdown(&mut self) {
        // A warmup still running is left to end on its own thread; its daemon
        // is stopped when its outcome is dropped there.
        self.warmup = None;
        self.pending_candidate = None;
        self.recovery_wanted = false;
        if let Some(candidate) = self.staged_candidate.take() {
            candidate.drain_and_reap(self.config.drain_timeout);
        }
        if let Some(active) = self.active.take() {
            active.drain_and_reap(self.config.drain_timeout);
        }
        self.forget_active_daemon_state();
    }

    /// Starts warming a respawn of `last_known_good_binary` off the loop
    /// when the respawn budget allows one, answering whether it did. While
    /// another warmup runs, [`Self::after_warmup_ended`] asks again.
    fn request_respawn(&mut self) -> bool {
        self.forget_active_daemon_state();
        if self.warmup.is_some() || self.suspended {
            return false;
        }
        let now = behaviour();
        while self
            .recent_respawns
            .front()
            .is_some_and(|&ts| now.saturating_duration_since(ts) >= self.config.respawn_cooldown)
        {
            self.recent_respawns.pop_front();
        }
        let limit = self.config.max_consecutive_respawns as usize;
        if limit == 0 || self.recent_respawns.len() >= limit {
            return false;
        }
        let Some(binary) = self.last_known_good_binary.clone() else {
            return false;
        };
        self.recent_respawns.push_back(now);
        match self.spawn_warmup(WarmupPurpose::Respawn, binary, None, None) {
            Ok(()) => true,
            Err(err) => {
                warn!(
                    event = "render_daemon_respawn_failed",
                    attempts_in_window = self.recent_respawns.len(),
                    error = %format_args!("{err:#}"),
                    "render daemon respawn could not start; the broker keeps drawing every display"
                );
                false
            }
        }
    }
}

impl Drop for RenderDaemonHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Waits for the daemon's next message until `answer`'s watchdog passes its
/// deadline, which is then [`DaemonFailureReason::WatchdogTimeout`]: decided
/// on that watchdog's clock, never by the kernel wait's own timeout.
fn recv_reply_bounded(
    endpoint: &DaemonEndpoint,
    answer: &ArmedAnswer,
) -> std::result::Result<(u64, RendererMessage, Vec<OwnedFd>), DaemonFailureReason> {
    recv_reply_with_minor(endpoint, answer).map(|(_, seq, msg, fds)| (seq, msg, fds))
}

/// [`recv_reply_bounded`], led by the protocol minor version the daemon that
/// answered was built with.
fn recv_reply_with_minor(
    endpoint: &DaemonEndpoint,
    answer: &ArmedAnswer,
) -> std::result::Result<(u16, u64, RendererMessage, Vec<OwnedFd>), DaemonFailureReason> {
    match endpoint.recv_event(answer) {
        Ok(RecvEvent::Message {
            seq,
            proto_minor,
            msg,
            fds,
        }) => Ok((proto_minor, seq, msg, fds)),
        Ok(RecvEvent::TimedOut) => Err(DaemonFailureReason::WatchdogTimeout {
            limit: answer.limit,
        }),
        Ok(RecvEvent::PeerClosed) => Err(DaemonFailureReason::PeerClosed),
        Err(err) => Err(DaemonFailureReason::ProtocolError(format!("{err:#}"))),
    }
}

fn send_configure_tracked_output(
    instance: &mut DaemonInstance,
    output_id: u32,
    output: &TrackedOutput,
    watchdog: AnswerWatchdog,
) -> Result<ConfigureOutputOutcome> {
    let (slots, fds) = output.backing.to_wire()?;
    send_configure_output(
        instance,
        output_id,
        (output.shape.width, output.shape.height),
        output.shape.refresh_mhz,
        output.shape.scale_percent,
        slots,
        &fds,
        output.backing.slot_count(),
        watchdog,
    )
}

enum ConfigureOutputOutcome {
    Accepted,
    Refused(String),
}

enum ColorSendError {
    Local(anyhow::Error),
    Transport(anyhow::Error),
}

impl ColorSendError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Local(err) | Self::Transport(err) => err,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn send_configure_output(
    instance: &mut DaemonInstance,
    output_id: u32,
    (width, height): (u32, u32),
    refresh_mhz: u32,
    scale_percent: u16,
    slots: Vec<SwapchainSlotDesc>,
    fds: &[BorrowedFd<'_>],
    slot_count: usize,
    watchdog: AnswerWatchdog,
) -> Result<ConfigureOutputOutcome> {
    instance.request_reply(
        &RendererMessage::ConfigureOutputSwapchain {
            output_id,
            width,
            height,
            refresh_mhz,
            scale_percent,
            slots,
        },
        fds,
        watchdog,
        "ConfigureOutputSwapchain",
        "OutputSwapchainReady",
        false,
        |reply_msg| match reply_msg {
            RendererMessage::OutputSwapchainReady {
                output_id: reply_output,
                slot_count: reply_count,
                ..
            } => {
                ensure!(
                    reply_output == output_id,
                    "OutputSwapchainReady targeted output {reply_output}, expected {output_id}"
                );
                if reply_count as usize == slot_count {
                    Ok(ConfigureOutputOutcome::Accepted)
                } else {
                    Ok(ConfigureOutputOutcome::Refused(format!(
                        "expected {slot_count} slots, got {reply_count}"
                    )))
                }
            }
            other => bail!("expected OutputSwapchainReady, got {other:?}"),
        },
    )
}

fn write_color_luts(
    instance: &mut DaemonInstance,
    luts: Option<&[Vec<u16>; 3]>,
    watchdog: AnswerWatchdog,
) -> std::result::Result<Option<RingSlice>, ColorSendError> {
    let Some([r, g, b]) = luts else {
        return Ok(None);
    };
    let blob = encode_transfer_luts_blob(&[r.as_slice(), g.as_slice(), b.as_slice()])
        .map_err(ColorSendError::Local)?;
    instance
        .write_ring_bytes(&blob, watchdog)
        .map(Some)
        .map_err(|err| match err {
            RingWriteError::TooLarge(err) => ColorSendError::Local(err),
            RingWriteError::Transport(err) => ColorSendError::Transport(err),
        })
}

fn send_output_color(
    instance: &mut DaemonInstance,
    output_id: u32,
    color: &OutputColorState,
    watchdog: AnswerWatchdog,
) -> std::result::Result<(), ColorSendError> {
    let lut_ring_slice = write_color_luts(instance, color.encode_luts.as_ref(), watchdog)?;
    instance
        .send_one_way(&RendererMessage::SetOutputColor {
            output_id,
            linear_mode: color.linear_mode,
            matrix_3x3: color.matrix_3x3,
            lut_ring_slice,
            opacity: color.opacity,
        })
        .map_err(ColorSendError::Transport)
}

fn send_source_color(
    instance: &mut DaemonInstance,
    description_id: u64,
    color: &SourceColorState,
    watchdog: AnswerWatchdog,
) -> std::result::Result<(), ColorSendError> {
    let lut_ring_slice = write_color_luts(instance, color.decode_luts.as_ref(), watchdog)?;
    instance
        .send_one_way(&RendererMessage::SetSourceColorDescription {
            description_id,
            matrix_3x3: color.matrix_3x3,
            lut_ring_slice,
            premultiplied: color.premultiplied,
        })
        .map_err(ColorSendError::Transport)
}

enum ClientBufferSendOutcome {
    /// Accepted, with the surface's buffers whose shared memory the daemon's
    /// GPU still reads.
    Accepted {
        reading: Vec<u64>,
    },
    Refused(String),
}

fn send_register_client_buffer(
    instance: &mut DaemonInstance,
    buffer_id: u64,
    buffer: &TrackedClientBuffer,
    damage: Option<&ClientBufferDamage>,
    watchdog: AnswerWatchdog,
) -> Result<ClientBufferSendOutcome> {
    let fds: Vec<BorrowedFd<'_>> = buffer.fds.iter().map(AsFd::as_fd).collect();
    instance.request_reply(
        &RendererMessage::RegisterClientBuffer {
            buffer_id,
            surface_id: buffer.surface_id,
            backing: buffer.backing.clone(),
            damage: damage.cloned(),
        },
        &fds,
        watchdog,
        "RegisterClientBuffer",
        "ClientBufferStatus",
        true,
        |reply_msg| match reply_msg {
            RendererMessage::ClientBufferStatus {
                buffer_id: reply_id,
                ok,
                error,
                reading,
            } => {
                ensure!(
                    reply_id == buffer_id,
                    "ClientBufferStatus targeted buffer {reply_id}, expected {buffer_id}"
                );
                if ok {
                    Ok(ClientBufferSendOutcome::Accepted { reading })
                } else {
                    Ok(ClientBufferSendOutcome::Refused(
                        error.unwrap_or_else(|| "unknown error".to_owned()),
                    ))
                }
            }
            other => bail!("expected ClientBufferStatus, got {other:?}"),
        },
    )
}

/// Snapshot of one output's presentation facts evaluated before renderer IPC to
/// decide whether a single fullscreen client buffer can scan out directly on KMS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::compositor) struct DirectScanoutCandidate {
    /// Exclusive lock/credential plane is active (never bypass to client buffers).
    pub(in crate::compositor) exclusive_plane_active: bool,
    pub(in crate::compositor) single_fullscreen_surface: bool,
    pub(in crate::compositor) surface_opaque: bool,
    /// The client buffer's format, modifier, and size are directly scanout-compatible.
    pub(in crate::compositor) scanout_plane_compatible: bool,
    /// Any shell overlay, bar, notification, popup, inlay, or drag icon intersects the output.
    pub(in crate::compositor) has_overlay_elements: bool,
    /// Desktop magnification / zoom is active (`zoom_percent != 100`).
    pub(in crate::compositor) magnification_active: bool,
    /// Screen effect, particles, or living background is active over this output.
    pub(in crate::compositor) screen_effect_active: bool,
    /// Output color management requires GPU composition (non-identity output LUT/matrix
    /// not offloaded to CRTC hardware).
    pub(in crate::compositor) output_color_requires_composition: bool,
    pub(in crate::compositor) mirrored_or_incompatible_transform: bool,
    pub(in crate::compositor) vrr_active: bool,
    /// `ALLOW_TEARING` async page flip is active for this surface.
    pub(in crate::compositor) tearing_active: bool,
    pub(in crate::compositor) zero_composition_fullscreen_media: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum DirectScanoutDecision {
    BypassRenderer,
    Composite(DirectScanoutBlockReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum DirectScanoutBlockReason {
    ExclusivePlaneActive,
    NotSingleFullscreenSurface,
    SurfaceNotOpaque,
    BufferIncompatibleWithScanout,
    OverlayPresent,
    MagnificationActive,
    ScreenEffectActive,
    OutputColorRequiresComposition,
    MirroredOrIncompatibleTransform,
    NoBypassTrigger,
}

/// Pre-IPC direct-scanout eligibility evaluator (`docs/agents/reference/RENDER_ENGINE.md` §1 & §3.1).
pub(in crate::compositor) struct DirectScanoutPolicy;

impl DirectScanoutPolicy {
    #[must_use]
    pub(in crate::compositor) fn evaluate(
        candidate: &DirectScanoutCandidate,
    ) -> DirectScanoutDecision {
        if candidate.exclusive_plane_active {
            return DirectScanoutDecision::Composite(
                DirectScanoutBlockReason::ExclusivePlaneActive,
            );
        }
        if !candidate.single_fullscreen_surface {
            return DirectScanoutDecision::Composite(
                DirectScanoutBlockReason::NotSingleFullscreenSurface,
            );
        }
        if !candidate.surface_opaque {
            return DirectScanoutDecision::Composite(DirectScanoutBlockReason::SurfaceNotOpaque);
        }
        if !candidate.scanout_plane_compatible {
            return DirectScanoutDecision::Composite(
                DirectScanoutBlockReason::BufferIncompatibleWithScanout,
            );
        }
        if candidate.has_overlay_elements {
            return DirectScanoutDecision::Composite(DirectScanoutBlockReason::OverlayPresent);
        }
        if candidate.magnification_active {
            return DirectScanoutDecision::Composite(DirectScanoutBlockReason::MagnificationActive);
        }
        if candidate.screen_effect_active {
            return DirectScanoutDecision::Composite(DirectScanoutBlockReason::ScreenEffectActive);
        }
        if candidate.output_color_requires_composition {
            return DirectScanoutDecision::Composite(
                DirectScanoutBlockReason::OutputColorRequiresComposition,
            );
        }
        if candidate.mirrored_or_incompatible_transform {
            return DirectScanoutDecision::Composite(
                DirectScanoutBlockReason::MirroredOrIncompatibleTransform,
            );
        }
        if candidate.vrr_active
            || candidate.tearing_active
            || candidate.zero_composition_fullscreen_media
        {
            return DirectScanoutDecision::BypassRenderer;
        }
        DirectScanoutDecision::Composite(DirectScanoutBlockReason::NoBypassTrigger)
    }

    #[must_use]
    pub(in crate::compositor) fn should_bypass_renderer(
        candidate: &DirectScanoutCandidate,
    ) -> bool {
        Self::evaluate(candidate) == DirectScanoutDecision::BypassRenderer
    }
}

#[cfg(not(test))]
use seeddesk_core::clock::behaviour;
#[cfg(not(test))]
pub(in crate::compositor) type DaemonEndpoint = SeqpacketEndpoint;

#[cfg(test)]
mod test_seams {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static RESPAWN_CLOCK: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    /// Scoped per-thread clock override for `request_respawn()` cooldown
    /// checks in non-sealed in-process tests, avoiding the process-wide
    /// `HarnessClock` singleton.
    pub(super) struct ScopedRespawnClock(Option<Instant>);

    impl ScopedRespawnClock {
        pub(super) fn install() -> Self {
            let now = seeddesk_core::clock::behaviour();
            let prev = RESPAWN_CLOCK.with(|slot| slot.replace(Some(now)));
            Self(prev)
        }
    }

    impl Drop for ScopedRespawnClock {
        fn drop(&mut self) {
            RESPAWN_CLOCK.with(|slot| slot.set(self.0));
        }
    }

    pub(super) fn behaviour() -> Instant {
        RESPAWN_CLOCK
            .with(Cell::get)
            .unwrap_or_else(seeddesk_core::clock::behaviour)
    }

    /// Synchronous in-process transport seam replacing OS `SeqpacketEndpoint`
    /// sockets and background mock threads for deterministic unit tests.
    pub(in crate::compositor) trait SyncDaemonTransport: Send + Sync {
        fn send_message(
            &self,
            seq: u64,
            msg: &RendererMessage,
            fds: &[BorrowedFd<'_>],
        ) -> Result<()>;

        fn recv_event(&self) -> Result<RecvEvent>;
    }

    /// Broker-side daemon transport: a real `SeqpacketEndpoint` in production
    /// and wire-level tests, or an in-process synchronous peer in unit tests.
    pub(in crate::compositor) enum DaemonEndpoint {
        Socket(SeqpacketEndpoint),
        Sync(Box<dyn SyncDaemonTransport>),
    }

    impl DaemonEndpoint {
        pub(super) fn from_owned_fd(fd: OwnedFd) -> Result<Self> {
            SeqpacketEndpoint::from_owned_fd(fd).map(Self::Socket)
        }

        pub(in crate::compositor) fn send_message(
            &self,
            seq: u64,
            msg: &RendererMessage,
            fds: &[BorrowedFd<'_>],
        ) -> Result<()> {
            match self {
                Self::Socket(ep) => ep.send_message(seq, msg, fds),
                Self::Sync(peer) => peer.send_message(seq, msg, fds),
            }
        }

        pub(super) fn recv_event(&self, bound: &impl seeddesk_wait::Bound) -> Result<RecvEvent> {
            match self {
                Self::Socket(ep) => ep.recv_event(bound),
                Self::Sync(peer) => peer.recv_event(),
            }
        }

        pub(super) fn as_socket_fd(&self) -> BorrowedFd<'_> {
            match self {
                Self::Socket(ep) => ep.as_fd(),
                Self::Sync(_) => panic!("as_socket_fd called on a synchronous mock endpoint"),
            }
        }

        pub(super) fn max_payload_bytes(&self) -> usize {
            match self {
                Self::Socket(ep) => ep.max_payload_bytes(),
                Self::Sync(_) => MAX_RENDERER_MESSAGE_BYTES,
            }
        }
    }
}

#[cfg(test)]
use test_seams::{behaviour, DaemonEndpoint, ScopedRespawnClock, SyncDaemonTransport};

#[cfg(test)]
#[path = "daemon_host_tests.rs"]
pub(in crate::compositor) mod tests;
