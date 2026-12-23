use super::*;
use crate::compositor::hardware_outputs::{sync_theme_bundle, theme_repository_listing};
use crate::compositor::{RepositoryListing, ResolvedThemeBundle};
use seeddesk_core::renderer_protocol::WireSynthVoice;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use RendererBackendKind as Tier;
use ScenePlaneKind::{Exclusive, Normal};
use ThemeBundleTrustMode as Trust;

const BIN_A: &str = "/gen-a/seeddesk-renderer";
const BIN_B: &str = "/gen-b/seeddesk-renderer";
const BIN_C: &str = "/gen-c/seeddesk-renderer";
const BIN_R: &str = "/bin/seeddesk-renderer";
const BIN_LKG: &str = "/lkg/seeddesk-renderer";
const THEME_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

type Peer = (PeerBehavior, PeerTelemetry);
/// The voices and the wake each frame reports of a running world module.
type WorldReport = (Vec<WireSynthVoice>, Option<u32>);
type SaidOfWorld = Arc<Mutex<Option<WorldReport>>>;
type OfferedPixels = (u64, Option<ClientBufferDamage>, Vec<u8>);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ShownReply {
    #[default]
    Presents,
    ShowsAgain,
    WithFence,
    AsDrawn,
    AnotherSlot,
}

#[derive(Clone, Debug)]
struct PeerBehavior {
    build_id: String,
    fp16_linear_verified: bool,
    fail_hello: bool,
    hang_on_hello: bool,
    fail_ping: bool,
    crash_on_frame: Option<u32>,
    reject_on_frame: Option<u32>,
    hang_on_frame: bool,
    hang_on_capture: bool,
    normal_tag_rgba: [u8; 4],
    background_tag_rgba: [u8; 4],
    /// Paints a background's left upper, right upper, left lower and right
    /// lower quarters apart, instead of one plain colour.
    background_quarters: Option<[[u8; 4]; 4]>,
    render_done_fence: bool,
    shown_reply: ShownReply,
    raster_capacity: Option<usize>,
    crash_on_raster: bool,
    crash_on_client_buffer: bool,
    refuse_client_buffer: bool,
    /// Layouts the driver fails to import although the renderer listed them.
    refuse_client_modifiers: Vec<u64>,
    /// Draws into DMA-BUF swapchains too, whose plain memory stands in for the GPU's.
    import_dmabuf_swapchains: bool,
    gpu_reads: Arc<Mutex<Vec<u64>>>,
    crash_on_stage_theme: bool,
    /// Disconnects on a staged bundle, never on Original (`Clear`).
    crash_on_bundle: bool,
    settle_theme_after_frames: u32,
    frame_wake: Option<Arc<seeddesk_wait::Wake>>,
    read_color_tables_on_ping: bool,
    hold_hello: Option<Arc<Mutex<std::sync::mpsc::Receiver<()>>>>,
    hold_frame: Option<Arc<seeddesk_wait::Flag>>,
    advance_on_hang: bool,
    backend: Tier,
    protocol_minor: u16,
    transport: TransportKind,
    importable_formats: Vec<DrmFormatModifier>,
    /// What each frame says of the theme's world module, while it runs one.
    world: SaidOfWorld,
}

impl Default for PeerBehavior {
    fn default() -> Self {
        Self {
            build_id: "daemon-a".to_owned(),
            fp16_linear_verified: true,
            fail_hello: false,
            hang_on_hello: false,
            fail_ping: false,
            crash_on_frame: None,
            reject_on_frame: None,
            hang_on_frame: false,
            hang_on_capture: false,
            normal_tag_rgba: [220, 40, 20, 255],
            background_tag_rgba: [20, 200, 90, 255],
            background_quarters: None,
            render_done_fence: false,
            shown_reply: ShownReply::Presents,
            raster_capacity: None,
            crash_on_raster: false,
            crash_on_client_buffer: false,
            refuse_client_buffer: false,
            refuse_client_modifiers: Vec::new(),
            import_dmabuf_swapchains: false,
            gpu_reads: Arc::default(),
            crash_on_stage_theme: false,
            crash_on_bundle: false,
            settle_theme_after_frames: 0,
            frame_wake: None,
            read_color_tables_on_ping: false,
            hold_hello: None,
            hold_frame: None,
            advance_on_hang: false,
            backend: Tier::Cpu,
            protocol_minor: RENDERER_PROTOCOL_MINOR,
            transport: TransportKind::MemfdShm,
            importable_formats: Vec::new(),
            world: Arc::default(),
        }
    }
}

impl PeerBehavior {
    fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
    fn tel(self) -> Peer {
        (self, PeerTelemetry::default())
    }
}

fn peer(id: &str) -> PeerBehavior {
    PeerBehavior {
        build_id: id.to_owned(),
        ..PeerBehavior::default()
    }
}

fn def_peer() -> Peer {
    PeerBehavior::default().tel()
}

fn pb(s: &str) -> PathBuf {
    PathBuf::from(s)
}

fn tel() -> PeerTelemetry {
    PeerTelemetry::default()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RecordedCapture {
    composite_desktop: bool,
    target_present_ns: u64,
    pointer_pos: [f32; 2],
    reduce_motion: bool,
    high_contrast: bool,
    screen_effects_off: bool,
    host_card_shown: bool,
}

#[derive(Default)]
struct PeerLog {
    drains: usize,
    outputs: usize,
    buffers_registered: usize,
    buffer_offers: usize,
    buffer_damage: Vec<OfferedPixels>,
    frames: usize,
    captures: usize,
    capture_composited: Vec<RecordedCapture>,
    shown_slots: Vec<Option<u32>>,
    viewports: Vec<(u32, f32, f32, u16)>,
    rasters_registered: Vec<(u64, u32, u32, [u8; 4])>,
    rasters_released: Vec<u64>,
    raster_offers: Vec<u64>,
    frame_surfaces: Vec<(u32, ScenePlaneKind, bool, Vec<u64>)>,
    frame_surface_flags: Vec<Vec<(u64, bool, bool)>>,
    applied_deltas: Vec<(ScenePlaneKind, bool, Option<u64>, Vec<u8>)>,
    staged_themes: Vec<(String, Option<String>, Trust)>,
    output_color_tables: Vec<(u32, Vec<u8>)>,
    host_cards: Vec<bool>,
    particle_payloads: Vec<Option<Vec<u8>>>,
    /// Every world message, and every frame as `None`, in the order they came.
    world: Vec<Option<RendererMessage>>,
}

#[derive(Clone, Default)]
struct PeerTelemetry {
    log: Arc<Mutex<PeerLog>>,
    buffers_counter: Arc<AtomicUsize>,
}

impl PeerTelemetry {
    fn log(&self) -> std::sync::MutexGuard<'_, PeerLog> {
        self.log.lock().unwrap()
    }
}

fn held(id: &str) -> (PeerBehavior, std::sync::mpsc::Sender<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    (
        peer(id).with(|b| b.hold_hello = Some(Arc::new(Mutex::new(rx)))),
        tx,
    )
}

fn map_fd(fd: BorrowedFd<'_>, len: usize) -> Result<SealedMemfd> {
    SealedMemfd::map_fd(fd.try_clone_to_owned()?, len)
}

fn fill_rgba(buf: &mut [u8], w: u32, h: u32, stride: u32, rgba: [u8; 4]) {
    let s = stride as usize;
    for y in 0..h as usize {
        for x in 0..w as usize {
            buf[y * s + x * 4..y * s + x * 4 + 4].copy_from_slice(&rgba);
        }
    }
}

fn fill_quarters(buf: &mut [u8], (w, h): (u32, u32), stride: u32, quarters: [[u8; 4]; 4]) {
    for y in 0..h {
        for x in 0..w {
            let quarter = usize::from(x >= w / 2) + 2 * usize::from(y >= h / 2);
            let at = (y * stride + x * 4) as usize;
            buf[at..at + 4].copy_from_slice(&quarters[quarter]);
        }
    }
}

fn apply_matrix(m: [[f32; 3]; 3], rgba: [u8; 4]) -> [u8; 4] {
    let rgb = [f32::from(rgba[0]), f32::from(rgba[1]), f32::from(rgba[2])];
    let ch = |r: [f32; 3]| {
        (r[0] * rgb[0] + r[1] * rgb[1] + r[2] * rgb[2])
            .clamp(0.0, 255.0)
            .round() as u8
    };
    [ch(m[0]), ch(m[1]), ch(m[2]), rgba[3]]
}

struct MockOutput {
    width: u32,
    height: u32,
    slots: Vec<(SealedMemfd, u32)>,
    color_matrix: [[f32; 3]; 3],
    last_normal: Vec<u8>,
    last_exclusive: Vec<u8>,
    last_plane: Option<ScenePlaneKind>,
    last_slot: Option<u32>,
}

enum MockStep {
    NoReply,
    Reply {
        proto_minor: u16,
        msg: Box<RendererMessage>,
        fds: Vec<OwnedFd>,
    },
    TimedOut,
    Disconnect,
}

/// Shared protocol state machine powering both the synchronous in-process
/// transport and the real `SeqpacketEndpoint` wire mock daemon.
struct MockDaemonState {
    ring: SealedMemfd,
    behavior: PeerBehavior,
    telemetry: PeerTelemetry,
    outputs: HashMap<u32, MockOutput>,
    held_rasters: HashSet<u64>,
    frame_counter: u32,
    unsettled_theme_frames: u32,
    unread_color_tables: Vec<(u32, RingSlice)>,
}

impl MockDaemonState {
    fn new(ring: SealedMemfd, behavior: PeerBehavior, telemetry: PeerTelemetry) -> Self {
        Self {
            ring,
            behavior,
            telemetry,
            outputs: HashMap::new(),
            held_rasters: HashSet::new(),
            frame_counter: 0,
            unsettled_theme_frames: 0,
            unread_color_tables: Vec::new(),
        }
    }

    fn flush_color_tables(&mut self) {
        let mut log = self.telemetry.log();
        for (out_id, slice) in self.unread_color_tables.drain(..) {
            let bytes = slice
                .slice_from(self.ring.as_slice())
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            log.output_color_tables.push((out_id, bytes));
        }
    }

    fn hello_reply(&self) -> MockStep {
        if self.behavior.fail_hello {
            return MockStep::Disconnect;
        }
        if self.behavior.hang_on_hello {
            return MockStep::TimedOut;
        }
        let fds = self
            .behavior
            .frame_wake
            .iter()
            .map(|w| w.as_fd().try_clone_to_owned().unwrap())
            .collect();
        MockStep::Reply {
            proto_minor: self.behavior.protocol_minor,
            msg: Box::new(RendererMessage::RendererReady {
                backend: self.behavior.backend,
                transport: self.behavior.transport,
                device_identity: "mock-cpu".to_owned(),
                fp16_linear_verified: self.behavior.fp16_linear_verified,
                importable_formats: self.behavior.importable_formats.clone(),
                build_id: self.behavior.build_id.clone(),
            }),
            fds,
        }
    }

    fn reply(msg: RendererMessage, fds: Vec<OwnedFd>) -> MockStep {
        MockStep::Reply {
            proto_minor: RENDERER_PROTOCOL_MINOR,
            msg: Box::new(msg),
            fds,
        }
    }

    fn frame_ready(
        output_id: u32,
        swapchain_slot: u32,
        status: FrameStatus,
        damage: Vec<DamageRectF>,
        fence: Option<OwnedFd>,
        theme_settled: bool,
        total_us: u64,
    ) -> MockStep {
        let timings = RendererPassTimings {
            total_us,
            ..RendererPassTimings::default()
        };
        Self::reply(
            RendererMessage::FrameReady {
                output_id,
                swapchain_slot,
                status,
                damage,
                has_render_done_fence: fence.is_some(),
                has_active_animations: !theme_settled,
                reused_idle_frame: status == FrameStatus::ReusedIdle,
                timings,
                theme_settled,
                synth_voices: Vec::new(),
                world_wake_after_ms: None,
                world_active: false,
            },
            fence.into_iter().collect(),
        )
    }

    fn handle(&mut self, msg: &RendererMessage, fds: &[BorrowedFd<'_>]) -> MockStep {
        let mut step = self.answer(msg, fds);
        if let MockStep::Reply { msg, .. } = &mut step {
            if let RendererMessage::FrameReady {
                synth_voices,
                world_wake_after_ms,
                world_active,
                ..
            } = &mut **msg
            {
                self.telemetry.log().world.push(None);
                if let Some((voices, wake)) = self.behavior.world.lock().unwrap().clone() {
                    (*synth_voices, *world_wake_after_ms, *world_active) = (voices, wake, true);
                }
            }
        }
        step
    }

    fn answer(&mut self, msg: &RendererMessage, fds: &[BorrowedFd<'_>]) -> MockStep {
        use RendererMessage as M;
        let b = &self.behavior;
        match msg {
            M::RendererHello { .. } => self.hello_reply(),
            M::ConfigureOutputSwapchain {
                output_id,
                width,
                height,
                slots,
                ..
            } => {
                let mapped: Vec<_> = slots
                    .iter()
                    .zip(fds)
                    .filter_map(|(d, fd)| match d {
                        SwapchainSlotDesc::MemfdShm {
                            stride, size_bytes, ..
                        } => Some((map_fd(*fd, *size_bytes as usize).unwrap(), *stride)),
                        SwapchainSlotDesc::DmaBuf { planes, height, .. }
                            if b.import_dmabuf_swapchains =>
                        {
                            let plane = &planes[0];
                            let size = (plane.stride * height) as usize;
                            let fd = fds[plane.fd_index as usize];
                            Some((map_fd(fd, size).unwrap(), plane.stride))
                        }
                        SwapchainSlotDesc::DmaBuf { .. } => None,
                    })
                    .collect();
                let slot_count = mapped.len() as u32;
                let id_mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
                let out = MockOutput {
                    width: *width,
                    height: *height,
                    slots: mapped,
                    color_matrix: id_mat,
                    last_normal: Vec::new(),
                    last_exclusive: Vec::new(),
                    last_plane: None,
                    last_slot: None,
                };
                self.outputs.insert(*output_id, out);
                self.telemetry.log().outputs += 1;
                let msg = M::OutputSwapchainReady {
                    output_id: *output_id,
                    slot_count,
                    accepted_transport: TransportKind::MemfdShm,
                };
                Self::reply(msg, Vec::new())
            }
            M::SetOutputColor {
                output_id,
                matrix_3x3,
                lut_ring_slice,
                ..
            } => {
                if let Some(slice) = lut_ring_slice {
                    self.unread_color_tables.push((*output_id, *slice));
                    if !b.read_color_tables_on_ping {
                        self.flush_color_tables();
                    }
                }
                if let Some(out) = self.outputs.get_mut(output_id) {
                    out.color_matrix = *matrix_3x3;
                    out.last_slot = None;
                }
                MockStep::NoReply
            }
            M::RegisterClientBuffer {
                buffer_id,
                damage,
                backing,
                ..
            } => {
                self.telemetry.log().buffer_offers += 1;
                if b.crash_on_client_buffer {
                    return MockStep::Disconnect;
                }
                let refused_layout = matches!(
                    backing,
                    ClientBufferBacking::DmaBuf { modifier, .. }
                        if b.refuse_client_modifiers.contains(modifier)
                );
                let (ok, error, reading) = if b.refuse_client_buffer || refused_layout {
                    (false, Some("unsupported format".to_owned()), Vec::new())
                } else {
                    if let (ClientBufferBacking::MemfdShm { size_bytes, .. }, Some(fd)) =
                        (backing, fds.first())
                    {
                        let px = map_fd(*fd, *size_bytes as usize)
                            .unwrap()
                            .as_slice()
                            .to_vec();
                        self.telemetry
                            .log()
                            .buffer_damage
                            .push((*buffer_id, damage.clone(), px));
                    }
                    self.telemetry.log().buffers_registered += 1;
                    self.telemetry
                        .buffers_counter
                        .fetch_add(1, Ordering::SeqCst);
                    (true, None, b.gpu_reads.lock().unwrap().clone())
                };
                Self::reply(
                    M::ClientBufferStatus {
                        buffer_id: *buffer_id,
                        ok,
                        error,
                        reading,
                    },
                    Vec::new(),
                )
            }
            M::StageThemeBundle {
                theme_name,
                bundle_dir,
                trust_mode,
            } => {
                self.telemetry.log().staged_themes.push((
                    theme_name.clone(),
                    bundle_dir.clone(),
                    *trust_mode,
                ));
                self.unsettled_theme_frames = if *trust_mode == Trust::Clear {
                    0
                } else {
                    b.settle_theme_after_frames
                };
                if b.crash_on_stage_theme || (b.crash_on_bundle && *trust_mode != Trust::Clear) {
                    MockStep::Disconnect
                } else {
                    MockStep::NoReply
                }
            }
            M::SetOutputViewport {
                output_id,
                origin_x,
                origin_y,
                scale_percent,
            } => {
                self.telemetry.log().viewports.push((
                    *output_id,
                    *origin_x,
                    *origin_y,
                    *scale_percent,
                ));
                MockStep::NoReply
            }
            M::RegisterRasterImage {
                resource_id,
                width,
                height,
                size_bytes,
                ..
            } => {
                self.telemetry.log().raster_offers.push(*resource_id);
                if b.crash_on_raster {
                    return MockStep::Disconnect;
                }
                let full = b
                    .raster_capacity
                    .is_some_and(|cap| self.held_rasters.len() >= cap);
                let res = fds
                    .first()
                    .ok_or_else(|| anyhow::anyhow!("missing fd"))
                    .and_then(|fd| map_fd(*fd, *size_bytes as usize));
                let (ok, error) = match res {
                    Ok(_) if full => (false, Some("raster atlas full".into())),
                    Ok(m) => {
                        self.held_rasters.insert(*resource_id);
                        let s = m.as_slice();
                        self.telemetry.log().rasters_registered.push((
                            *resource_id,
                            *width,
                            *height,
                            [s[0], s[1], s[2], s[3]],
                        ));
                        (true, None)
                    }
                    Err(e) => (false, Some(format!("{e:#}"))),
                };
                Self::reply(
                    M::RasterImageStatus {
                        resource_id: *resource_id,
                        ok,
                        error,
                    },
                    Vec::new(),
                )
            }
            M::ReleaseRasterImage { resource_id } => {
                self.held_rasters.remove(resource_id);
                self.telemetry.log().rasters_released.push(*resource_id);
                MockStep::NoReply
            }
            M::SetFrameSurfaces {
                output_id,
                plane,
                shell_above_clients,
                surfaces,
                ..
            } => {
                let ids = surfaces.iter().map(|s| s.surface_id).collect();
                let flags = surfaces
                    .iter()
                    .map(|s| (s.surface_id, s.deform.is_some(), s.effect.is_some()))
                    .collect();
                let mut log = self.telemetry.log();
                log.frame_surfaces
                    .push((*output_id, *plane, *shell_above_clients, ids));
                log.frame_surface_flags.push(flags);
                MockStep::NoReply
            }
            M::ApplySceneDelta {
                plane,
                for_capture,
                ring_slice,
                expected_prev_sequence,
            } => {
                let bytes = ring_slice
                    .slice_from(self.ring.as_slice())
                    .unwrap()
                    .to_vec();
                self.telemetry.log().applied_deltas.push((
                    *plane,
                    *for_capture,
                    *expected_prev_sequence,
                    bytes,
                ));
                MockStep::NoReply
            }
            M::SubmitFrame {
                output_id,
                swapchain_slot,
                plane,
                ring_slice,
                background_rgba,
                host_card_shown,
                shown_slot,
                particles_ring_slice,
                background_only,
                ..
            } => {
                self.telemetry.log().shown_slots.push(*shown_slot);
                let particle_bytes = particles_ring_slice
                    .map(|slice| slice.slice_from(self.ring.as_slice()).unwrap().to_vec());
                self.telemetry.log().particle_payloads.push(particle_bytes);
                self.frame_counter += 1;
                self.telemetry.log().host_cards.push(*host_card_shown);
                if b.crash_on_frame == Some(self.frame_counter) {
                    return MockStep::Disconnect;
                }
                if b.reject_on_frame == Some(self.frame_counter) {
                    return Self::frame_ready(
                        *output_id,
                        *swapchain_slot,
                        FrameStatus::Rejected,
                        Vec::new(),
                        None,
                        false,
                        0,
                    );
                }
                if b.hang_on_frame {
                    return MockStep::TimedOut;
                }
                let bytes = ring_slice
                    .slice_from(self.ring.as_slice())
                    .unwrap()
                    .to_vec();
                let out = self.outputs.get_mut(output_id).unwrap();
                let changed = !bytes.is_empty();
                if changed {
                    match plane {
                        Normal => out.last_normal = bytes,
                        Exclusive => out.last_exclusive = bytes,
                    }
                }
                if let Some(shown) =
                    shown_slot.filter(|_| !changed && b.shown_reply != ShownReply::Presents)
                {
                    let mk_fence = || {
                        Some(
                            SealedMemfd::create("fence", 8, true)
                                .unwrap()
                                .try_clone_fd()
                                .unwrap(),
                        )
                    };
                    let (slot, st, f) = match b.shown_reply {
                        ShownReply::WithFence => (shown, FrameStatus::ReusedIdle, mk_fence()),
                        ShownReply::AsDrawn => (shown, FrameStatus::Rendered, None),
                        ShownReply::AnotherSlot => (
                            (0..3)
                                .find(|s| *s != shown && *s != *swapchain_slot)
                                .unwrap(),
                            FrameStatus::ReusedIdle,
                            None,
                        ),
                        ShownReply::Presents | ShownReply::ShowsAgain => {
                            (shown, FrameStatus::ReusedIdle, None)
                        }
                    };
                    return Self::frame_ready(*output_id, slot, st, Vec::new(), f, true, 0);
                }
                let idle = !changed
                    && out.last_plane == Some(*plane)
                    && out.last_slot == Some(*swapchain_slot);
                if !idle {
                    let bg = [
                        (background_rgba[0] * 255.0).round() as u8,
                        (background_rgba[1] * 255.0).round() as u8,
                        (background_rgba[2] * 255.0).round() as u8,
                        255,
                    ];
                    let base = match plane {
                        Normal if *background_only => b.background_tag_rgba,
                        Normal if out.last_normal.is_empty() => bg,
                        Normal => b.normal_tag_rgba,
                        Exclusive => [40, 40, 60, 255],
                    };
                    let live = apply_matrix(out.color_matrix, base);
                    let (mem, stride) = &mut out.slots[*swapchain_slot as usize];
                    fill_rgba(mem.as_mut_slice(), out.width, out.height, *stride, live);
                    if let Some(quarters) = b.background_quarters.filter(|_| *background_only) {
                        fill_quarters(
                            mem.as_mut_slice(),
                            (out.width, out.height),
                            *stride,
                            quarters,
                        );
                    }
                    out.last_plane = Some(*plane);
                    out.last_slot = Some(*swapchain_slot);
                }
                self.telemetry.log().frames += 1;
                let fence = b.render_done_fence.then(|| {
                    SealedMemfd::create("fence", 8, true)
                        .unwrap()
                        .try_clone_fd()
                        .unwrap()
                });
                let settled = if *plane != Normal {
                    false
                } else if self.unsettled_theme_frames > 0 {
                    self.unsettled_theme_frames -= 1;
                    false
                } else {
                    true
                };
                let dmg = if idle {
                    Vec::new()
                } else {
                    vec![DamageRectF {
                        x: 0.0,
                        y: 0.0,
                        width: out.width as f32,
                        height: out.height as f32,
                    }]
                };
                let st = if idle {
                    FrameStatus::ReusedIdle
                } else {
                    FrameStatus::Rendered
                };
                Self::frame_ready(*output_id, *swapchain_slot, st, dmg, fence, settled, 150)
            }
            M::SubmitCapture {
                output_id,
                width,
                height,
                output_stride,
                output_size_bytes,
                target_present_ns,
                pointer_pos,
                reduce_motion,
                high_contrast,
                screen_effects_off,
                host_card_shown,
                composite_desktop,
                ..
            } => {
                if b.hang_on_capture {
                    return MockStep::TimedOut;
                }
                let mut target = map_fd(fds[0], *output_size_bytes as usize).unwrap();
                fill_rgba(
                    target.as_mut_slice(),
                    *width,
                    *height,
                    *output_stride,
                    b.normal_tag_rgba,
                );
                {
                    let mut log = self.telemetry.log();
                    log.captures += 1;
                    log.capture_composited.push(RecordedCapture {
                        composite_desktop: *composite_desktop,
                        target_present_ns: *target_present_ns,
                        pointer_pos: *pointer_pos,
                        reduce_motion: *reduce_motion,
                        high_contrast: *high_contrast,
                        screen_effects_off: *screen_effects_off,
                        host_card_shown: *host_card_shown,
                    });
                }
                let msg = M::CaptureReady {
                    output_id: *output_id,
                    ok: true,
                    bytes_written: *output_size_bytes,
                    error: None,
                };
                Self::reply(msg, Vec::new())
            }
            M::WorldStepInput { .. } | M::DropOutput { .. } | M::ClearOutputLockdown { .. } => {
                self.telemetry.log().world.push(Some(msg.clone()));
                MockStep::NoReply
            }
            M::Ping { nonce } => {
                if b.fail_ping {
                    return MockStep::Disconnect;
                }
                self.flush_color_tables();
                Self::reply(M::Pong { nonce: *nonce }, Vec::new())
            }
            M::DrainAndExit => {
                self.telemetry.log().drains += 1;
                MockStep::Disconnect
            }
            _ => MockStep::NoReply,
        }
    }
}

enum SyncQueuedReply {
    Ready(Box<RecvEvent>),
    HeldHello { seq: u64 },
}

struct SyncDaemonPeer {
    inner: Mutex<(MockDaemonState, VecDeque<SyncQueuedReply>)>,
    killed: Arc<AtomicBool>,
    hold_hello: Option<Arc<Mutex<std::sync::mpsc::Receiver<()>>>>,
}

impl SyncDaemonTransport for SyncDaemonPeer {
    fn send_message(&self, seq: u64, msg: &RendererMessage, fds: &[BorrowedFd<'_>]) -> Result<()> {
        if self.killed.load(Ordering::SeqCst) {
            bail!("mock renderer peer closed");
        }
        let mut g = self.inner.lock().unwrap();
        if matches!(msg, RendererMessage::RendererHello { .. }) && self.hold_hello.is_some() {
            g.1.push_back(SyncQueuedReply::HeldHello { seq });
            return Ok(());
        }
        match g.0.handle(msg, fds) {
            MockStep::NoReply => {}
            MockStep::Reply {
                proto_minor,
                msg,
                fds,
            } => {
                g.1.push_back(SyncQueuedReply::Ready(Box::new(RecvEvent::Message {
                    seq,
                    proto_minor,
                    msg: *msg,
                    fds,
                })));
            }
            MockStep::TimedOut => {
                g.1.push_back(SyncQueuedReply::Ready(Box::new(RecvEvent::TimedOut)))
            }
            MockStep::Disconnect => {
                self.killed.store(true, Ordering::SeqCst);
                g.1.push_back(SyncQueuedReply::Ready(Box::new(RecvEvent::PeerClosed)));
            }
        }
        Ok(())
    }

    fn recv_event(&self) -> Result<RecvEvent> {
        let queued = self.inner.lock().unwrap().1.pop_front();
        match queued {
            Some(SyncQueuedReply::Ready(ev)) => Ok(*ev),
            Some(SyncQueuedReply::HeldHello { seq }) => {
                if let Some(hold) = &self.hold_hello {
                    if hold.lock().unwrap().recv().is_err() {
                        self.killed.store(true, Ordering::SeqCst);
                        return Ok(RecvEvent::PeerClosed);
                    }
                }
                if self.killed.load(Ordering::SeqCst) {
                    return Ok(RecvEvent::PeerClosed);
                }
                match self.inner.lock().unwrap().0.hello_reply() {
                    MockStep::Reply {
                        proto_minor,
                        msg,
                        fds,
                    } => Ok(RecvEvent::Message {
                        seq,
                        proto_minor,
                        msg: *msg,
                        fds,
                    }),
                    MockStep::TimedOut => Ok(RecvEvent::TimedOut),
                    MockStep::Disconnect | MockStep::NoReply => {
                        self.killed.store(true, Ordering::SeqCst);
                        Ok(RecvEvent::PeerClosed)
                    }
                }
            }
            None => Ok(RecvEvent::PeerClosed),
        }
    }
}

struct SyncPeerHandle(u32, Arc<AtomicBool>);
impl InProcessDaemonHandle for SyncPeerHandle {
    fn wait_exit(&mut self, _: Duration) -> bool {
        true
    }
    fn kill_and_reap(&mut self) {
        self.1.store(true, Ordering::SeqCst);
    }
    fn id(&self) -> u32 {
        self.0
    }
}

struct ThreadPeerHandle {
    id: u32,
    stop: Arc<seeddesk_wait::Flag>,
    thread: Option<seeddesk_wait::Thread<()>>,
}

impl InProcessDaemonHandle for ThreadPeerHandle {
    fn wait_exit(&mut self, timeout: Duration) -> bool {
        let Some(h) = self.thread.as_ref() else {
            return true;
        };
        if !h
            .wait(&DAEMON_REAP_WATCHDOG.within(timeout))
            .unwrap_or(false)
        {
            return false;
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        true
    }
    fn kill_and_reap(&mut self) {
        self.stop.raise();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
    fn id(&self) -> u32 {
        self.id
    }
}

fn run_socket_mock_daemon(
    ep: SeqpacketEndpoint,
    ring: SealedMemfd,
    behavior: PeerBehavior,
    telemetry: PeerTelemetry,
    stop: Arc<seeddesk_wait::Flag>,
) {
    let hold_frame = behavior.hold_frame.clone();
    let mut state = MockDaemonState::new(ring, behavior, telemetry);
    let wait_end = |fd| {
        let fds = [
            (fd, seeddesk_wait::Interest::Readable),
            (stop.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        seeddesk_wait::first_ready(&fds, &seeddesk_wait::Forever)
    };
    while matches!(wait_end(ep.as_fd()), Ok(Some(0))) {
        let Ok(RecvEvent::Message { seq, msg, fds, .. }) = ep.recv_event(&seeddesk_wait::Now)
        else {
            break;
        };
        if matches!(msg, RendererMessage::SubmitFrame { .. }) {
            if let Some(hold) = &hold_frame {
                if !matches!(wait_end(hold.as_fd()), Ok(Some(0))) {
                    break;
                }
            }
        }
        let borrowed: Vec<_> = fds.iter().map(AsFd::as_fd).collect();
        match state.handle(&msg, &borrowed) {
            MockStep::NoReply => {}
            MockStep::Reply {
                msg: rmsg,
                fds: rfds,
                ..
            } => {
                let rb: Vec<_> = rfds.iter().map(AsFd::as_fd).collect();
                let _ = ep.send_message(seq, &rmsg, &rb);
            }
            MockStep::TimedOut => {
                if state.behavior.advance_on_hang {
                    if matches!(msg, RendererMessage::RendererHello { .. }) {
                        trip_watchdog(WARMUP_THREAD_ANSWER, DAEMON_WARMUP_WATCHDOG);
                        continue;
                    }
                    trip_watchdog(LOOP_FRAME_ANSWER, DAEMON_FRAME_WATCHDOG);
                }
                let fds = [
                    (ep.as_fd(), seeddesk_wait::Interest::Ended),
                    (stop.as_fd(), seeddesk_wait::Interest::Readable),
                ];
                let _ = seeddesk_wait::first_ready(&fds, &seeddesk_wait::Forever);
                break;
            }
            MockStep::Disconnect => break,
        }
    }
}

struct ScriptedLauncher {
    use_socket: bool,
    queue: Arc<Mutex<VecDeque<Peer>>>,
    fallback: Option<Peer>,
    launches: Arc<Mutex<Vec<PathBuf>>>,
    forced_tiers: Arc<Mutex<Vec<Option<Tier>>>>,
    unavailable_tiers: Vec<Tier>,
    next_id: AtomicU32,
}

impl ScriptedLauncher {
    fn new(use_socket: bool, items: Vec<Peer>) -> Self {
        Self {
            use_socket,
            queue: Arc::new(Mutex::new(items.into())),
            fallback: None,
            launches: Arc::new(Mutex::new(Vec::new())),
            forced_tiers: Arc::new(Mutex::new(Vec::new())),
            unavailable_tiers: Vec::new(),
            next_id: AtomicU32::new(1),
        }
    }
    fn sync(items: Vec<Peer>) -> Self {
        Self::new(false, items)
    }
    fn socket(items: Vec<Peer>) -> Self {
        Self::new(true, items)
    }
    fn without_tier(mut self, tier: Tier) -> Self {
        self.unavailable_tiers.push(tier);
        self
    }
    fn with_fallback(mut self, b: PeerBehavior, t: PeerTelemetry) -> Self {
        self.fallback = Some((b, t));
        self
    }
}

impl DaemonLauncher for ScriptedLauncher {
    fn launch(&mut self, binary: &Path, forced_tier: Option<Tier>) -> Result<DaemonConnection> {
        self.launches.lock().unwrap().push(binary.to_path_buf());
        self.forced_tiers.lock().unwrap().push(forced_tier);
        let (mut behavior, telemetry) = self
            .queue
            .lock()
            .unwrap()
            .pop_front()
            .or_else(|| self.fallback.clone())
            .ok_or_else(|| anyhow::anyhow!("no scripted daemon left to launch"))?;
        if let Some(tier) = forced_tier {
            behavior.backend = tier;
            behavior.fail_hello |= self.unavailable_tiers.contains(&tier);
        }
        let ring = SealedMemfd::create("test-scene-ring", SCENE_RING_BYTES, true)?;
        let daemon_ring = SealedMemfd::map_fd(ring.try_clone_fd()?, SCENE_RING_BYTES)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if !self.use_socket {
            let killed = Arc::new(AtomicBool::new(false));
            let hold_hello = behavior.hold_hello.take();
            let state = MockDaemonState::new(daemon_ring, behavior, telemetry);
            let peer = SyncDaemonPeer {
                inner: Mutex::new((state, VecDeque::new())),
                killed: Arc::clone(&killed),
                hold_hello,
            };
            return Ok(DaemonConnection {
                endpoint: DaemonEndpoint::Sync(Box::new(peer)),
                ring,
                lifecycle: DaemonProcessHandle::InProcess(Box::new(SyncPeerHandle(id, killed))),
            });
        }
        let (broker_ep, daemon_ep) = SeqpacketEndpoint::socketpair()?;
        let stop = Arc::new(seeddesk_wait::Flag::new()?);
        let peer_stop = Arc::clone(&stop);
        let name = format!("mock-renderer-{id}");
        let thread = seeddesk_wait::spawn(thread::Builder::new().name(name), move || {
            run_socket_mock_daemon(daemon_ep, daemon_ring, behavior, telemetry, peer_stop);
        })?;
        Ok(DaemonConnection {
            endpoint: DaemonEndpoint::Socket(broker_ep),
            ring,
            lifecycle: DaemonProcessHandle::InProcess(Box::new(ThreadPeerHandle {
                id,
                stop,
                thread: Some(thread),
            })),
        })
    }
}

fn sync_cfg() -> RenderDaemonConfig {
    RenderDaemonConfig {
        preferred_transport: TransportKind::MemfdShm,
        allow_software_vulkan: true,
        color_managed: true,
        ..RenderDaemonConfig::default()
    }
}

fn harness_clock() -> &'static crate::clock::harness::HarnessClock {
    assert!(
        seeddesk_test_seal::is_sealed(),
        "harness_clock() requires seal_test!()"
    );
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    crate::clock::harness::HarnessClock::install(
        DIR.get_or_init(|| tempfile::tempdir().unwrap()).path(),
    )
}

fn trip_watchdog(watchdog: Watchdog, limit: Duration) {
    let clock = harness_clock();
    let guard = seeddesk_test_seal::hang_guard::deadline(crate::compositor::headless::HANG_GUARD);
    assert!(
        clock.still_waiting(watchdog, &|| seeddesk_test_seal::hang_guard::remaining(
            guard
        ))
    );
    clock.advance(limit);
}

fn sealed_cfg() -> RenderDaemonConfig {
    harness_clock();
    sync_cfg()
}

pub(in crate::compositor) fn mock_daemon_importing(
    importable: Vec<DrmFormatModifier>,
) -> (RenderDaemonHost, Arc<AtomicUsize>) {
    mock_daemon_importing_minor(importable, RENDERER_PROTOCOL_MINOR)
}

pub(in crate::compositor) fn mock_daemon_importing_minor(
    importable: Vec<DrmFormatModifier>,
    protocol_minor: u16,
) -> (RenderDaemonHost, Arc<AtomicUsize>) {
    let t = tel();
    let registered = Arc::clone(&t.buffers_counter);
    let b = PeerBehavior::default().with(|b| {
        b.transport = TransportKind::DmaBufSyncFile;
        b.importable_formats = importable;
        b.protocol_minor = protocol_minor;
    });
    let cfg = RenderDaemonConfig {
        allow_software_vulkan: true,
        ..RenderDaemonConfig::default()
    };
    let mut host =
        RenderDaemonHost::with_launcher(cfg, Box::new(ScriptedLauncher::sync(vec![(b, t)])));
    host.start_and_wait(pb("/headless/seeddesk-renderer"))
        .expect("start mock daemon");
    (host, registered)
}

/// A daemon answering for the background of display `output_id`, `width` by
/// `height` pixels, with one plain colour.
pub(in crate::compositor) fn mock_daemon_drawing_backgrounds(
    output_id: u32,
    (width, height): (u32, u32),
    rgba: [u8; 4],
) -> RenderDaemonHost {
    let (mut host, _) = start_single(
        PeerBehavior::default().with(|b| b.background_tag_rgba = rgba),
        "/headless/seeddesk-renderer",
    );
    cfg_out(&mut host, output_id, width, height, 60_000, 100);
    host
}

/// What a [`mock_daemon_drawing_quarters`] was asked.
pub(in crate::compositor) struct AskedBackgrounds {
    /// Frames of every display.
    pub(in crate::compositor) frames: usize,
    /// Swapchains configured for every display.
    pub(in crate::compositor) swapchains: usize,
    /// Display, origin and scale, in the order they were set.
    pub(in crate::compositor) viewports: Vec<(u32, f32, f32, u16)>,
    /// Display and surfaces, for every list of placed surfaces sent.
    pub(in crate::compositor) surfaces: Vec<(u32, Vec<u64>)>,
    /// Whether each frame said that a card shows.
    pub(in crate::compositor) host_cards: Vec<bool>,
}

/// A daemon with no display yet whose backgrounds hold four plain quarters:
/// left upper, right upper, left lower and right lower.
pub(in crate::compositor) fn mock_daemon_drawing_quarters(
    quarters: [[u8; 4]; 4],
) -> (RenderDaemonHost, impl Fn() -> AskedBackgrounds) {
    let t = tel();
    let peer = PeerBehavior::default().with(|b| {
        b.background_quarters = Some(quarters);
        // As on a graphics card without linear FP16 blending.
        b.fp16_linear_verified = false;
    });
    let host = start_with(
        RenderDaemonConfig::default(),
        ScriptedLauncher::sync(vec![(peer, t.clone())]),
        "/headless/seeddesk-renderer",
    );
    (host, move || {
        let log = t.log();
        AskedBackgrounds {
            frames: log.frames,
            swapchains: log.outputs,
            viewports: log.viewports.clone(),
            surfaces: log
                .frame_surfaces
                .iter()
                .map(|(output, _, _, surfaces)| (*output, surfaces.clone()))
                .collect(),
            host_cards: log.host_cards.clone(),
        }
    })
}

/// A daemon drawing into DMA-BUFs no renderer of the broker's can import, and
/// one more swapchain of them, `width` by `height` pixels.
pub(in crate::compositor) fn mock_daemon_drawing_unshowable_dmabufs(
) -> (RenderDaemonHost, impl Fn(u32, u32) -> SwapchainBacking) {
    let (host, _) = start_single(
        PeerBehavior::default().with(|b| {
            b.transport = TransportKind::DmaBufSyncFile;
            b.import_dmabuf_swapchains = true;
        }),
        "/headless/seeddesk-renderer",
    );
    (host, profiles::unshowable_swapchain)
}

/// [`mock_daemon_importing`] whose driver then fails to import `refused`, with
/// how many client buffers it was asked about.
pub(in crate::compositor) fn mock_daemon_refusing(
    importable: Vec<DrmFormatModifier>,
    refused: &[u64],
) -> (RenderDaemonHost, impl Fn() -> usize) {
    let t = tel();
    let b = PeerBehavior::default().with(|b| {
        b.transport = TransportKind::DmaBufSyncFile;
        b.importable_formats = importable;
        b.refuse_client_modifiers = refused.to_vec();
    });
    let host = start_with(
        RenderDaemonConfig {
            allow_software_vulkan: true,
            ..RenderDaemonConfig::default()
        },
        ScriptedLauncher::sync(vec![(b, t.clone())]),
        "/headless/seeddesk-renderer",
    );
    (host, move || t.log().buffer_offers)
}

#[track_caller]
fn start_with(cfg: RenderDaemonConfig, launcher: ScriptedLauncher, bin: &str) -> RenderDaemonHost {
    let mut host = RenderDaemonHost::with_launcher(cfg, Box::new(launcher));
    host.start_and_wait(pb(bin)).unwrap();
    host
}

#[track_caller]
fn start_peers(peers: Vec<Peer>, bin: &str) -> RenderDaemonHost {
    start_with(sync_cfg(), ScriptedLauncher::sync(peers), bin)
}

#[track_caller]
fn start_single(behavior: PeerBehavior, bin: &str) -> (RenderDaemonHost, PeerTelemetry) {
    let t = tel();
    (start_peers(vec![(behavior, t.clone())], bin), t)
}

fn watched_wake(host: &RenderDaemonHost) -> OwnedFd {
    host.frame_wake().unwrap().try_clone_to_owned().unwrap()
}

fn wake_ready(fd: &OwnedFd) -> bool {
    seeddesk_wait::ready(fd, seeddesk_wait::Interest::Readable, &seeddesk_wait::Now).unwrap()
}

fn shape(width: u32, height: u32, refresh_mhz: u32, scale_percent: u16) -> OutputShape {
    OutputShape {
        width,
        height,
        refresh_mhz,
        scale_percent,
        scans_out: true,
    }
}

#[track_caller]
fn cfg_out(host: &mut RenderDaemonHost, id: u32, w: u32, h: u32, hz: u32, scale: u16) {
    let backing = SwapchainBacking::allocate_memfd_shm(w, h, None).unwrap();
    host.configure_output_swapchain(id, shape(w, h, hz, scale), backing)
        .unwrap();
}

#[track_caller]
fn cfg_def(host: &mut RenderDaemonHost, id: u32) {
    cfg_out(host, id, 8, 8, 60_000, 100);
}

fn frame_req(output_id: u32, delta: &[u8]) -> FrameSubmitRequest<'_> {
    FrameSubmitRequest {
        output_id,
        target_present_ns: 1_000_000,
        swapchain_slot: None,
        reshows_displayed: false,
        plane: Normal,
        scene_delta_bytes: delta,
        frame_particles: &[],
        frame_particle_sprites: &[],
        background_rgba: [0.0, 0.0, 0.0, 1.0],
        pointer_pos: [0.0, 0.0],
        pointer_vel: [0.0, 0.0],
        reduce_motion: false,
        high_contrast: false,
        screen_effects_off: false,
        host_card_shown: false,
        background_only: false,
    }
}

fn cap_req(output_id: u32, width: u32, height: u32) -> CaptureRequest<'static> {
    CaptureRequest {
        output_id,
        width,
        height,
        scene_delta_bytes: &[],
        background_rgba: [0.0, 0.0, 0.0, 1.0],
        target_present_ns: 0,
        pointer_pos: [0.0; 2],
        reduce_motion: false,
        high_contrast: false,
        screen_effects_off: false,
        host_card_shown: false,
        composite_desktop: false,
    }
}

fn retained_payload(
    scene_id: u32,
    revision: u64,
    is_full_reset: bool,
    bytes: &[u8],
) -> crate::desktop_protocol::RetainedScenePayload {
    crate::desktop_protocol::RetainedScenePayload {
        scene_id,
        revision,
        is_full_reset,
        has_active_animations: false,
        delta_bytes: Arc::from(bytes),
        chrome_windows: Vec::new(),
    }
}

fn shm_backing(width: u32, height: u32) -> ClientBufferBacking {
    let stride = width * 4;
    ClientBufferBacking::MemfdShm {
        width,
        height,
        stride,
        size_bytes: u64::from(stride * height),
        fourcc: seeddesk_core::renderer_protocol::SHM_ABGR8888_FOURCC,
    }
}

fn shm_backing_for(commit: &ClientShmCommit<'_>) -> ClientBufferBacking {
    ClientBufferBacking::MemfdShm {
        width: commit.width,
        height: commit.height,
        stride: commit.stride,
        size_bytes: commit.pixels.len() as u64,
        fourcc: commit.fourcc,
    }
}

#[track_caller]
fn shm_memfd(name: &str, w: u32, h: u32) -> SealedMemfd {
    SealedMemfd::create(name, (w * h * 4) as usize, true).unwrap()
}

fn reg_shm(
    h: &mut RenderDaemonHost,
    id: u64,
    key: u64,
    surf: u64,
    fd: &SealedMemfd,
    w: u32,
    hgt: u32,
) -> Result<bool> {
    h.register_client_buffer(id, key, surf, shm_backing(w, hgt), vec![fd.try_clone_fd()?])
}

#[track_caller]
fn sub(h: &mut RenderDaemonHost, out: u32) -> FrameOutcome {
    h.submit_frame(frame_req(out, b"scene")).unwrap()
}

#[track_caller]
fn submit_ok(h: &mut RenderDaemonHost, out: u32) -> u32 {
    match sub(h, out) {
        FrameOutcome::Presented { swapchain_slot, .. } => swapchain_slot,
        other => panic!("expected Presented, got {other:?}"),
    }
}

#[track_caller]
fn submit_slot(
    h: &mut RenderDaemonHost,
    out: u32,
    slot: Option<u32>,
    plane: ScenePlaneKind,
    delta: &[u8],
) -> FrameOutcome {
    h.submit_frame(FrameSubmitRequest {
        swapchain_slot: slot,
        plane,
        ..frame_req(out, delta)
    })
    .unwrap()
}

#[track_caller]
fn assert_build(h: &RenderDaemonHost, want: &str) {
    assert_eq!(
        h.active_capabilities().map(|c| c.build_id.as_str()),
        Some(want)
    );
}

#[track_caller]
fn assert_recovering(out: FrameOutcome) {
    assert!(
        matches!(
            out,
            FrameOutcome::DaemonFailed {
                recovering: true,
                ..
            }
        ),
        "{out:?}"
    );
}

#[track_caller]
fn assert_not_running(out: FrameOutcome, rec: bool) {
    assert!(
        matches!(out, FrameOutcome::DaemonFailed { reason: DaemonFailureReason::NotRunning, recovering, .. } if recovering == rec),
        "want NotRunning(recovering={rec}), got {out:?}"
    );
}

#[track_caller]
fn assert_cap_px(out: CaptureOutcome, want: [u8; 4]) -> u64 {
    match out {
        CaptureOutcome::Captured {
            pixels,
            bytes_written,
            ..
        } => {
            assert_eq!(&pixels[0..4], &want);
            bytes_written
        }
        other => panic!("expected Captured, got {other:?}"),
    }
}

fn slot_px(h: &RenderDaemonHost, out: u32, slot: u32, x: u32, y: u32) -> [u8; 4] {
    let m = h.output_swapchain(out).unwrap().memfd_slot(slot).unwrap();
    let i = y as usize * m.stride as usize + x as usize * 4;
    m.memfd.as_slice()[i..i + 4].try_into().unwrap()
}

fn read_fd(fd: &OwnedFd, len: usize) -> Vec<u8> {
    map_fd(fd.as_fd(), len).unwrap().as_slice().to_vec()
}

fn inode(fd: &OwnedFd) -> u64 {
    rustix::fs::fstat(fd).unwrap().st_ino
}

fn staged(name: &str, dir: Option<&str>, trust: Trust) -> (String, Option<String>, Trust) {
    (name.to_owned(), dir.map(str::to_owned), trust)
}

fn restart_single(h: &mut RenderDaemonHost, given_up: &mut Option<PathBuf>, bin: &Path, ok: bool) {
    reload::restart(std::iter::once((1_u32, h, given_up)), bin, |_| ok);
}

fn source_color(premultiplied: bool) -> SourceColorState {
    SourceColorState {
        matrix_3x3: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        decode_luts: None,
        premultiplied,
    }
}

#[track_caller]
fn run_shell_probe(
    name: &str,
    script: &str,
    launch: impl FnOnce(&Path) -> Result<DaemonConnection>,
) -> std::process::ExitStatus {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    seeddesk_atomic_file::write(&path, script.as_bytes()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut conn = launch(&path).unwrap();
    let DaemonProcessHandle::ChildProcess(ref mut child) = conn.lifecycle else {
        panic!("expected ChildProcess")
    };
    seeddesk_wait::child_exit(child, &DAEMON_REAP_WATCHDOG.within(Duration::from_secs(5)))
        .unwrap()
        .expect("probe exited")
}

fn capture_thread_logs() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
    assert!(
        seeddesk_test_seal::is_sealed(),
        "capture_thread_logs() requires seal_test!()"
    );
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Arc::new(Mutex::new(Vec::new()));
    let w = Arc::clone(&buf);
    let sub = tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .without_time()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || Buf(Arc::clone(&w)))
        .finish();
    (buf, tracing::subscriber::set_default(sub))
}

fn logged(buf: &Mutex<Vec<u8>>, event: &str) -> Vec<serde_json::Value> {
    String::from_utf8(buf.lock().unwrap().clone())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|v| v["event"] == event)
        .collect()
}

struct StagedFixture {
    host: RenderDaemonHost,
    memory: Vec<SealedMemfd>,
    candidate: PeerTelemetry,
    launches: Arc<Mutex<Vec<PathBuf>>>,
    restarted_wake: Arc<seeddesk_wait::Wake>,
    restarted: PeerTelemetry,
}

#[track_caller]
fn staged_fixture_with(
    cfg: RenderDaemonConfig,
    candidate: PeerBehavior,
    bare: bool,
) -> StagedFixture {
    let (cand_tel, restarted) = (tel(), tel());
    let restarted_wake = Arc::new(seeddesk_wait::Wake::new().unwrap());
    let cand = PeerBehavior {
        build_id: "candidate".into(),
        ..candidate
    };
    let fb = peer("restarted").with(|b| b.frame_wake = Some(Arc::clone(&restarted_wake)));
    let launcher = ScriptedLauncher::sync(vec![peer("active").tel(), (cand, cand_tel.clone())])
        .with_fallback(fb, restarted.clone());
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(cfg, launcher, BIN_A);
    cfg_def(&mut host, 1);
    let mut memory = Vec::new();
    if !bare {
        host.set_source_color_description(7, source_color(true))
            .unwrap();
        let buf = shm_memfd("staged-client-buffer", 4, 4);
        assert!(reg_shm(&mut host, 9, 9, 30, &buf, 4, 4).unwrap());
        memory.push(buf);
    }
    host.begin_candidate_reload_and_wait(pb(BIN_B)).unwrap();
    assert!(host.has_staged_candidate());
    StagedFixture {
        host,
        memory,
        candidate: cand_tel,
        launches,
        restarted_wake,
        restarted,
    }
}

fn staged_fixture(candidate: PeerBehavior, bare: bool) -> StagedFixture {
    staged_fixture_with(sync_cfg(), candidate, bare)
}

fn abandon_after_release(f: &mut StagedFixture) {
    f.host.release_staged_candidate();
    assert!(f.host.candidate_due());
    f.host.crash_staged_candidate();
    f.host.set_output_viewport(1, 320.0, 0.0, 150).unwrap();
    assert!(!f.host.has_staged_candidate());
}

#[track_caller]
fn assert_abandoned(h: &mut RenderDaemonHost, label: &str) {
    assert!(!h.has_staged_candidate(), "{label}");
    let err = reload::stage(std::iter::once((1_u32, &mut *h)), Path::new(BIN_B), |_| {
        false
    })
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("staged candidate render daemon could not take"),
        "{label}: {err:#}"
    );
    assert_eq!(h.total_failures(), 0, "{label}");
    assert_build(h, "active");
    submit_ok(h, 1);
}

#[track_caller]
fn assert_moves_new(f: &mut StagedFixture, failures: u64) {
    let h = &mut f.host;
    assert!(!h.has_staged_candidate());
    assert!(!h.candidate_due());
    assert!(h.take_candidate_failure().is_none());
    let watched = watched_wake(h);
    assert_not_running(sub(h, 1), true);
    h.wait_for_warmup();
    assert_eq!(f.launches.lock().unwrap().last(), Some(&pb(BIN_B)));
    assert_build(h, "restarted");
    assert!(h.output_swapchain(1).is_some());
    assert_eq!(h.output_viewport(1), Some((320.0, 0.0, 150)));
    submit_ok(h, 1);
    f.restarted_wake.wake().unwrap();
    assert!(wake_ready(&watched));
    assert_eq!(h.total_failures(), failures);
}

#[track_caller]
fn host_showing(behavior: PeerBehavior) -> (RenderDaemonHost, PeerTelemetry, u32) {
    let (mut h, t) = start_single(behavior, BIN_R);
    cfg_out(&mut h, 5, 8, 8, 144_000, 100);
    let shown = submit_ok(&mut h, 5);
    h.mark_slot_queued(5, shown);
    h.mark_slot_displayed(5, shown);
    (h, t, shown)
}

#[track_caller]
fn render_mode_host(
    cfg: RenderDaemonConfig,
    launcher: ScriptedLauncher,
) -> (RenderDaemonHost, SealedMemfd) {
    let mut h = start_with(cfg, launcher, BIN_A);
    cfg_out(&mut h, 1, 8, 8, 144_000, 100);
    let client = shm_memfd("render-mode-client", 4, 4);
    reg_shm(&mut h, 7, 7, 70, &client, 4, 4).unwrap();
    (h, client)
}

#[test]
fn end_to_end_swapchain_frame_submission_idle_reuse_and_canonical_sdr_capture() {
    seeddesk_test_seal::seal_test!();
    let t = tel();
    let p = peer("renderer-v1").with(|b| b.normal_tag_rgba = [255, 0, 0, 255]);
    let mut host = start_with(
        sealed_cfg(),
        ScriptedLauncher::socket(vec![(p, t.clone())]),
        BIN_R,
    );
    let caps = host.active_capabilities().unwrap();
    assert_eq!(
        (caps.backend, caps.transport, caps.fp16_linear_verified),
        (Tier::Cpu, TransportKind::MemfdShm, true)
    );
    assert_eq!(caps.build_id, "renderer-v1");

    let backing = SwapchainBacking::allocate_memfd_shm(32, 24, Some(32 * 4 + 16)).unwrap();
    assert_eq!(
        (backing.slot_count(), backing.transport_kind()),
        (3, TransportKind::MemfdShm)
    );
    host.configure_output_swapchain(1, shape(32, 24, 144_000, 100), backing)
        .unwrap();
    let client = shm_memfd("client-buf", 16, 16);
    reg_shm(&mut host, 42, 42, 100, &client, 16, 16).unwrap();
    let swap_rb = [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]];
    host.set_output_color(
        1,
        OutputColorState {
            linear_mode: true,
            matrix_3x3: swap_rb,
            encode_luts: None,
            opacity: 1.0,
        },
    )
    .unwrap();

    let first = submit_slot(&mut host, 1, Some(0), Normal, b"scene-v1");
    assert!(matches!(
        first,
        FrameOutcome::Presented {
            status: FrameStatus::Rendered,
            reused_idle_frame: false,
            swapchain_slot: 0,
            ..
        }
    ));
    assert_eq!(slot_px(&host, 1, 0, 5, 5), [0, 0, 255, 255]);
    let idle = submit_slot(&mut host, 1, Some(0), Normal, &[]);
    assert!(
        matches!(idle, FrameOutcome::Presented { status: FrameStatus::ReusedIdle, reused_idle_frame: true, ref damage, .. } if damage.is_empty())
    );
    assert_eq!(
        assert_cap_px(
            host.submit_capture(cap_req(1, 32, 24)).unwrap(),
            [255, 0, 0, 255]
        ),
        32 * 24 * 4
    );
    host.release_client_buffer(42).unwrap();
    host.shutdown();
    assert_eq!(t.log().drains, 1);
}

#[test]
fn stalled_daemon_trips_watchdog_timeout_and_recovers_cleanly() {
    seeddesk_test_seal::seal_test!();
    let cfg = sealed_cfg();
    harness_clock().opt_in_watchdog(LOOP_FRAME_ANSWER);
    let stalled = peer("stalled").with(|b| {
        b.hang_on_frame = true;
        b.advance_on_hang = true;
    });
    let healthy = peer("healthy-after-timeout").with(|b| b.normal_tag_rgba = [42, 180, 99, 255]);
    let mut host = start_with(
        cfg,
        ScriptedLauncher::socket(vec![stalled.tel(), healthy.tel()]),
        BIN_R,
    );
    cfg_out(&mut host, 1, 16, 16, 120_000, 100);
    let out = submit_slot(&mut host, 1, Some(0), Normal, b"stall");
    assert!(
        matches!(out, FrameOutcome::DaemonFailed { reason: DaemonFailureReason::WatchdogTimeout { limit }, recovering: true, .. } if limit == DAEMON_FRAME_WATCHDOG)
    );
    host.wait_for_warmup();
    assert!(matches!(
        submit_slot(&mut host, 1, Some(1), Normal, b"ok"),
        FrameOutcome::Presented {
            swapchain_slot: 1,
            ..
        }
    ));
    assert_eq!(slot_px(&host, 1, 1, 1, 1), [42, 180, 99, 255]);
    assert_build(&host, "healthy-after-timeout");
}

#[test]
fn kernel_waits_timing_out_never_end_a_frames_answer() {
    seeddesk_test_seal::seal_test!();
    let timed_out = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let b = PeerBehavior::default().with(|b| b.hold_frame = Some(Arc::clone(&timed_out)));
    let mut host = start_with(sealed_cfg(), ScriptedLauncher::socket(vec![b.tel()]), BIN_R);
    cfg_def(&mut host, 1);
    kernel_wait::end_at_once(64, Arc::clone(&timed_out));
    submit_ok(&mut host, 1);
    assert!(timed_out.is_raised());
    assert_eq!(host.total_failures(), 0);
}

#[test]
fn time_a_request_waits_for_room_never_counts_against_its_answer() {
    seeddesk_test_seal::seal_test!();
    struct EndpointOnly;
    impl InProcessDaemonHandle for EndpointOnly {
        fn wait_exit(&mut self, _: Duration) -> bool {
            true
        }
        fn kill_and_reap(&mut self) {}
    }
    const SEND_ANSWER: Watchdog = Watchdog::named("renderer_protocol.send");
    let clock = harness_clock();
    clock.opt_in_watchdog(LOOP_FRAME_ANSWER);
    let (broker, daemon) = SeqpacketEndpoint::socketpair().unwrap();
    let conn = DaemonConnection {
        endpoint: DaemonEndpoint::Socket(broker),
        ring: SealedMemfd::create("backpressure-ring", SCENE_RING_BYTES, true).unwrap(),
        lifecycle: DaemonProcessHandle::InProcess(Box::new(EndpointOnly)),
    };
    let mut inst = DaemonInstance::new(pb(BIN_R), conn);
    let filler = seeddesk_core::renderer_protocol::encode_renderer_frame(
        1,
        &RendererMessage::Ping { nonce: 0 },
    )
    .unwrap();
    while rustix::net::send(
        inst.conn.endpoint.as_socket_fd(),
        &filler,
        rustix::net::SendFlags::DONTWAIT,
    )
    .is_ok()
    {}
    let wd = sealed_cfg().frame_watchdog;
    let syncing = seeddesk_wait::spawn(thread::Builder::new().name("bp-sync".into()), move || {
        let r = inst.sync_ring(wd);
        (inst, r)
    })
    .unwrap();
    let guard = seeddesk_test_seal::hang_guard::deadline(crate::compositor::headless::HANG_GUARD);
    let bound = || seeddesk_test_seal::hang_guard::remaining(guard);
    assert!(clock.still_waiting(SEND_ANSWER, &bound));
    clock.advance(2 * DAEMON_FRAME_WATCHDOG);
    let (seq, nonce) = loop {
        match daemon.recv_event(&bound).unwrap() {
            RecvEvent::Message {
                seq,
                msg: RendererMessage::Ping { nonce },
                ..
            } if nonce != 0 => break (seq, nonce),
            RecvEvent::Message { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    };
    assert!(clock.still_waiting(LOOP_FRAME_ANSWER, &bound));
    daemon
        .send_message(seq, &RendererMessage::Pong { nonce }, &[])
        .unwrap();
    syncing.join().unwrap().1.unwrap();
}

#[test]
fn default_warmup_watchdog_accommodates_cold_driver_init_while_hung_hello_preserves_active() {
    seeddesk_test_seal::seal_test!();
    let d = RenderDaemonConfig::default();
    assert_eq!(
        (d.warmup_watchdog.limit, d.frame_watchdog.limit),
        (DAEMON_WARMUP_WATCHDOG, DAEMON_FRAME_WATCHDOG)
    );
    assert!(DAEMON_WARMUP_WATCHDOG >= Duration::from_secs(10));
    assert!(
        DAEMON_WARMUP_WATCHDOG
            < crate::compositor::headless::generations::SERVICE_WATCHDOG_INTERVAL / 2
    );
    assert_eq!(DAEMON_FRAME_WATCHDOG, Duration::from_millis(250));

    let cfg = sealed_cfg();
    harness_clock().opt_in_watchdog(WARMUP_THREAD_ANSWER);
    let hung = peer("daemon-b-hung").with(|b| {
        b.hang_on_hello = true;
        b.advance_on_hang = true;
    });
    let mut host = start_with(
        cfg,
        ScriptedLauncher::socket(vec![peer("daemon-a").tel(), hung.tel()]),
        BIN_A,
    );
    let err = host.begin_candidate_reload_and_wait(pb(BIN_B)).unwrap_err();
    assert!(format!("{err:#}").contains(&format!(
        "RendererHello failed: WatchdogTimeout {{ limit: {DAEMON_WARMUP_WATCHDOG:?} }}"
    )));
    assert_build(&host, "daemon-a");
}

#[test]
fn restart_logging_records_only_started_restarts_and_preserves_host_state() {
    seeddesk_test_seal::seal_test!();
    use super::super::render_mode::RenderMode;
    const EV: &str = "render_daemon_restarting_on_new_renderer";

    // 1. Device without candidate restarts on next frame, logged once; slot & wake survive.
    let (logs, guard) = capture_thread_logs();
    let wake = Arc::new(seeddesk_wait::Wake::new().unwrap());
    let fb = peer("new-renderer").with(|b| b.frame_wake = Some(Arc::clone(&wake)));
    let launcher = ScriptedLauncher::sync(vec![def_peer()]).with_fallback(fb, tel());
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    cfg_def(&mut host, 1);
    let shown = submit_ok(&mut host, 1);
    host.mark_slot_displayed(1, shown);
    let watched = watched_wake(&host);
    restart_single(&mut host, &mut None, Path::new(BIN_B), true);
    assert!(logged(&logs, EV).is_empty());
    assert_not_running(sub(&mut host, 1), true);
    let evs = logged(&logs, EV);
    assert_eq!(
        (
            evs.len(),
            evs[0]["device"].as_str(),
            evs[0]["binary"].as_str()
        ),
        (1, Some(""), Some(BIN_B))
    );
    host.wait_for_warmup();
    assert_eq!(logged(&logs, EV).len(), 1);
    assert_eq!(launches.lock().unwrap().last(), Some(&pb(BIN_B)));
    assert_build(&host, "new-renderer");
    assert_eq!(host.scanout_slots(1).0, Some(shown));
    submit_ok(&mut host, 1);
    wake.wake().unwrap();
    assert!(wake_ready(&watched));
    assert_eq!(host.total_failures(), 0);
    drop((host, guard));

    // 2. Old respawn abandoned for new renderer blames no theme; logs once restart warmup starts.
    let (logs, guard) = capture_thread_logs();
    let (old_resp, rel) = held("old-respawn");
    let restarted = tel();
    let launcher = ScriptedLauncher::sync(vec![
        def_peer(),
        old_resp.with(|b| b.fail_ping = true).tel(),
    ])
    .with_fallback(peer("new-renderer"), restarted.clone());
    let launches = Arc::clone(&launcher.launches);
    let cfg = RenderDaemonConfig {
        device: "card-under-test".into(),
        ..sync_cfg()
    };
    let mut host = start_with(cfg, launcher, BIN_A);
    cfg_def(&mut host, 1);
    host.stage_theme_bundle("paper", None, Trust::BuiltIn)
        .unwrap();
    submit_ok(&mut host, 1);
    host.crash_active();
    assert!(host.set_output_viewport(1, 320.0, 0.0, 150).is_err());
    assert!(host.daemon_warming());
    host.restart_on(pb(BIN_B));
    assert!(!host.poll_warmup());
    assert!(logged(&logs, EV).is_empty());
    rel.send(()).unwrap();
    host.wait_for_warmup();
    let evs = logged(&logs, EV);
    assert_eq!(
        (
            evs.len(),
            evs[0]["device"].as_str(),
            evs[0]["binary"].as_str()
        ),
        (1, Some("card-under-test"), Some(BIN_B))
    );
    assert_eq!(*launches.lock().unwrap(), [BIN_A, BIN_A, BIN_B].map(pb));
    assert_build(&host, "new-renderer");
    assert_eq!(
        host.active_theme_bundle().map(|t| t.theme_name.as_str()),
        Some("paper")
    );
    assert_eq!(
        restarted.log().staged_themes,
        vec![staged("paper", None, Trust::BuiltIn)]
    );
    drop((host, guard));

    // 3. Waiting restart dropped by broker render mode starts no daemon and logs nothing.
    let (logs, _guard) = capture_thread_logs();
    let (held_peer, rel) = held("daemon-a");
    let launcher = ScriptedLauncher::sync(vec![def_peer(), held_peer.tel()])
        .with_fallback(PeerBehavior::default(), tel());
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    cfg_def(&mut host, 1);
    host.crash_active();
    assert!(host.set_output_viewport(1, 320.0, 0.0, 150).is_err());
    assert!(host.daemon_warming());
    host.restart_on(pb(BIN_B));
    assert!(!host.poll_warmup());
    host.apply_render_mode(RenderMode::Broker, pb(BIN_A));
    rel.send(()).unwrap();
    host.wait_for_warmup();
    assert!(!host.is_running());
    assert!(logged(&logs, EV).is_empty());
    assert_eq!(*launches.lock().unwrap(), [BIN_A, BIN_A].map(pb));
}

#[test]
fn subprocess_launcher_clears_cloexec_only_on_renderer_and_ring_fds() {
    let secret = SealedMemfd::create("broker-private-fd", 4096, true).unwrap();
    let raw = secret.fd().as_raw_fd();
    // descriptor-path: in-process child shell probe inspects its own /proc/self/fd table to verify FD_CLOEXEC hygiene
    let fd_dir = "/proc/self/fd";
    let script = format!("#!/bin/sh\nset -eu\ntest -e \"{fd_dir}/$2\"\ntest -e \"{fd_dir}/$4\"\nif [ -e \"{fd_dir}/{raw}\" ]; then exit 42; fi\nexit 0\n");
    let status = run_shell_probe("probe-fd-hygiene.sh", &script, |p| {
        spawn_renderer_subprocess(p, &[])
    });
    assert!(status.success(), "FD hygiene probe failed: {status}");
    drop(secret);
}

#[test]
fn the_subprocess_launcher_passes_the_forced_tier_flag() {
    assert!(renderer_tier_args(None).is_empty());
    for tier in Tier::ALL {
        assert_eq!(
            renderer_tier_args(Some(tier)),
            vec![RENDER_TIER_FLAG.to_owned(), tier.word().to_owned()]
        );
    }
    let script = format!("#!/bin/sh\ntest \"$#\" -eq 6 || exit 41\ntest \"$5\" = {RENDER_TIER_FLAG} || exit 42\ntest \"$6\" = gles || exit 43\nexit 0\n");
    let status = run_shell_probe("probe-tier-flag.sh", &script, |p| {
        SubprocessDaemonLauncher.launch(p, Some(Tier::Gles3))
    });
    assert!(status.success(), "forced tier probe failed: {status}");
}

#[test]
fn dmabuf_swapchain_wire_packing_adjusts_multi_slot_fd_indices() {
    let slots = (0..3)
        .map(|i| {
            let fd = SealedMemfd::create(&format!("dmabuf-sim-{i}"), 4096, true).unwrap();
            DmaBufSlotBacking {
                width: 1920,
                height: 1080,
                fourcc: u32::from_le_bytes(*b"XR24"),
                modifier: 0,
                planes: vec![DmaBufPlaneDesc {
                    fd_index: 0,
                    offset: 0,
                    stride: 1920 * 4,
                }],
                fds: vec![fd.try_clone_fd().unwrap()],
                _gbm_bo: None,
                framebuffer: None,
            }
        })
        .collect();
    let backing = SwapchainBacking::from_dmabuf_slots(slots, true).unwrap();
    let (wire_slots, wire_fds) = backing.to_wire().unwrap();
    assert_eq!((wire_slots.len(), wire_fds.len()), (3, 3));
    for (i, slot) in wire_slots.iter().enumerate() {
        assert!(
            matches!(slot, SwapchainSlotDesc::DmaBuf { planes, .. } if planes[0].fd_index == i as u32)
        );
    }
}

#[test]
fn direct_scanout_policy_bypasses_fullscreen_vrr_tearing_media_and_blocks_overlays_effects_lock() {
    use DirectScanoutBlockReason as R;
    let base = DirectScanoutCandidate {
        single_fullscreen_surface: true,
        surface_opaque: true,
        scanout_plane_compatible: true,
        ..DirectScanoutCandidate::default()
    };
    assert!(!DirectScanoutPolicy::should_bypass_renderer(&base));
    assert_eq!(
        DirectScanoutPolicy::evaluate(&base),
        DirectScanoutDecision::Composite(R::NoBypassTrigger)
    );
    let triggers: [fn(&mut DirectScanoutCandidate); 3] = [
        |c| c.vrr_active = true,
        |c| c.tearing_active = true,
        |c| c.zero_composition_fullscreen_media = true,
    ];
    for set_trigger in triggers {
        let mut c = base;
        set_trigger(&mut c);
        assert!(DirectScanoutPolicy::should_bypass_renderer(&c));
    }
    type Blocker = (fn(&mut DirectScanoutCandidate), R);
    let blocked: [Blocker; 8] = [
        (|c| c.exclusive_plane_active = true, R::ExclusivePlaneActive),
        (|c| c.has_overlay_elements = true, R::OverlayPresent),
        (|c| c.screen_effect_active = true, R::ScreenEffectActive),
        (|c| c.magnification_active = true, R::MagnificationActive),
        (
            |c| c.output_color_requires_composition = true,
            R::OutputColorRequiresComposition,
        ),
        (|c| c.surface_opaque = false, R::SurfaceNotOpaque),
        (
            |c| c.scanout_plane_compatible = false,
            R::BufferIncompatibleWithScanout,
        ),
        (
            |c| c.mirrored_or_incompatible_transform = true,
            R::MirroredOrIncompatibleTransform,
        ),
    ];
    for (blocker, want) in blocked {
        let mut c = DirectScanoutCandidate {
            vrr_active: true,
            ..base
        };
        blocker(&mut c);
        assert_eq!(
            DirectScanoutPolicy::evaluate(&c),
            DirectScanoutDecision::Composite(want)
        );
    }
}

#[test]
fn scanout_format_negotiation_and_gbm_attempts() {
    use Fourcc::{Argb8888 as Argb, Xrgb8888 as Xrgb};
    const BL_A: u64 = 0x0300_0000_0060_6015;
    const BL_B: u64 = 0x0300_0000_0060_6014;
    const OTHER: u64 = 0x0100_0000_0000_0001;
    const LIN: u64 = 0;
    const INV: u64 = 0x00ff_ffff_ffff_ffff;
    let pfmt = |code, m| smithay::backend::allocator::Format {
        code,
        modifier: Modifier::from(m),
    };
    let imp = |&(c, m, r): &(Fourcc, u64, bool)| DrmFormatModifier {
        fourcc: c as u32,
        modifier: m,
        plane_count: 1,
        renderable: r,
        sampleable: None,
    };
    let nv: Vec<_> = [Argb, Xrgb]
        .into_iter()
        .flat_map(|c| [INV, LIN, BL_A, BL_B].map(move |m| pfmt(c, m)))
        .collect();
    let leg = vec![pfmt(Argb, INV)];

    struct Case {
        name: &'static str,
        legacy: bool,
        req_lin: bool,
        rend: &'static [(Fourcc, u64, bool)],
        want: Option<(Fourcc, &'static [u64], bool, bool)>,
    }
    const CASES: &[Case] = &[
        Case {
            name: "nv",
            legacy: false,
            req_lin: false,
            rend: &[
                (Argb, BL_B, true),
                (Argb, LIN, true),
                (Argb, BL_A, true),
                (Xrgb, BL_A, false),
            ],
            want: Some((Argb, &[BL_A, BL_B], true, false)),
        },
        Case {
            name: "lin",
            legacy: false,
            req_lin: true,
            rend: &[(Argb, BL_A, true), (Argb, LIN, true)],
            want: Some((Argb, &[], true, false)),
        },
        Case {
            name: "xrgb",
            legacy: false,
            req_lin: false,
            rend: &[(Argb, OTHER, true), (Xrgb, BL_B, true)],
            want: Some((Xrgb, &[BL_B], false, false)),
        },
        Case {
            name: "e1",
            legacy: false,
            req_lin: false,
            rend: &[(Argb, OTHER, true)],
            want: None,
        },
        Case {
            name: "e2",
            legacy: false,
            req_lin: false,
            rend: &[],
            want: None,
        },
        Case {
            name: "e3",
            legacy: false,
            req_lin: true,
            rend: &[(Argb, BL_A, true)],
            want: None,
        },
        Case {
            name: "leg-lin",
            legacy: true,
            req_lin: false,
            rend: &[(Argb, BL_A, true), (Argb, LIN, true)],
            want: Some((Argb, &[], true, false)),
        },
        Case {
            name: "leg-imp",
            legacy: true,
            req_lin: false,
            rend: &[(Argb, INV, true)],
            want: Some((Argb, &[], false, true)),
        },
    ];
    let base = GbmBufferFlags::SCANOUT | GbmBufferFlags::RENDERING;
    for c in CASES {
        let plane = if c.legacy { leg.clone() } else { nv.clone() };
        let rend: Vec<_> = c.rend.iter().map(imp).collect();
        let got = negotiate_scanout_formats(plane, &rend, c.req_lin);
        match c.want {
            None => assert!(
                got.is_empty() && gbm_allocation_attempts(&got, SCANOUT_SWAPCHAIN_FLAGS).is_empty(),
                "{}",
                c.name
            ),
            Some((fourcc, opt, linear, implicit)) => {
                let opt_m: Vec<_> = opt.iter().copied().map(Modifier::from).collect();
                assert_eq!(
                    got,
                    vec![ScanoutFormatCandidate {
                        fourcc,
                        optimal_modifiers: opt_m.clone(),
                        linear,
                        implicit
                    }],
                    "{}",
                    c.name
                );
                let att = gbm_allocation_attempts(&got, SCANOUT_SWAPCHAIN_FLAGS);
                if c.name == "nv" {
                    let lin = vec![Modifier::Linear];
                    let exp = vec![
                        GbmAllocationAttempt {
                            fourcc,
                            modifiers: opt_m,
                            flags: base,
                            linear: false,
                        },
                        GbmAllocationAttempt {
                            fourcc,
                            modifiers: lin.clone(),
                            flags: base,
                            linear: true,
                        },
                        GbmAllocationAttempt {
                            fourcc,
                            modifiers: lin,
                            flags: base | GbmBufferFlags::LINEAR,
                            linear: true,
                        },
                    ];
                    assert_eq!(att, exp);
                } else if c.req_lin {
                    assert!(att
                        .iter()
                        .all(|a| a.linear && a.modifiers == [Modifier::Linear]));
                } else if implicit {
                    assert_eq!(att[0].modifiers, vec![Modifier::Invalid]);
                }
            }
        }
    }
}

#[test]
fn the_ring_writer_places_slices_only_over_bytes_already_read() {
    let mut ring = RingWriter::new(SCENE_RING_DATA_START + 100);
    let a = ring.place(40).unwrap();
    ring.claim(1, a, 40);
    let b = ring.place(40).unwrap();
    ring.claim(2, b, 40);
    assert_eq!(
        (a, b, ring.place(30), ring.fits_all([10, 30])),
        (64, 104, None, false)
    );
    ring.answered(1);
    assert_eq!(ring.place(30), Some(SCENE_RING_DATA_START));
    ring.claim(3, SCENE_RING_DATA_START, 30);
    assert_eq!((ring.place(10), ring.place(11)), (Some(94), None));
    ring.answered(3);
    assert!(!ring.has_unread());
    assert_eq!(
        (ring.place(100), ring.place(101)),
        (Some(SCENE_RING_DATA_START), None)
    );
}

#[test]
fn retained_scene_stream_history_reset_requests_epochs_and_dedup() {
    let pay = |rev, reset| retained_payload(1, rev, reset, &[rev as u8; 16]);
    let revs = |p: PendingSceneDeltas| match p {
        PendingSceneDeltas::Deltas(d) => d
            .iter()
            .map(|e| (e.payload.revision, e.payload.is_full_reset))
            .collect::<Vec<_>>(),
        other => panic!("expected Deltas, got {other:?}"),
    };

    let mut h = RetainedSceneStreamHistory::default();
    assert!(h.request_visible_reset() && !h.request_visible_reset() && h.visible_reset_requested());
    assert!(h.request_capture_reset() && !h.request_capture_reset());
    assert!(!h.record(Normal, false, &retained_payload(1, 3, true, &[0; 4])));
    assert!(
        !h.visible_reset_requested() && h.capture_reset_requested() && h.request_visible_reset()
    );

    let mut d = RetainedSceneStreamHistory::default();
    let ra = retained_payload(1, 1, true, &[0xAA; 64]);
    assert!(!d.record(Normal, false, &ra));
    let ep1 = d.stamp(Normal, false, 1, 1);
    assert!(!d.record(Normal, false, &ra.clone()) && d.stamp(Normal, false, 1, 1) == ep1);
    assert!(matches!(
        d.pending_for_daemon(Normal, false, 1, Some(ep1)),
        PendingSceneDeltas::UpToDate
    ));
    let rb = crate::desktop_protocol::RetainedScenePayload {
        delta_bytes: Arc::from(vec![0xBB; 64]),
        ..ra
    };
    assert!(!d.record(Normal, false, &rb) && d.stamp(Normal, false, 1, 1) != ep1);
    assert!(
        matches!(d.pending_for_daemon(Normal, false, 1, Some(ep1)), PendingSceneDeltas::Deltas(v) if v.len() == 1 && v[0].payload.delta_bytes[0] == 0xBB)
    );

    let mut r = RetainedSceneStreamHistory::default();
    for rev in 1..=7 {
        assert!(!r.record(Normal, false, &pay(rev, rev == 1)));
    }
    let (gpu_a, gpu_b) = (r.stamp(Normal, false, 1, 5), r.stamp(Normal, false, 1, 7));
    for rev in 1..=7 {
        assert!(!r.record(Normal, false, &pay(rev, rev == 1)));
    }
    let all7: Vec<_> = (1..=7).map(|x| (x, x == 1)).collect();
    assert_eq!(
        revs(r.pending_for_daemon(Normal, false, 1, Some(gpu_a))),
        all7
    );
    assert_eq!(
        revs(r.pending_for_daemon(Normal, false, 1, Some(gpu_b))),
        all7
    );
    let gpu_a = r.stamp(Normal, false, 1, 7);
    r.prune_applied(Normal, false, 1, gpu_a.min(gpu_b));
    assert_eq!(r.queued(Normal, false, 1), 7);
    assert!(matches!(
        r.pending_for_daemon(Normal, false, 1, Some(gpu_a)),
        PendingSceneDeltas::UpToDate
    ));
    r.prune_applied(Normal, false, 1, gpu_a);
    assert!(!r.record(Normal, false, &pay(8, false)));
    assert!(matches!(
        r.pending_for_daemon(Normal, false, 1, Some(gpu_b)),
        PendingSceneDeltas::NeedsFullReset
    ));
    assert_eq!(
        revs(r.pending_for_daemon(Normal, false, 1, Some(gpu_a))),
        vec![(8, false)]
    );

    let (mut host, _) = start_single(PeerBehavior::default(), BIN_A);
    host.record_applied_scene_revision(Normal, false, 1, gpu_b);
    assert_eq!(host.applied_scene_revision(Normal, false, 1), Some(gpu_b));
    assert_ne!(
        host.applied_scene_revision(Normal, false, 1),
        Some(r.stamp(Normal, false, 1, 7))
    );
}

fn unchanged_req(output_id: u32, reshows_displayed: bool) -> FrameSubmitRequest<'static> {
    FrameSubmitRequest {
        reshows_displayed,
        ..frame_req(output_id, &[])
    }
}

fn unknown_commit(pixels: &[u8]) -> ClientShmCommit<'_> {
    ClientShmCommit {
        surface: None,
        width: 4,
        height: pixels.len() as u32 / 16,
        stride: 16,
        fourcc: seeddesk_core::renderer_protocol::SHM_ARGB8888_FOURCC,
        pixels,
        commit: 0,
        changed_since: &|_| None,
    }
}

#[track_caller]
fn commit_shm_d(h: &mut RenderDaemonHost, surf: u64, id: u64, c: &ClientShmCommit<'_>) -> OwnedFd {
    let fd = h.stage_client_shm_upload(surf, id, c).unwrap();
    let kept = fd.try_clone().unwrap();
    assert!(h
        .register_client_buffer(id, id, surf, shm_backing_for(c), vec![fd])
        .unwrap());
    kept
}

#[track_caller]
fn commit_shm(h: &mut RenderDaemonHost, surf: u64, id: u64, pixels: &[u8]) -> OwnedFd {
    commit_shm_d(h, surf, id, &unknown_commit(pixels))
}

struct ShmClient {
    pixels: Vec<u8>,
    history: Vec<Vec<PixelRect>>,
    surface: Option<ObjectId>,
    buffer_id: u64,
}

impl ShmClient {
    const W: u32 = 24;
    const H: u32 = 16;
    const STRIDE: u32 = Self::W * 4 + 8;
    const BYTES: usize = (Self::STRIDE * Self::H) as usize;
    const SURFACE: u64 = 7;

    fn new() -> Self {
        Self {
            pixels: vec![0x11; Self::BYTES],
            history: Vec::new(),
            surface: Some(ObjectId::null()),
            buffer_id: 0,
        }
    }

    fn draw(&mut self, rects: &[PixelRect], val: u8) {
        for r in rects {
            for y in r.y..r.y + r.height {
                let s = (y * Self::STRIDE + r.x * 4) as usize;
                self.pixels[s..s + r.width as usize * 4].fill(val);
            }
        }
        self.history.push(rects.to_vec());
    }

    fn commit<R>(&mut self, with: impl FnOnce(u64, &ClientShmCommit<'_>) -> R) -> R {
        self.buffer_id += 1;
        let commits = self.history.len() as u64;
        let history = &self.history;
        let c = ClientShmCommit {
            surface: self.surface.clone(),
            width: Self::W,
            height: Self::H,
            stride: Self::STRIDE,
            fourcc: seeddesk_core::renderer_protocol::SHM_ARGB8888_FOURCC,
            pixels: &self.pixels,
            commit: commits,
            changed_since: &|since| {
                let m = commits.checked_sub(since).filter(|m| *m <= 4)?;
                Some(history[(commits - m) as usize..].concat())
            },
        };
        with(self.buffer_id, &c)
    }

    fn upload(&mut self, h: &mut RenderDaemonHost) -> OwnedFd {
        self.commit(|id, c| commit_shm_d(h, Self::SURFACE, id, c))
    }

    fn rows(px: &[u8]) -> Vec<&[u8]> {
        px.chunks(Self::STRIDE as usize)
            .map(|r| &r[..Self::W as usize * 4])
            .collect()
    }
}

#[derive(Default)]
struct ShmTexture {
    buffer_id: Option<u64>,
    pixels: Vec<u8>,
    read: usize,
}

impl ShmTexture {
    fn follow(&mut self, t: &PeerTelemetry) {
        let log = t.log();
        for (id, damage, px) in &log.buffer_damage[self.read..] {
            match damage {
                Some(d) if Some(d.base_buffer_id) == self.buffer_id => {
                    for r in &d.rects {
                        for y in r.y..r.y + r.height {
                            let s = (y * ShmClient::STRIDE + r.x * 4) as usize;
                            let e = s + r.width as usize * 4;
                            self.pixels[s..e].copy_from_slice(&px[s..e]);
                        }
                    }
                }
                _ => self.pixels.clone_from(px),
            }
            self.buffer_id = Some(*id);
        }
        self.read = log.buffer_damage.len();
    }
}

fn shm_copied(h: &RenderDaemonHost) -> u64 {
    h.client_shm_uploads
        .get(&ShmClient::SURFACE)
        .map_or(0, |p| p.copied_bytes)
}

struct ApprovalHome(tempfile::TempDir);

impl ApprovalHome {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let dir = seeddesk_core::renderer_protocol::asset_theme_bundle_dir(
            home.path(),
            "demo",
            "neon",
            THEME_COMMIT,
            false,
        );
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join(seeddesk_core::renderer_protocol::ASSET_THEME_BUNDLE_MANIFEST_FILE);
        use seeddesk_ui::appearance::theme::repository::{catalogue_path, RepositoryThemes};
        let package = crate::compositor::test_theme_package(THEME_COMMIT);
        seeddesk_atomic_file::write(manifest, serde_json::to_vec(&package.theme).unwrap()).unwrap();
        let catalogue = RepositoryThemes {
            themes: vec![package],
            ..Default::default()
        };
        let path = catalogue_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, catalogue.to_bytes().unwrap()).unwrap();
        std::fs::create_dir_all(home.path().join(".config/seeddesk")).unwrap();
        Self(home)
    }

    fn grant(&self) -> Trust {
        use seeddesk_asset_approvals::{
            capabilities::{
                ThemePermission::{ReadPointer, RunModule},
                ThemePermissions,
            },
            theme_permissions::{self, ThemeDecision, ThemeGrants, ThemeRequest, ThemeSource},
            RepositoryName,
        };
        use seeddesk_core::renderer_protocol::{ThemeBundlePermissions, ThemeRepositoryAuthority};
        let digest = crate::compositor::test_theme_package(THEME_COMMIT)
            .request
            .unwrap()
            .source_sha256;
        let request = ThemeRequest {
            id: "neon".into(),
            source: ThemeSource::External {
                repository: RepositoryName::parse("demo").unwrap(),
                commit: THEME_COMMIT.into(),
                sha256: digest.clone(),
                approved_unix_ms: 1,
            },
            permissions: ThemePermissions([RunModule, ReadPointer].into()),
        };
        let expected = Trust::AssetRepoGranted {
            request_sha256: crate::digest::sha256(&serde_json::to_vec(&request).unwrap()),
            manifest_sha256: seeddesk_ui::appearance::theme::ModuleDigest::parse(&digest)
                .unwrap()
                .bytes(),
            authority: ThemeRepositoryAuthority::External {
                module_sha256: Some([0xab; 32]),
            },
            permissions: ThemeBundlePermissions {
                run_module: true,
                ..Default::default()
            },
        };
        let mut grants = ThemeGrants::default();
        grants
            .replace(ThemeDecision {
                request,
                granted: ThemePermissions([RunModule].into()),
            })
            .unwrap();
        seeddesk_atomic_file::write(
            self.0.path().join(theme_permissions::UNDER_HOME),
            grants.to_bytes().unwrap(),
        )
        .unwrap();
        expected
    }

    fn approve(&self, commit: Option<&str>) -> RepositoryListing {
        use seeddesk_asset_approvals::{
            approvals, theme_modules, Approvals, ApprovedRepository, RepositoryName, RiskLevel,
            ThemeModules,
        };
        let rec = ApprovedRepository::new(
            THEME_COMMIT,
            RiskLevel::IsolatedOffline,
            Default::default(),
            ["neon".to_owned()].into(),
            1,
        )
        .unwrap()
        .with_theme_modules([("neon".to_owned(), "ab".repeat(32))].into())
        .unwrap();
        let app = Approvals {
            repositories: [(RepositoryName::parse("demo").unwrap(), rec)].into(),
        };
        let h = self.0.path();
        seeddesk_atomic_file::write(
            h.join(approvals::APPROVALS_UNDER_HOME),
            approvals::render(&app),
        )
        .unwrap();
        let tm_path = h.join(theme_modules::THEME_MODULES_UNDER_HOME);
        seeddesk_atomic_file::write(tm_path, theme_modules::render(&ThemeModules::of(&app)))
            .unwrap();
        let list = serde_json::json!({"schema": 2, "repositories": [{
            "name": "demo", "url": "https://example.invalid/demo.git",
            "trust": "external", "approved_commit": commit
        }]});
        seeddesk_atomic_file::write(
            h.join(".config/seeddesk/app-repositories.json"),
            list.to_string(),
        )
        .unwrap();
        RepositoryListing::read_with_catalogue(h)
    }

    fn frame(
        &self,
        listing: &RepositoryListing,
        res: &mut Option<ResolvedThemeBundle>,
        h: &mut RenderDaemonHost,
    ) {
        let hint = crate::desktop_protocol::ActiveThemeHint {
            reference: "repository:demo:neon".to_owned(),
            commit: Some(THEME_COMMIT.to_owned()),
            ..Default::default()
        };
        let l = theme_repository_listing(listing, true, Some(&hint));
        assert!(sync_theme_bundle(res, h, self.0.path(), Some(&hint), l));
    }
}

#[test]
fn the_frame_wake_follows_the_active_daemon_through_one_descriptor() {
    let w1 = Arc::new(seeddesk_wait::Wake::new().unwrap());
    let w2 = Arc::new(seeddesk_wait::Wake::new().unwrap());
    let p1 = peer("wakes-then-crashes").with(|b| {
        b.crash_on_frame = Some(1);
        b.frame_wake = Some(Arc::clone(&w1));
    });
    let p2 = peer("respawned").with(|b| b.frame_wake = Some(Arc::clone(&w2)));
    let mut host = start_peers(vec![p1.tel(), p2.tel()], BIN_LKG);
    let watched = watched_wake(&host);
    assert!(!wake_ready(&watched));
    assert!(!host.take_frame_wake());
    w1.wake().unwrap();
    assert!(wake_ready(&watched));
    assert!(host.take_frame_wake());
    assert!(!wake_ready(&watched));

    cfg_def(&mut host, 1);
    assert_recovering(submit_slot(&mut host, 1, Some(0), Normal, b"desktop"));
    host.wait_for_warmup();
    assert_build(&host, "respawned");
    w1.wake().unwrap();
    assert!(!wake_ready(&watched));
    w2.wake().unwrap();
    assert!(wake_ready(&watched));
    assert!(host.take_frame_wake());
    assert!(!wake_ready(&watched));
}

#[test]
fn frame_outcome_slots_fence_cards_and_shown_slot_eligibility() {
    let p = PeerBehavior::default().with(|b| b.render_done_fence = true);
    let (mut host, t) = start_single(p, BIN_R);
    cfg_out(&mut host, 3, 8, 8, 165_000, 100);
    for (req, want) in [(Some(2), 2), (None, 0), (None, 1)] {
        let out = submit_slot(&mut host, 3, req, Normal, b"scene");
        assert!(matches!(
            out,
            FrameOutcome::Presented {
                output_id: 3,
                swapchain_slot,
                render_done_fence: Some(_),
                ..
            } if swapchain_slot == want
        ));
    }
    assert!(host.swapchain_slot_dmabuf(3, 0).is_err());
    assert!(host.swapchain_slot_dmabuf(99, 0).is_err());

    let told = [false, true, false];
    for host_card_shown in told {
        host.submit_frame(FrameSubmitRequest {
            host_card_shown,
            ..frame_req(3, &[])
        })
        .unwrap();
    }
    assert_eq!(t.log().host_cards[3..], told);
    host.shutdown();

    let (mut host, t, shown) = host_showing(PeerBehavior::default());
    let named = |h: &mut RenderDaemonHost, reshows: bool| {
        h.submit_frame(unchanged_req(5, reshows)).unwrap();
        *t.log().shown_slots.last().unwrap()
    };
    assert_eq!(named(&mut host, true), Some(shown));
    assert_eq!(named(&mut host, false), None);
    let queued = submit_ok(&mut host, 5);
    assert_ne!(queued, shown);
    host.mark_slot_queued(5, queued);
    assert_eq!(named(&mut host, true), None);
    host.mark_slot_displayed(5, queued);
    assert_eq!(named(&mut host, true), Some(queued));
    host.clear_scanout_slots(5);
    assert_eq!(named(&mut host, true), None);
    host.mark_slot_queued(5, shown);
    host.mark_slot_displayed(5, shown);
    assert_eq!(named(&mut host, true), Some(shown));
    cfg_def(&mut host, 5);
    assert_eq!(named(&mut host, true), None);
    host.shutdown();
}

#[test]
fn shown_slot_idle_reuse_protocol_validation_and_takeover_first_frame() {
    let p = PeerBehavior::default().with(|b| {
        b.render_done_fence = true;
        b.shown_reply = ShownReply::ShowsAgain;
    });
    let (mut host, t, shown) = host_showing(p);
    let drawn = t.log().frames;
    for _ in 0..5 {
        let out = host.submit_frame(unchanged_req(5, true)).unwrap();
        assert!(matches!(
            out,
            FrameOutcome::Presented {
                swapchain_slot,
                status: FrameStatus::ReusedIdle,
                render_done_fence: None,
                reused_idle_frame: true,
                ..
            } if swapchain_slot == shown
        ));
    }
    assert_eq!(t.log().frames, drawn);
    assert_eq!(host.scanout_slots(5), (Some(shown), None));
    let out = host.submit_frame(unchanged_req(5, false)).unwrap();
    assert!(matches!(
        out,
        FrameOutcome::Presented { swapchain_slot, render_done_fence: Some(_), .. }
            if swapchain_slot != shown
    ));
    host.shutdown();

    let p = PeerBehavior::default().with(|b| b.render_done_fence = true);
    let (mut host, t, shown) = host_showing(p);
    let out = host.submit_frame(unchanged_req(5, true)).unwrap();
    assert!(matches!(
        out,
        FrameOutcome::Presented { swapchain_slot, render_done_fence: Some(_), .. }
            if swapchain_slot != shown
    ));
    assert_eq!(t.log().shown_slots, vec![None, Some(shown)]);
    host.shutdown();

    for reply in [
        ShownReply::WithFence,
        ShownReply::AsDrawn,
        ShownReply::AnotherSlot,
    ] {
        let (mut host, _, _) =
            host_showing(PeerBehavior::default().with(|b| b.shown_reply = reply));
        let out = host.submit_frame(unchanged_req(5, true)).unwrap();
        assert!(
            matches!(
                out,
                FrameOutcome::DaemonFailed {
                    reason: DaemonFailureReason::ProtocolError(_),
                    ..
                }
            ),
            "{reply:?}"
        );
        host.shutdown();
    }

    let StagedFixture { mut host, .. } = staged_fixture(PeerBehavior::default(), true);
    let shown = submit_ok(&mut host, 1);
    host.mark_slot_queued(1, shown);
    host.mark_slot_displayed(1, shown);
    host.commit_candidate_on_vblank().unwrap();
    let out = host.submit_frame(unchanged_req(1, true)).unwrap();
    assert!(matches!(
        out,
        FrameOutcome::Presented { swapchain_slot, status: FrameStatus::Rendered, .. }
            if swapchain_slot != shown
    ));
    host.shutdown();
}

#[test]
fn swapchain_pinning_retired_framebuffers_and_unplug_cleanup() {
    let (mut host, _) = start_single(PeerBehavior::default(), BIN_R);
    cfg_out(&mut host, 5, 8, 8, 144_000, 100);
    assert!(!host.output_uses_dmabuf_framebuffers(5));
    assert!(host.swapchain_slot_framebuffer(5, 0).is_err());

    let s0 = submit_ok(&mut host, 5);
    assert_eq!(s0, 0);
    host.mark_slot_queued(5, s0);
    assert_eq!(host.scanout_slots(5), (None, Some(0)));
    let s1 = submit_ok(&mut host, 5);
    assert_eq!(s1, 1);
    host.mark_slot_displayed(5, s0);
    host.mark_slot_queued(5, s1);
    assert_eq!(host.scanout_slots(5), (Some(0), Some(1)));
    for _ in 0..4 {
        assert_eq!(submit_ok(&mut host, 5), 2);
    }
    host.mark_slot_displayed(5, s1);
    assert_eq!(host.scanout_slots(5), (Some(1), None));
    let s2 = submit_ok(&mut host, 5);
    assert_ne!(s2, 1);
    host.mark_slot_queued(5, s2);
    let s3 = submit_ok(&mut host, 5);
    assert!(s3 != 1 && s3 != s2);

    cfg_out(&mut host, 5, 8, 8, 75_000, 100);
    assert!(host.holds_retired_swapchain(5));
    let q = submit_ok(&mut host, 5);
    host.mark_slot_queued(5, q);
    host.begin_leaving_scanout(5);
    assert_eq!(host.scanout_slots(5), (None, None));
    assert!(host.holds_retired_swapchain(5));
    host.clear_scanout_slots(5);
    assert!(!host.holds_retired_swapchain(5));
    assert_eq!(host.scanout_slots(5), (None, None));

    let shown = submit_ok(&mut host, 5);
    host.mark_slot_queued(5, shown);
    host.mark_slot_displayed(5, shown);
    cfg_out(&mut host, 5, 8, 8, 75_000, 100);
    cfg_out(&mut host, 5, 8, 8, 90_000, 100);
    assert!(host.holds_retired_swapchain(5));
    let landed = submit_ok(&mut host, 5);
    host.mark_slot_queued(5, landed);
    host.mark_slot_displayed(5, landed);
    assert!(!host.holds_retired_swapchain(5));

    cfg_def(&mut host, 6);
    for id in [5, 6] {
        host.set_output_viewport(id, 0.0, 0.0, 100).unwrap();
    }
    host.remove_output_swapchain(5);
    assert!(host.output_swapchain(5).is_none());
    assert!(host.swapchain_generation(5).is_none());
    assert!(host.output_viewport(5).is_none());
    assert!(host.output_swapchain(6).is_some());
    assert!(host.output_viewport(6).is_some());
    host.shutdown();
}

#[test]
fn scene_ring_full_reset_capture_burst_ping_rewind_and_color_tables() {
    use crate::desktop_protocol::MAX_RETAINED_SCENE_DELTA_BYTES as MAX;
    let delta = |rev, tag, len| QueuedRetainedDelta {
        payload: crate::desktop_protocol::RetainedScenePayload {
            delta_bytes: Arc::from(vec![tag; len]),
            ..retained_payload(1, rev, true, &[])
        },
        prev_revision: None,
    };

    let (mut host, t) = start_single(PeerBehavior::default(), BIN_A);
    cfg_def(&mut host, 1);
    submit_ok(&mut host, 1);
    assert!(host.reset_ring_cursor());
    assert!(host
        .apply_scene_deltas(Normal, false, &[delta(1, 0x11, MAX)])
        .unwrap());
    assert!(host
        .apply_scene_deltas(Normal, true, &[delta(1, 0x22, MAX / 2)])
        .unwrap());
    assert!(host
        .apply_scene_deltas(Normal, true, &[delta(2, 0x33, MAX)])
        .unwrap());
    assert!(!host
        .apply_scene_deltas(Normal, true, &[delta(3, 0x55, MAX), delta(4, 0x66, MAX)])
        .unwrap());
    assert!(!host.reset_ring_cursor());
    submit_ok(&mut host, 1);
    let want = [(false, MAX, 0x11), (true, MAX / 2, 0x22), (true, MAX, 0x33)];
    for (got, (wcap, wlen, wb)) in t.log().applied_deltas.iter().zip(want) {
        assert_eq!((got.1, got.3.len()), (wcap, wlen));
        assert!(got.3.iter().all(|&b| b == wb));
    }
    assert!(host.reset_ring_cursor());
    assert!(host
        .apply_scene_deltas(Normal, true, &[delta(2, 0x44, MAX)])
        .unwrap());
    submit_ok(&mut host, 1);
    assert!(host.reset_ring_cursor());

    let half = vec![0x33_u8; 2 * 1024 * 1024];
    let _ = host
        .active
        .as_mut()
        .unwrap()
        .try_write_ring_bytes(&half)
        .unwrap();
    assert!(!host.reset_ring_cursor());
    assert!(host
        .apply_scene_deltas(Normal, false, &[delta(9, 0x77, MAX)])
        .unwrap());
    submit_ok(&mut host, 1);
    assert_eq!(t.log().applied_deltas.last().unwrap().3.len(), MAX);
    host.shutdown();

    let p = PeerBehavior::default().with(|b| b.read_color_tables_on_ping = true);
    let (mut host, t) = start_single(p, BIN_A);
    cfg_def(&mut host, 1);
    let mut expected = Vec::new();
    let samples = seeddesk_core::renderer_protocol::MAX_TRANSFER_LUT_SAMPLES as u16;
    let id_mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for idx in 0..200_u16 {
        let ch = |off: u16| -> Vec<u16> { (0..samples).map(|k| k * 15 + idx + off).collect() };
        let luts = [ch(0), ch(1), ch(2)];
        expected.push(encode_transfer_luts_blob(&[&luts[0], &luts[1], &luts[2]]).unwrap());
        let st = OutputColorState {
            linear_mode: false,
            matrix_3x3: id_mat,
            encode_luts: Some(luts),
            opacity: 1.0,
        };
        host.set_output_color(1, st).unwrap();
    }
    assert!(expected.iter().map(Vec::len).sum::<usize>() > SCENE_RING_BYTES);
    assert!(host.sync_and_rewind_ring().unwrap());
    let log = t.log();
    assert_eq!(log.output_color_tables.len(), expected.len());
    for ((out_id, got), want) in log.output_color_tables.iter().zip(&expected) {
        assert_eq!((*out_id, got), (1, want));
    }
    drop(log);
    assert_eq!(host.total_failures(), 0);
    host.shutdown();
}

#[test]
fn submit_capture_forwards_composited_fields_only_at_or_above_composited_minor() {
    use seeddesk_core::renderer_protocol::RENDERER_CAPTURE_COMPOSITED_MINOR;

    for (minor, expected) in [
        (
            RENDERER_CAPTURE_COMPOSITED_MINOR - 1,
            RecordedCapture {
                composite_desktop: false,
                target_present_ns: 0,
                pointer_pos: [0.0, 0.0],
                reduce_motion: false,
                high_contrast: false,
                screen_effects_off: false,
                host_card_shown: false,
            },
        ),
        (
            RENDERER_CAPTURE_COMPOSITED_MINOR,
            RecordedCapture {
                composite_desktop: true,
                target_present_ns: 9_000_000,
                pointer_pos: [14.0, 28.0],
                reduce_motion: true,
                high_contrast: false,
                screen_effects_off: true,
                host_card_shown: true,
            },
        ),
    ] {
        let t = tel();
        let mut host = start_peers(
            vec![(
                PeerBehavior::default().with(|b| b.protocol_minor = minor),
                t.clone(),
            )],
            BIN_A,
        );
        assert_eq!(host.active_protocol_minor(), Some(minor));
        let outcome = host
            .submit_capture(CaptureRequest {
                output_id: 1,
                width: 16,
                height: 16,
                scene_delta_bytes: &[],
                background_rgba: [0.0, 0.0, 0.0, 1.0],
                target_present_ns: 9_000_000,
                pointer_pos: [14.0, 28.0],
                reduce_motion: true,
                high_contrast: false,
                screen_effects_off: true,
                host_card_shown: true,
                composite_desktop: true,
            })
            .unwrap();
        assert!(matches!(outcome, CaptureOutcome::Captured { .. }));
        assert_eq!(t.log().capture_composited, vec![expected]);
        host.shutdown();
    }
}

#[test]
fn retained_scene_stream_history_preserves_intermediate_deltas_and_recovers_on_respawn() {
    let pay = |rev, reset, tag| retained_payload(1, rev, reset, &[tag; 16]);
    let mut h = RetainedSceneStreamHistory::default();
    assert!(!h.record(Normal, false, &pay(1, true, 0x11)));
    assert!(!h.record(Normal, false, &pay(2, false, 0x22)));
    assert!(!h.record(Normal, false, &pay(4, false, 0x44)));

    let PendingSceneDeltas::Deltas(pending) = h.pending_for_daemon(Normal, false, 1, None) else {
        panic!("expected Deltas");
    };
    let pairs: Vec<_> = pending
        .iter()
        .map(|d| (d.payload.revision, d.prev_revision))
        .collect();
    assert_eq!(pairs, vec![(1, None), (2, Some(1)), (4, Some(2))]);

    let (mut host, t) = start_single(PeerBehavior::default(), BIN_A);
    cfg_def(&mut host, 1);
    assert!(host.apply_scene_deltas(Normal, false, &pending).unwrap());
    submit_ok(&mut host, 1);
    let applied = h.stamp(Normal, false, 1, 4);
    host.record_applied_scene_revision(Normal, false, 1, applied);
    h.prune_applied(Normal, false, 1, applied);

    let got: Vec<_> = t
        .log()
        .applied_deltas
        .iter()
        .map(|d| (d.2, d.3[0]))
        .collect();
    assert_eq!(got, vec![(None, 0x11), (Some(1), 0x22), (Some(2), 0x44)]);

    assert!(!h.record(Normal, false, &pay(5, false, 0x55)));
    let cur = host.applied_scene_revision(Normal, false, 1);
    let PendingSceneDeltas::Deltas(next) = h.pending_for_daemon(Normal, false, 1, cur) else {
        panic!("expected rev 5");
    };
    assert_eq!(
        (next.len(), next[0].payload.revision, next[0].prev_revision),
        (1, 5, Some(4))
    );
    assert!(matches!(
        h.pending_for_daemon(Normal, false, 1, None),
        PendingSceneDeltas::NeedsFullReset
    ));
    host.shutdown();
}

#[test]
fn client_shm_upload_pool_reuse_gpu_pins_resize_and_release() {
    let (mut host, _) = start_single(PeerBehavior::default(), "/bin/renderer");
    let f1 = commit_shm(&mut host, 7, 1, &[1; 64]);
    let f2 = commit_shm(&mut host, 7, 2, &[2; 64]);
    let f3 = commit_shm(&mut host, 7, 3, &[3; 64]);
    assert_eq!(host.client_shm_upload_pool(7), Some((64, 2)));
    assert_ne!(inode(&f1), inode(&f2));
    assert_eq!(inode(&f1), inode(&f3));
    let sealed = SealedMemfd::map_fd(f2.try_clone().unwrap(), 64).unwrap();
    assert!(sealed.is_size_sealed());
    assert_eq!(sealed.as_slice(), [2; 64]);

    let resized = host
        .stage_client_shm_upload(7, 4, &unknown_commit(&[3; 128]))
        .unwrap();
    assert_eq!(host.client_shm_upload_pool(7), Some((128, 1)));
    assert_ne!(inode(&resized), inode(&f1));
    host.stage_client_shm_upload(8, 5, &unknown_commit(&[4; 16]))
        .unwrap();
    host.retain_client_shm_uploads(&BTreeSet::from([8]));
    assert_eq!(host.client_shm_upload_pool(7), None);
    assert_eq!(host.client_shm_upload_pool(8), Some((16, 1)));
    host.retain_client_shm_uploads(&BTreeSet::new());
    assert_eq!(host.client_shm_upload_pool(8), None);
    assert!(host
        .stage_client_shm_upload(9, 6, &unknown_commit(&[]))
        .is_err());
    host.shutdown();

    let reads: Arc<Mutex<Vec<u64>>> = Arc::default();
    let p = PeerBehavior::default().with(|b| b.gpu_reads = Arc::clone(&reads));
    let (mut host, _) = start_single(p, "/bin/renderer");
    let mut commits = Vec::new();
    for id in 1..=8_u64 {
        commits.push(commit_shm(&mut host, 7, id, &[id as u8; 64]));
        reads.lock().unwrap().push(id);
    }
    assert_eq!(commits.iter().map(inode).collect::<BTreeSet<_>>().len(), 8);
    for (i, fd) in commits.iter().enumerate() {
        assert_eq!(read_fd(fd, 64), [i as u8 + 1; 64]);
    }
    assert_eq!(
        host.client_shm_upload_pool(7),
        Some((64, MAX_SHM_UPLOAD_SLOTS))
    );
    *reads.lock().unwrap() = vec![6];
    commit_shm(&mut host, 7, 9, &[9; 64]);
    let later: Vec<_> = (10..=13_u64)
        .map(|id| inode(&commit_shm(&mut host, 7, id, &[id as u8; 64])))
        .collect();
    assert!(!later.contains(&inode(&commits[5])));
    assert_eq!(read_fd(&commits[5], 64), [6; 64]);
    assert_eq!(later.iter().collect::<BTreeSet<_>>().len(), 2);
    assert_eq!(later[0], later[2]);
    host.shutdown();

    let reads: Arc<Mutex<Vec<u64>>> = Arc::default();
    let p = PeerBehavior::default().with(|b| b.gpu_reads = Arc::clone(&reads));
    let (mut host, _) = start_single(p, "/bin/renderer");
    let first = commit_shm(&mut host, 7, 1, &[1; 64]);
    host.release_client_buffer(1).unwrap();
    *reads.lock().unwrap() = vec![1];
    let second = commit_shm(&mut host, 7, 2, &[2; 64]);
    let staged_only = host
        .stage_client_shm_upload(7, 3, &unknown_commit(&[3; 64]))
        .unwrap();
    assert_ne!(inode(&second), inode(&first));
    assert_ne!(inode(&staged_only), inode(&first));
    assert_eq!(read_fd(&first, 64), [1; 64]);
    *reads.lock().unwrap() = Vec::new();
    commit_shm(&mut host, 7, 4, &[4; 64]);
    assert_eq!(
        host.client_shm_upload_pool(7),
        Some((64, MAX_SHM_UPLOAD_SLOTS))
    );
    host.shutdown();
}

#[test]
fn client_shm_damage_partial_copies_and_unknown_damage_fallback() {
    let whole = ShmClient::BYTES as u64;
    let (mut host, t) = start_single(PeerBehavior::default(), "/bin/renderer");
    let mut c = ShmClient::new();
    c.draw(&[], 0);
    c.upload(&mut host);
    assert_eq!(shm_copied(&host), whole);

    let r1 = PixelRect::new(1, 1, 3, 2);
    let r2 = PixelRect::new(20, 12, 2, 4);
    let across = PixelRect::new(0, 8, ShmClient::W, 2);
    c.draw(&[r1], 0x40);
    assert_eq!(read_fd(&c.upload(&mut host), ShmClient::BYTES), c.pixels);
    assert_eq!(shm_copied(&host), 2 * whole);
    c.draw(&[r2], 0x50);
    assert_eq!(read_fd(&c.upload(&mut host), ShmClient::BYTES), c.pixels);
    let both = (r1.area() + r2.area()) * 4;
    assert_eq!(shm_copied(&host), 2 * whole + both);
    c.draw(&[across], 0x60);
    c.upload(&mut host);
    let expect = 2 * whole + both + r2.area() * 4 + u64::from(ShmClient::STRIDE) * 2;
    assert_eq!(shm_copied(&host), expect);

    let got: Vec<_> = t
        .log()
        .buffer_damage
        .iter()
        .map(|(id, d, _)| (*id, d.clone()))
        .collect();
    let dmg = |base_buffer_id, rect| {
        Some(ClientBufferDamage {
            base_buffer_id,
            rects: vec![rect],
        })
    };
    assert_eq!(
        got,
        [
            (1, None),
            (2, dmg(1, r1)),
            (3, dmg(2, r2)),
            (4, dmg(3, across))
        ]
    );
    host.shutdown();

    let (mut host, t) = start_single(PeerBehavior::default(), "/bin/renderer");
    let rect = PixelRect::new(3, 3, 2, 2);
    let mut c = ShmClient::new();
    for _ in 0..3 {
        c.draw(&[rect], 0x20);
        c.upload(&mut host);
    }
    let expect_whole = |c: &mut ShmClient, h: &mut RenderDaemonHost| {
        let before = shm_copied(h);
        let fd = c.upload(h);
        assert_eq!(shm_copied(h), before + whole);
        assert_eq!(
            ShmClient::rows(&read_fd(&fd, ShmClient::BYTES)),
            ShmClient::rows(&c.pixels)
        );
        assert_eq!(t.log().buffer_damage.last().unwrap().1, None);
    };
    for v in 0..5 {
        c.draw(&[PixelRect::new(v, 0, 1, 1)], 0x30);
    }
    expect_whole(&mut c, &mut host);
    c.pixels[40] = 0xee;
    expect_whole(&mut c, &mut host);
    c.surface = None;
    c.draw(&[rect], 0x90);
    expect_whole(&mut c, &mut host);
    c.surface = Some(ObjectId::null());
    c.draw(&[rect], 0x91);
    expect_whole(&mut c, &mut host);
    host.retain_client_shm_uploads(&BTreeSet::new());
    c.draw(&[rect], 0x92);
    expect_whole(&mut c, &mut host);
    host.shutdown();
}

#[test]
fn any_run_of_client_shm_commits_hands_over_whole_pictures_and_true_damage() {
    for seed in 1..=4_u32 {
        let reads: Arc<Mutex<Vec<u64>>> = Arc::default();
        let p = PeerBehavior::default().with(|b| b.gpu_reads = Arc::clone(&reads));
        let (mut host, t) = start_single(p, "/bin/renderer");
        let mut st = seed;
        let mut rnd = |below: u32| {
            st = st.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (st >> 8) % below
        };
        let (mut c, mut tex, mut partial) = (ShmClient::new(), ShmTexture::default(), 0_u32);
        for step in 0..200 {
            for _ in 0..1 + (rnd(6) / 4) * rnd(7) {
                let rects: Vec<_> = (0..1 + rnd(3))
                    .map(|_| {
                        let (x, y) = (rnd(ShmClient::W), rnd(ShmClient::H));
                        let (w, h) = (
                            (1 + rnd(6)).min(ShmClient::W - x),
                            (1 + rnd(6)).min(ShmClient::H - y),
                        );
                        PixelRect::new(x, y, w, h)
                    })
                    .collect();
                c.draw(&rects, rnd(256) as u8);
            }
            match rnd(8) {
                0 => {
                    let ok = c.commit(|id, cm| {
                        host.refused_client_buffers.insert(id, "test".into());
                        let fd = host
                            .stage_client_shm_upload(ShmClient::SURFACE, id, cm)
                            .unwrap();
                        host.register_client_buffer(
                            id,
                            id,
                            ShmClient::SURFACE,
                            shm_backing_for(cm),
                            vec![fd],
                        )
                        .unwrap()
                    });
                    assert!(!ok);
                    continue;
                }
                1 => {
                    c.commit(|id, cm| {
                        host.stage_client_shm_upload(ShmClient::SURFACE, id, cm)
                            .unwrap();
                    });
                    continue;
                }
                _ => {}
            }
            let n = c.buffer_id;
            *reads.lock().unwrap() = (n.saturating_sub(4)..=n).filter(|_| rnd(2) == 0).collect();
            let before = shm_copied(&host);
            let fd = c.upload(&mut host);
            assert_eq!(
                ShmClient::rows(&read_fd(&fd, ShmClient::BYTES)),
                ShmClient::rows(&c.pixels),
                "s{seed} #{step}"
            );
            partial += u32::from(shm_copied(&host) - before < ShmClient::BYTES as u64);
            tex.follow(&t);
            assert_eq!(
                ShmClient::rows(&tex.pixels),
                ShmClient::rows(&c.pixels),
                "s{seed} #{step}"
            );
        }
        assert!(partial > 20);
        host.shutdown();
    }
}

#[test]
fn client_shm_uploads_with_staged_candidate_damage_and_daemon_switch() {
    let StagedFixture {
        mut host,
        candidate: t,
        ..
    } = staged_fixture(PeerBehavior::default(), true);
    let (mut c, mut tex) = (ShmClient::new(), ShmTexture::default());
    for v in 0..6_u32 {
        c.draw(&[PixelRect::new(v * 3, v, 2, 5)], 0x20 + v as u8);
        c.upload(&mut host);
        tex.follow(&t);
        assert_eq!(ShmClient::rows(&tex.pixels), ShmClient::rows(&c.pixels));
    }
    host.commit_candidate_on_vblank().unwrap();
    for v in 0..6_u32 {
        c.draw(&[PixelRect::new(v, v * 2, 4, 3)], 0x60 + v as u8);
        c.upload(&mut host);
        tex.follow(&t);
        assert_eq!(ShmClient::rows(&tex.pixels), ShmClient::rows(&c.pixels));
    }
    let whole: Vec<u64> = t
        .log()
        .buffer_damage
        .iter()
        .filter(|(_, d, _)| d.is_none())
        .map(|x| x.0)
        .collect();
    assert_eq!(whole, [1, 7]);
    host.shutdown();

    let reads: Arc<Mutex<Vec<u64>>> = Arc::default();
    let p = PeerBehavior::default().with(|b| b.gpu_reads = Arc::clone(&reads));
    let StagedFixture { mut host, .. } = staged_fixture(p, true);
    let first = commit_shm(&mut host, 7, 1, &[1; 64]);
    reads.lock().unwrap().push(1);
    for id in 2..=6_u64 {
        assert_ne!(
            inode(&commit_shm(&mut host, 7, id, &[id as u8; 64])),
            inode(&first)
        );
    }
    assert_eq!(read_fd(&first, 64), [1; 64]);
    let reg = commit_shm(&mut host, 7, 7, &[7; 64]);
    host.commit_candidate_on_vblank().unwrap();
    assert_eq!(host.client_shm_upload_pool(7), None);
    for id in 8..=12_u64 {
        assert_ne!(
            inode(&commit_shm(&mut host, 7, id, &[id as u8; 64])),
            inode(&reg)
        );
    }
    assert_eq!(read_fd(&reg, 64), [7; 64]);
    host.fail_active_daemon_and_respawn();
    assert_eq!(host.client_shm_upload_pool(7), None);
    host.shutdown();
}

#[test]
fn viewport_raster_and_frame_surface_dedup_refusal_reload_and_crash() {
    let (mut host, t) = start_single(PeerBehavior::default(), BIN_R);
    cfg_out(&mut host, 7, 8, 8, 60_000, 150);
    host.set_output_viewport(7, 1920.0, 0.0, 150).unwrap();
    host.set_output_viewport(7, 1920.0, 0.0, 150).unwrap();
    host.set_output_viewport(7, 1920.0, 40.0, 150).unwrap();
    assert!(host.set_output_viewport(7, 0.0, 0.0, 10).is_err());
    assert_eq!(host.output_viewport(7), Some((1920.0, 40.0, 150)));

    let px = [9_u8, 8, 7, 255].repeat(4);
    host.register_raster_image(0xAB, 2, 2, &px, true).unwrap();
    host.register_raster_image(0xAB, 2, 2, &px, true).unwrap();
    assert!(host
        .register_raster_image(0xAC, 2, 2, &px[..8], true)
        .is_err());
    assert_eq!(host.raster_image_ids(), vec![0xAB]);
    host.release_raster_image(0xAB).unwrap();
    host.release_raster_image(0xAB).unwrap();
    assert!(host.raster_image_ids().is_empty());

    let pl = CompositedSurfacePlacement {
        surface_id: 42,
        buffer_id: 4200,
        bounds: [0.0, 0.0, 4.0, 4.0],
        source_rect: [0.0, 0.0, 0.0, 0.0],
        clip: None,
        corner_radius: 0.0,
        opacity: 1.0,
        layer: seeddesk_core::renderer_protocol::CompositedSurfaceLayer::Window,
        above_shell: false,
        color_description_id: None,
        y_inverted: false,
        shows_host_card: false,
        deform: None,
        effect: None,
        chrome: None,
    };
    host.set_frame_surfaces(7, Normal, false, vec![pl.clone()], Vec::new())
        .unwrap();
    host.set_frame_surfaces(7, Normal, false, vec![pl.clone()], Vec::new())
        .unwrap();
    host.set_frame_surfaces(7, Normal, true, vec![pl.clone()], Vec::new())
        .unwrap();
    host.set_frame_surfaces(7, Exclusive, true, vec![pl], Vec::new())
        .unwrap();
    submit_ok(&mut host, 7);
    assert_eq!(
        t.log().viewports,
        vec![(7, 1920.0, 0.0, 150), (7, 1920.0, 40.0, 150)]
    );
    assert_eq!(
        t.log().rasters_registered,
        vec![(0xAB, 2, 2, [9, 8, 7, 255])]
    );
    assert_eq!(t.log().rasters_released, vec![0xAB]);
    assert_eq!(
        t.log().frame_surfaces,
        vec![
            (7, Normal, false, vec![42]),
            (7, Normal, true, vec![42]),
            (7, Exclusive, true, vec![])
        ]
    );
    host.shutdown();

    let p = PeerBehavior::default().with(|b| b.raster_capacity = Some(1));
    let (mut host, t) = start_single(p, BIN_R);
    cfg_def(&mut host, 7);
    let px = [4_u8, 5, 6, 255].repeat(4);
    assert!(host.register_raster_image(0x1, 2, 2, &px, true).unwrap());
    for _ in 0..5 {
        assert!(!host.register_raster_image(0x2, 2, 2, &px, true).unwrap());
    }
    assert_eq!(t.log().raster_offers, vec![0x1, 0x2]);
    assert_eq!(host.raster_image_ids(), vec![0x1]);
    host.release_raster_image(0x1).unwrap();
    assert!(host.register_raster_image(0x2, 2, 2, &px, true).unwrap());
    assert!(host.register_raster_image(0x2, 2, 2, &px, true).unwrap());
    submit_ok(&mut host, 7);
    assert_eq!(t.log().raster_offers, vec![0x1, 0x2, 0x2]);
    assert_eq!(host.raster_image_ids(), vec![0x2]);
    host.shutdown();

    let (ta, tb) = (tel(), tel());
    let mut host = start_peers(
        vec![
            (PeerBehavior::default(), ta.clone()),
            (peer("daemon-b"), tb.clone()),
        ],
        BIN_A,
    );
    cfg_def(&mut host, 9);
    host.set_output_viewport(9, 2560.0, 0.0, 125).unwrap();
    let px = [1_u8, 2, 3, 255].repeat(4);
    host.register_raster_image(0x51, 2, 2, &px, true).unwrap();
    host.set_frame_surfaces(9, Normal, true, Vec::new(), Vec::new())
        .unwrap();
    host.begin_candidate_reload_and_wait(pb(BIN_B)).unwrap();
    assert_eq!(tb.log().viewports, vec![(9, 2560.0, 0.0, 125)]);
    host.commit_candidate_on_vblank().unwrap();
    assert!(host.raster_image_ids().is_empty());
    host.register_raster_image(0x51, 2, 2, &px, true).unwrap();
    host.set_frame_surfaces(9, Normal, true, Vec::new(), Vec::new())
        .unwrap();
    submit_ok(&mut host, 9);
    assert_eq!(
        tb.log().rasters_registered,
        vec![(0x51, 2, 2, [1, 2, 3, 255])]
    );
    assert_eq!(tb.log().frame_surfaces, vec![(9, Normal, true, vec![])]);
    assert_eq!(ta.log().rasters_registered.len(), 1);
    host.shutdown();

    let tb = tel();
    let pa = peer("daemon-a").with(|b| b.crash_on_raster = true).tel();
    let mut host = start_peers(
        vec![pa, (peer("daemon-b"), tb.clone()), peer("daemon-c").tel()],
        BIN_A,
    );
    assert!(host.register_raster_image(0x70, 2, 2, &px, true).is_err());
    assert_eq!(host.total_failures(), 1);
    assert!(!host.is_running());
    host.wait_for_warmup();
    assert_build(&host, "daemon-b");
    assert!(host.register_raster_image(0x70, 2, 2, &px, true).unwrap());
    assert!(host.register_raster_image(0x71, 2, 2, &px, true).unwrap());
    assert_eq!(tb.log().rasters_registered.len(), 2);
    host.crash_active();
    assert!(host.release_raster_image(0x70).is_err());
    assert_eq!(host.total_failures(), 2);
    assert!(!host.is_running());
    assert!(host.release_raster_image(0x71).is_ok());
    assert_eq!(host.total_failures(), 2);
    host.wait_for_warmup();
    assert!(host.is_running());
    assert_eq!(host.total_failures(), 2);
    host.shutdown();
}

#[test]
fn client_buffer_refusal_dedup_crash_respawn_and_theme_innocence() {
    let _clock = ScopedRespawnClock::install();
    let ta = tel();
    let pa = peer("daemon-a").with(|b| b.refuse_client_buffer = true);
    let mut host = start_peers(vec![(pa, ta.clone())], BIN_A);
    let mem = shm_memfd("client-refused", 16, 16);
    for id in [101, 102, 103] {
        assert!(!reg_shm(&mut host, id, 5000, 10, &mem, 16, 16).unwrap());
    }
    assert!(host.client_buffer_refused(5000));
    assert_eq!(ta.log().buffer_offers, 1);
    assert!(host.client_buffer_ids().is_empty());
    assert_eq!(host.total_failures(), 0);
    assert_build(&host, "daemon-a");
    host.retain_refused_client_buffers(&BTreeSet::new());
    assert!(!host.client_buffer_refused(5000));
    host.shutdown();

    let (tb, tc) = (tel(), tel());
    let crashing = |id: &str| peer(id).with(|b| b.crash_on_client_buffer = true);
    let peers = vec![
        crashing("daemon-crash").tel(),
        (crashing("daemon-recovered"), tb.clone()),
        (peer("daemon-original"), tc.clone()),
    ];
    let mut host = start_peers(peers, BIN_R);
    let theme = ("repository:demo:calm", Some("/bundles/calm"));
    host.stage_theme_bundle(theme.0, theme.1, Trust::AssetRepoExternal)
        .unwrap();
    let buf = shm_memfd("client-killer", 16, 16);
    assert!(reg_shm(&mut host, 102, 102, 11, &buf, 16, 16).is_err());
    assert_eq!(host.total_failures(), 1);
    assert!(!host.is_running());
    host.wait_for_warmup();
    assert_build(&host, "daemon-recovered");
    assert_eq!(
        tb.log().staged_themes,
        vec![staged(theme.0, theme.1, Trust::AssetRepoExternal)]
    );
    assert_eq!(
        host.active_theme_bundle().map(|t| t.theme_name.as_str()),
        Some(theme.0)
    );
    assert!(host.quarantined_themes.is_empty());
    assert_eq!(
        host.unverified_theme,
        Some((theme.0.to_owned(), theme.1.map(str::to_owned)))
    );
    // A second death while the same bundle is still unsettled quarantines
    // it, whatever the daemon was answering.
    assert!(reg_shm(&mut host, 102, 102, 11, &buf, 16, 16).is_err());
    assert_eq!(host.total_failures(), 2);
    let key = (theme.0.to_owned(), theme.1.map(str::to_owned));
    assert!(host.quarantined_themes.contains(&key));
    assert_eq!(host.spared_theme, None);
    host.wait_for_warmup();
    assert_build(&host, "daemon-original");
    assert_eq!(
        tc.log().staged_themes,
        vec![staged("original", None, Trust::Clear)]
    );
    assert_eq!(tc.log().buffers_registered, 0);
    assert!(reg_shm(&mut host, 102, 102, 11, &buf, 16, 16).unwrap());
    assert_eq!(tc.log().buffers_registered, 1);
    host.shutdown();
}

#[test]
fn a_bundle_that_settles_between_content_deaths_is_spared_afresh() {
    let _clock = ScopedRespawnClock::install();
    let crashing = |id: &str| peer(id).with(|b| b.crash_on_client_buffer = true);
    let td = tel();
    let peers = vec![
        crashing("daemon-1").tel(),
        crashing("daemon-2").tel(),
        crashing("daemon-3").tel(),
        (peer("daemon-4"), td.clone()),
    ];
    let mut host = start_peers(peers, BIN_R);
    cfg_def(&mut host, 1);
    let theme = ("repository:demo:calm", Some("/bundles/calm"));
    let key = (theme.0.to_owned(), theme.1.map(str::to_owned));
    host.stage_theme_bundle(theme.0, theme.1, Trust::AssetRepoExternal)
        .unwrap();
    let buf = shm_memfd("client-killer", 16, 16);
    assert!(reg_shm(&mut host, 102, 102, 11, &buf, 16, 16).is_err());
    host.wait_for_warmup();
    assert_build(&host, "daemon-2");
    assert_eq!(host.spared_theme, Some(key.clone()));
    // The bundle settles on a drawn frame: the spare is used up no longer.
    submit_ok(&mut host, 1);
    assert_eq!(
        (host.unverified_theme.clone(), host.spared_theme.clone()),
        (None, None)
    );
    assert!(reg_shm(&mut host, 102, 102, 11, &buf, 16, 16).is_err());
    host.wait_for_warmup();
    assert_build(&host, "daemon-3");
    assert_eq!(host.unverified_theme, Some(key.clone()));
    // Unsettled again on the replacement: this death spares it once more.
    assert!(reg_shm(&mut host, 102, 102, 11, &buf, 16, 16).is_err());
    assert_eq!(host.total_failures(), 3);
    assert!(host.quarantined_themes.is_empty());
    host.wait_for_warmup();
    assert_build(&host, "daemon-4");
    assert_eq!(
        td.log().staged_themes,
        vec![staged(theme.0, theme.1, Trust::AssetRepoExternal)]
    );
    host.shutdown();
}

#[test]
fn refused_client_buffer_is_not_offered_again_until_forgotten_or_daemon_changes() {
    let (ta, tb) = (tel(), tel());
    let mk_ref = |id| peer(id).with(|b| b.refuse_client_buffer = true);
    let mut host = start_peers(
        vec![(mk_ref("ra"), ta.clone()), (mk_ref("rb"), tb.clone())],
        BIN_A,
    );
    let px = shm_memfd("refused-client-buf", 16, 16);
    assert!(!reg_shm(&mut host, 7, 7, 9, &px, 16, 16).unwrap());
    assert!(host.client_buffer_refused(7));
    assert_eq!(ta.log().buffer_offers, 1);
    host.retain_refused_client_buffers(&BTreeSet::new());
    assert!(!host.client_buffer_refused(7));
    assert!(!reg_shm(&mut host, 7, 7, 9, &px, 16, 16).unwrap());
    assert!(host.client_buffer_refused(7));
    assert_eq!(ta.log().buffer_offers, 2);
    host.fail_active_daemon_and_respawn();
    host.wait_for_warmup();
    assert!(host.is_running());
    assert!(!host.client_buffer_refused(7));
    assert!(!reg_shm(&mut host, 7, 7, 9, &px, 16, 16).unwrap());
    assert_eq!(tb.log().buffer_offers, 1);
    host.shutdown();
}

#[test]
fn stage_theme_bundle_dedup_validation_and_protocol_minor_downgrade() {
    use seeddesk_core::renderer_protocol::{
        ThemeBundlePermissions, ThemeRepositoryAuthority, RENDERER_REPOSITORY_PERMISSIONS_MINOR,
    };
    let dir = "/home/person/.local/share/seeddesk/asset-themes/bundles/demo/neon/0123";
    let (mut host, t) = start_single(PeerBehavior::default(), BIN_R);
    cfg_def(&mut host, 7);
    for _ in 0..4 {
        host.stage_theme_bundle("paper", None, Trust::BuiltIn)
            .unwrap();
    }
    host.stage_theme_bundle("repository:demo:neon", Some(dir), Trust::AssetRepoExternal)
        .unwrap();
    host.stage_theme_bundle(
        "repository:demo:neon",
        Some(dir),
        Trust::AssetRepoCoDevApproved,
    )
    .unwrap();
    assert!(host
        .stage_theme_bundle("paper", Some("/tmp"), Trust::BuiltIn)
        .is_err());
    assert!(host
        .stage_theme_bundle("original", Some("/tmp"), Trust::Clear)
        .is_err());
    assert!(host
        .stage_theme_bundle(
            "repository:demo:neon",
            Some("relative/dir"),
            Trust::AssetRepoExternal
        )
        .is_err());
    assert_eq!(
        host.active_theme_bundle().map(|b| b.trust_mode),
        Some(Trust::AssetRepoCoDevApproved)
    );
    host.stage_theme_bundle("original", None, Trust::Clear)
        .unwrap();
    host.stage_theme_bundle("original", None, Trust::Clear)
        .unwrap();
    submit_ok(&mut host, 7);
    assert_eq!(
        t.log().staged_themes,
        vec![
            staged("paper", None, Trust::BuiltIn),
            staged("repository:demo:neon", Some(dir), Trust::AssetRepoExternal),
            staged(
                "repository:demo:neon",
                Some(dir),
                Trust::AssetRepoCoDevApproved
            ),
            staged("original", None, Trust::Clear),
        ]
    );
    assert_eq!(host.total_failures(), 0);
    host.shutdown();

    let moved = "/home/person/.local/share/seeddesk/asset-themes/bundles/demo/neon/4567";
    let approved = Trust::AssetRepoGranted {
        request_sha256: [5; 32],
        manifest_sha256: [6; 32],
        authority: ThemeRepositoryAuthority::External {
            module_sha256: Some([7; 32]),
        },
        permissions: ThemeBundlePermissions {
            run_module: true,
            ..Default::default()
        },
    };
    for older_active in [true, false] {
        let mk = |old| {
            let minor = if old {
                RENDERER_REPOSITORY_PERMISSIONS_MINOR - 1
            } else {
                RENDERER_REPOSITORY_PERMISSIONS_MINOR
            };
            PeerBehavior::default().with(|b| b.protocol_minor = minor)
        };
        let told = |old, path, mode| {
            if old {
                staged("original", None, Trust::Clear)
            } else {
                staged("repository:demo:neon", Some(path), mode)
            }
        };
        let (ta, tb) = (tel(), tel());
        let mut host = start_peers(
            vec![
                (mk(older_active), ta.clone()),
                (mk(!older_active), tb.clone()),
            ],
            BIN_A,
        );
        cfg_def(&mut host, 9);
        host.stage_theme_bundle("repository:demo:neon", Some(dir), approved)
            .unwrap();
        assert_eq!(host.unverified_theme.is_some(), !older_active);
        submit_ok(&mut host, 9);
        let first = told(older_active, dir, approved);
        assert_eq!(ta.log().staged_themes, vec![first.clone()]);
        host.begin_candidate_reload_and_wait(pb(BIN_B)).unwrap();
        let rep = told(!older_active, dir, approved);
        assert_eq!(tb.log().staged_themes, vec![rep.clone()]);
        host.stage_theme_bundle("repository:demo:neon", Some(moved), approved)
            .unwrap();
        host.commit_candidate_on_vblank().unwrap();
        assert_eq!(host.unverified_theme.is_some(), older_active);
        submit_ok(&mut host, 9);
        assert_eq!(
            ta.log().staged_themes,
            vec![first, told(older_active, moved, approved)]
        );
        assert_eq!(
            tb.log().staged_themes,
            vec![rep, told(!older_active, moved, approved)]
        );
        host.stage_theme_bundle(
            "repository:demo:neon",
            Some(moved),
            Trust::AssetRepoExternal,
        )
        .unwrap();
        submit_ok(&mut host, 9);
        let want = told(!older_active, moved, Trust::AssetRepoExternal);
        assert_eq!(tb.log().staged_themes.last(), Some(&want));
        host.shutdown();
    }
}

#[test]
fn an_external_program_requires_both_decisions_and_the_approved_module() {
    let home = ApprovalHome::new();
    let hint = crate::desktop_protocol::ActiveThemeHint {
        reference: "repository:demo:neon".into(),
        commit: Some(THEME_COMMIT.into()),
        ..Default::default()
    };
    let authorized = |listing: &RepositoryListing, watched| {
        matches!(
            theme_repository_listing(listing, watched, Some(&hint)),
            crate::compositor::ThemeRepositoryListing::Listed(_, _, Some(_))
        )
    };
    assert!(!authorized(&home.approve(Some(THEME_COMMIT)), true));
    home.grant();
    let listing = home.approve(Some(THEME_COMMIT));
    assert!(authorized(&listing, true));
    assert!(!authorized(&listing, false));
    let h = home.0.path();
    let path = h.join(seeddesk_asset_approvals::theme_modules::THEME_MODULES_UNDER_HOME);
    let bytes = std::fs::read_to_string(&path).unwrap();
    let changed = bytes.replace(&"ab".repeat(32), &"cd".repeat(32));
    assert_ne!(changed, bytes);
    seeddesk_atomic_file::write(&path, changed).unwrap();
    assert!(!authorized(
        &RepositoryListing::read_with_catalogue(h),
        true
    ));
    std::fs::remove_file(path).unwrap();
    assert!(!authorized(
        &RepositoryListing::read_with_catalogue(h),
        true
    ));
}

#[test]
fn theme_approval_changes_reach_all_devices_and_warming_candidates() {
    let home = ApprovalHome::new();
    let approved = home.grant();
    let mut devices: Vec<_> = (0..2)
        .map(|_| {
            let (mut host, t) = start_single(PeerBehavior::default(), BIN_R);
            cfg_def(&mut host, 7);
            (None, host, t)
        })
        .collect();
    let mut expected = Vec::new();
    for (commit, mode) in [
        (Some(THEME_COMMIT), approved),
        (None, Trust::AssetRepoExternal),
        (Some(THEME_COMMIT), approved),
        (
            Some("fedcba9876543210fedcba9876543210fedcba98"),
            Trust::AssetRepoExternal,
        ),
    ] {
        let listing = home.approve(commit);
        expected.push(mode);
        for (res, host, t) in &mut devices {
            for _ in 0..2 {
                home.frame(&listing, res, host);
                submit_ok(host, 7);
            }
            let told: Vec<_> = t.log().staged_themes.iter().map(|s| s.2).collect();
            assert_eq!(told, expected);
        }
    }
    for (_, mut host, _) in devices {
        host.shutdown();
    }

    let tb = tel();
    let (peer_b, rel) = held("daemon-a");
    let mut host = start_peers(vec![def_peer(), (peer_b, tb.clone())], BIN_A);
    cfg_def(&mut host, 9);
    let mut res = None;
    home.frame(&home.approve(Some(THEME_COMMIT)), &mut res, &mut host);
    host.begin_candidate_reload(pb(BIN_B)).unwrap();
    home.frame(&home.approve(None), &mut res, &mut host);
    rel.send(()).unwrap();
    host.wait_for_warmup();
    assert_eq!(
        tb.log().staged_themes.last().map(|s| s.2),
        Some(Trust::AssetRepoExternal)
    );
    host.commit_candidate_on_vblank().unwrap();
    submit_ok(&mut host, 9);
    assert_eq!(
        tb.log().staged_themes.last().map(|s| s.2),
        Some(Trust::AssetRepoExternal)
    );
    host.shutdown();
}

#[test]
fn stage_theme_bundle_hot_reload_fanout_and_unreachable_respawn() {
    let (ta, tb) = (tel(), tel());
    let mut host = start_peers(
        vec![
            (PeerBehavior::default(), ta.clone()),
            (peer("daemon-b"), tb.clone()),
        ],
        BIN_A,
    );
    cfg_def(&mut host, 9);
    host.stage_theme_bundle("sci-fi", None, Trust::BuiltIn)
        .unwrap();
    host.begin_candidate_reload_and_wait(pb(BIN_B)).unwrap();
    assert_eq!(
        tb.log().staged_themes,
        vec![staged("sci-fi", None, Trust::BuiltIn)]
    );
    host.stage_theme_bundle("paper", None, Trust::BuiltIn)
        .unwrap();
    host.commit_candidate_on_vblank().unwrap();
    host.stage_theme_bundle("paper", None, Trust::BuiltIn)
        .unwrap();
    submit_ok(&mut host, 9);
    let both = vec![
        staged("sci-fi", None, Trust::BuiltIn),
        staged("paper", None, Trust::BuiltIn),
    ];
    assert_eq!(ta.log().staged_themes, both);
    assert_eq!(tb.log().staged_themes, both);
    host.shutdown();

    let (ta, tb) = (tel(), tel());
    let pa = PeerBehavior::default().with(|b| b.crash_on_stage_theme = true);
    let launcher = ScriptedLauncher::sync(vec![(pa, ta.clone())])
        .with_fallback(PeerBehavior::default(), tb.clone());
    let mut host = start_with(sync_cfg(), launcher, BIN_R);
    cfg_def(&mut host, 7);
    host.stage_theme_bundle("paper", None, Trust::BuiltIn)
        .unwrap();
    let DaemonProcessHandle::InProcess(p) = &mut host.active.as_mut().unwrap().conn.lifecycle
    else {
        panic!("expected InProcess");
    };
    assert!(p.wait_exit(Duration::from_secs(5)));
    assert!(host
        .stage_theme_bundle("sci-fi", None, Trust::BuiltIn)
        .is_err());
    assert!(!host.is_running());
    host.wait_for_warmup();
    assert_eq!(host.total_failures(), 1);
    assert!(host.is_running());
    assert_eq!(
        tb.log().staged_themes,
        vec![staged("sci-fi", None, Trust::BuiltIn)]
    );
    host.stage_theme_bundle("sci-fi", None, Trust::BuiltIn)
        .unwrap();
    submit_ok(&mut host, 7);
    assert_eq!(tb.log().staged_themes.len(), 1);
    assert_eq!(
        ta.log().staged_themes,
        vec![staged("paper", None, Trust::BuiltIn)]
    );
    host.shutdown();
}

#[test]
fn unverified_theme_quarantine_across_immediate_late_respawn_and_hot_reload_crashes() {
    let orig = staged("original", None, Trust::Clear);

    let (ta, tb) = (tel(), tel());
    let pa = PeerBehavior::default().with(|b| b.crash_on_frame = Some(2));
    let launcher =
        ScriptedLauncher::sync(vec![(pa, ta.clone())]).with_fallback(peer("daemon-b"), tb.clone());
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_R);
    cfg_def(&mut host, 7);
    submit_ok(&mut host, 7);
    let hostile = ("repository:hostile:crash", Some("/bundles/crash"));
    host.stage_theme_bundle(hostile.0, hostile.1, Trust::AssetRepoExternal)
        .unwrap();
    assert_recovering(sub(&mut host, 7));
    host.wait_for_warmup();
    assert_eq!(host.total_failures(), 1);
    assert_eq!(tb.log().staged_themes, vec![orig.clone()]);
    let active_t = host
        .active_theme_bundle()
        .map(|t| (t.theme_name.as_str(), t.trust_mode));
    assert_eq!(active_t, Some(("original", Trust::Clear)));
    for _ in 0..3 {
        host.stage_theme_bundle(hostile.0, hostile.1, Trust::AssetRepoExternal)
            .unwrap();
        submit_ok(&mut host, 7);
    }
    host.stage_theme_bundle(hostile.0, hostile.1, Trust::AssetRepoCoDevApproved)
        .unwrap();
    submit_ok(&mut host, 7);
    assert_eq!(tb.log().staged_themes, vec![orig.clone()]);
    assert_eq!(host.total_failures(), 1);
    assert_eq!(launches.lock().unwrap().len(), 2);
    host.stage_theme_bundle("paper", None, Trust::BuiltIn)
        .unwrap();
    submit_ok(&mut host, 7);
    assert_eq!(
        tb.log().staged_themes.last(),
        Some(&staged("paper", None, Trust::BuiltIn))
    );
    assert_eq!(
        ta.log().staged_themes,
        vec![staged(hostile.0, hostile.1, Trust::AssetRepoExternal)]
    );
    host.shutdown();

    let tb = tel();
    let pa = peer("daemon-a")
        .with(|b| {
            b.settle_theme_after_frames = 5;
            b.crash_on_frame = Some(4);
        })
        .tel();
    let mut host = start_peers(vec![pa, (peer("daemon-b"), tb.clone())], BIN_A);
    cfg_def(&mut host, 1);
    host.stage_theme_bundle(
        "repository:hostile:late",
        Some("/bundles/late"),
        Trust::AssetRepoExternal,
    )
    .unwrap();
    for _ in 0..3 {
        submit_ok(&mut host, 1);
    }
    assert_recovering(sub(&mut host, 1));
    host.wait_for_warmup();
    assert_build(&host, "daemon-b");
    assert_eq!(tb.log().staged_themes, vec![orig.clone()]);
    host.shutdown();

    let (tb, tc, td, te) = (tel(), tel(), tel(), tel());
    let pa = peer("daemon-a").with(|b| b.crash_on_frame = Some(2)).tel();
    let pb_p = peer("daemon-b").with(|b| {
        b.settle_theme_after_frames = 2;
        b.crash_on_frame = Some(2);
    });
    let pd_p = peer("daemon-d").with(|b| {
        b.settle_theme_after_frames = 2;
        b.crash_on_frame = Some(1);
    });
    let peers = vec![
        pa,
        (pb_p, tb.clone()),
        (peer("daemon-c"), tc.clone()),
        (pd_p, td.clone()),
        (peer("daemon-e"), te.clone()),
    ];
    let mut host = start_peers(peers, BIN_A);
    cfg_def(&mut host, 1);
    host.stage_theme_bundle(
        "repository:demo:flaky",
        Some("/bundles/flaky"),
        Trust::AssetRepoExternal,
    )
    .unwrap();
    submit_ok(&mut host, 1);
    assert_recovering(sub(&mut host, 1));
    host.wait_for_warmup();
    assert_build(&host, "daemon-b");
    assert_eq!(
        tb.log().staged_themes,
        vec![staged(
            "repository:demo:flaky",
            Some("/bundles/flaky"),
            Trust::AssetRepoExternal
        )]
    );
    submit_ok(&mut host, 1);
    assert_recovering(sub(&mut host, 1));
    host.wait_for_warmup();
    assert_build(&host, "daemon-c");
    assert_eq!(tc.log().staged_themes, vec![orig.clone()]);
    host.stage_theme_bundle(
        "repository:demo:flaky2",
        Some("/bundles/flaky2"),
        Trust::AssetRepoExternal,
    )
    .unwrap();
    submit_ok(&mut host, 1);
    host.begin_candidate_reload_and_wait(pb("/gen-d/seeddesk-renderer"))
        .unwrap();
    host.commit_candidate_on_vblank().unwrap();
    assert_eq!(
        td.log().staged_themes,
        vec![staged(
            "repository:demo:flaky2",
            Some("/bundles/flaky2"),
            Trust::AssetRepoExternal
        )]
    );
    assert_recovering(sub(&mut host, 1));
    host.wait_for_warmup();
    assert_build(&host, "daemon-e");
    assert_eq!(te.log().staged_themes, vec![orig]);
    host.shutdown();
}

#[test]
fn warmup_before_swap_hot_reload_replays_state_drains_old_and_isolates_failed_candidate() {
    let (ta, tb) = (tel(), tel());
    let pa = peer("gen-A").with(|b| b.normal_tag_rgba = [200, 10, 10, 255]);
    let bad1 = peer("bad-fp16")
        .with(|b| b.fp16_linear_verified = false)
        .tel();
    let bad2 = peer("bad-ping").with(|b| b.fail_ping = true).tel();
    let pb_p = peer("gen-B").with(|b| b.normal_tag_rgba = [10, 200, 30, 255]);
    let mut host = start_peers(
        vec![(pa, ta.clone()), bad1, bad2, (pb_p, tb.clone())],
        BIN_A,
    );
    cfg_out(&mut host, 1, 16, 16, 144_000, 100);
    let buf = shm_memfd("client-hot-reload", 8, 8);
    reg_shm(&mut host, 77, 77, 900, &buf, 8, 8).unwrap();

    for bad in ["/bad-fp16/seeddesk-renderer", "/bad-ping/seeddesk-renderer"] {
        assert!(host.begin_candidate_reload_and_wait(pb(bad)).is_err());
        assert!(!host.has_staged_candidate());
        assert_build(&host, "gen-A");
    }
    assert!(matches!(
        submit_slot(&mut host, 1, Some(0), Normal, b"a"),
        FrameOutcome::Presented { .. }
    ));
    assert_eq!(slot_px(&host, 1, 0, 2, 2), [200, 10, 10, 255]);

    let caps = host.begin_candidate_reload_and_wait(pb(BIN_B)).unwrap();
    assert_eq!(caps.build_id, "gen-B");
    assert!(host.has_staged_candidate());
    assert_eq!(tb.log().outputs, 1);
    assert_eq!(tb.log().buffers_registered, 1);
    assert_eq!(ta.log().drains, 0);
    let swapped = host.commit_candidate_on_vblank().unwrap();
    assert_eq!(
        (
            swapped.build_id.as_str(),
            host.has_staged_candidate(),
            host.total_hot_reloads(),
            ta.log().drains
        ),
        ("gen-B", false, 1, 1)
    );
    assert!(matches!(
        submit_slot(&mut host, 1, Some(1), Normal, b"b"),
        FrameOutcome::Presented { .. }
    ));
    assert_eq!(slot_px(&host, 1, 1, 2, 2), [10, 200, 30, 255]);
}

#[test]
fn failed_frames_captures_and_respawn_budget_with_fallback_launcher() {
    let _clock = ScopedRespawnClock::install();

    let fb = ScriptedLauncher::sync(Vec::new()).with_fallback(PeerBehavior::default(), tel());
    let host = start_with(sync_cfg(), fb, BIN_R);
    assert_build(&host, "daemon-a");
    assert_eq!(host.total_failures(), 0);

    let t_ok = tel();
    let stalled = peer("stalled-cap").with(|b| b.hang_on_capture = true).tel();
    let rec = peer("rec-cap").with(|b| b.normal_tag_rgba = [12, 34, 56, 255]);
    let mut host = start_peers(vec![stalled, (rec, t_ok.clone())], BIN_R);
    let out = host.submit_capture(cap_req(1, 16, 16)).unwrap();
    assert!(matches!(
        out,
        CaptureOutcome::DaemonFailed {
            reason: DaemonFailureReason::WatchdogTimeout { .. },
            recovering: true,
            ..
        }
    ));
    host.wait_for_warmup();
    assert_cap_px(
        host.submit_capture(cap_req(1, 16, 16)).unwrap(),
        [12, 34, 56, 255],
    );
    assert_eq!(t_ok.log().captures, 1);

    let launcher = ScriptedLauncher::sync(vec![
        peer("good-0")
            .with(|b| {
                b.normal_tag_rgba = [255, 255, 0, 255];
                b.crash_on_frame = Some(2);
            })
            .tel(),
        peer("good-1")
            .with(|b| {
                b.normal_tag_rgba = [0, 255, 255, 255];
                b.crash_on_frame = Some(2);
            })
            .tel(),
        peer("good-2").with(|b| b.crash_on_frame = Some(1)).tel(),
        peer("good-3").with(|b| b.crash_on_frame = Some(1)).tel(),
    ]);
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_LKG);
    cfg_out(&mut host, 1, 32, 24, 60_000, 100);
    assert!(matches!(
        submit_slot(&mut host, 1, Some(0), Normal, b"desktop"),
        FrameOutcome::Presented { .. }
    ));
    assert_eq!(slot_px(&host, 1, 0, 4, 4), [255, 255, 0, 255]);
    let lock = submit_slot(&mut host, 1, Some(0), Exclusive, b"lock");
    assert!(matches!(
        lock,
        FrameOutcome::DaemonFailed {
            plane: Exclusive,
            reason: DaemonFailureReason::PeerClosed,
            recovering: true,
            ..
        }
    ));
    assert!(!host.is_running());
    host.wait_for_warmup();
    assert!(matches!(
        submit_slot(&mut host, 1, Some(1), Normal, b"after"),
        FrameOutcome::Presented { .. }
    ));
    assert_eq!(slot_px(&host, 1, 1, 4, 4), [0, 255, 255, 255]);
    for tag in [b"c2".as_slice(), b"c3"] {
        assert_recovering(submit_slot(&mut host, 1, Some(2), Normal, tag));
        host.wait_for_warmup();
        assert!(host.is_running());
    }
    assert!(matches!(
        submit_slot(&mut host, 1, Some(2), Normal, b"c4"),
        FrameOutcome::DaemonFailed {
            recovering: false,
            ..
        }
    ));
    assert!(!host.is_running());
    host.wait_for_warmup();
    assert!(!host.is_running());
    assert_eq!(launches.lock().unwrap().len(), 4);
}

#[test]
fn async_warmup_concurrency_for_respawns_candidates_aborts_and_supersedes() {
    let tb = tel();
    let (peer_b, rel) = held("daemon-b");
    let pa = peer("daemon-a").with(|b| b.crash_on_frame = Some(2)).tel();
    let mut host = start_peers(vec![pa, (peer_b, tb.clone())], BIN_R);
    cfg_def(&mut host, 1);
    submit_ok(&mut host, 1);
    assert_recovering(sub(&mut host, 1));
    assert!(!host.is_running());
    assert_not_running(sub(&mut host, 1), true);
    assert_eq!(host.total_failures(), 1);
    assert!(!host.poll_warmup());
    host.set_output_viewport(1, 640.0, 0.0, 125).unwrap();
    let mem = shm_memfd("client-during-warmup", 4, 4);
    assert!(reg_shm(&mut host, 9, 9, 30, &mem, 4, 4).unwrap());
    rel.send(()).unwrap();
    host.wait_for_warmup();
    assert!(host.is_running());
    assert_build(&host, "daemon-b");
    assert_eq!(tb.log().viewports, vec![(1, 640.0, 0.0, 125)]);
    assert_eq!(tb.log().buffers_registered, 1);
    submit_ok(&mut host, 1);
    host.shutdown();

    let tb = tel();
    let (peer_b, rel) = held("daemon-b");
    let mut host = start_peers(vec![def_peer(), (peer_b, tb.clone())], BIN_A);
    cfg_def(&mut host, 1);
    host.begin_candidate_reload(pb(BIN_B)).unwrap();
    assert!(host.candidate_warming());
    submit_ok(&mut host, 1);
    cfg_def(&mut host, 2);
    assert!(!host.has_staged_candidate());
    rel.send(()).unwrap();
    host.wait_for_warmup();
    assert!(!host.candidate_warming());
    assert!(host.has_staged_candidate());
    assert!(!host.candidate_due());
    assert_eq!(host.staged_candidate_binary(), Some(Path::new(BIN_B)));
    assert_eq!(tb.log().outputs, 2);
    host.release_staged_candidate();
    assert!(host.candidate_due());
    assert_eq!(
        host.commit_candidate_on_vblank().unwrap().build_id,
        "daemon-b"
    );
    assert!(!host.candidate_due());
    host.shutdown();

    for fail_ping in [false, true] {
        let tb = tel();
        let (peer_b, rel) = held("daemon-b");
        let peer_b = peer_b.with(|b| b.fail_ping = fail_ping);
        let mut host = start_peers(vec![def_peer(), (peer_b, tb.clone())], BIN_A);
        host.begin_candidate_reload(pb(BIN_B)).unwrap();
        host.abort_candidate_reload();
        assert!(!host.candidate_warming());
        rel.send(()).unwrap();
        host.wait_for_warmup();
        assert!(!host.has_staged_candidate());
        assert!(host.take_candidate_failure().is_none());
        assert_build(&host, "daemon-a");
        if fail_ping {
            assert!(reload::stage(
                std::iter::once((1_u32, &mut host)),
                Path::new(BIN_C),
                |_| false
            )
            .is_ok());
        } else {
            assert_eq!(tb.log().drains, 1);
        }
        host.shutdown();
    }

    let (resp, rel) = held("daemon-b");
    let pa = PeerBehavior::default()
        .with(|b| b.crash_on_frame = Some(2))
        .tel();
    let mut hosts = BTreeMap::from([(
        1_u32,
        start_peers(vec![pa, resp.tel(), peer("daemon-c").tel()], BIN_A),
    )]);
    let h = hosts.get_mut(&1).unwrap();
    cfg_def(h, 1);
    submit_ok(h, 1);
    assert_recovering(sub(h, 1));
    assert!(h.daemon_warming() && !h.is_running());
    let cand = Path::new(BIN_C);
    reload::start_candidates(hosts.iter_mut().map(|(k, h)| (*k, h)), cand, |_| true);
    assert!(reload::candidates_warming(hosts.values()));
    rel.send(()).unwrap();
    hosts.get_mut(&1).unwrap().wait_for_warmup();
    assert_eq!(hosts[&1].total_failures(), 1);
    assert!(!reload::candidates_warming(hosts.values()));
    let c = reload::stage(hosts.iter_mut().map(|(k, h)| (*k, h)), cand, |_| true).unwrap();
    assert_eq!(
        c,
        reload::Commit {
            staged: vec![1],
            restarted: Vec::new()
        }
    );
    let h = hosts.get_mut(&1).unwrap();
    h.release_staged_candidate();
    assert_eq!(h.commit_candidate_on_vblank().unwrap().build_id, "daemon-c");
    h.shutdown();

    let (first, rel) = held("daemon-first");
    let t1 = tel();
    let mut host = start_peers(
        vec![def_peer(), (first, t1.clone()), peer("daemon-second").tel()],
        BIN_A,
    );
    host.begin_candidate_reload(pb(BIN_B)).unwrap();
    host.begin_candidate_reload(pb(BIN_C)).unwrap();
    assert!(host.candidate_warming());
    rel.send(()).unwrap();
    host.wait_for_warmup();
    assert_eq!(t1.log().drains, 1);
    assert_eq!(host.staged_candidate_binary(), Some(Path::new(BIN_C)));
    assert_eq!(
        host.staged_candidate_capabilities()
            .map(|c| c.build_id.as_str()),
        Some("daemon-second")
    );
    host.shutdown();
}

#[test]
fn reload_module_commit_sorting_and_failure_isolation() {
    let mk = |items, r| {
        let cfg = RenderDaemonConfig {
            max_consecutive_respawns: r,
            ..sync_cfg()
        };
        start_with(cfg, ScriptedLauncher::sync(items), BIN_A)
    };
    let mut hosts = BTreeMap::from([
        (1_u32, mk(vec![peer("old").tel(), peer("new").tel()], 3)),
        (2, mk(vec![peer("current").tel()], 3)),
        (
            3,
            mk(
                vec![peer("old").with(|b| b.crash_on_frame = Some(1)).tel()],
                0,
            ),
        ),
    ]);
    let dead = hosts.get_mut(&3).unwrap();
    cfg_def(dead, 1);
    let _ = sub(dead, 1);
    assert!(!dead.is_running() && !dead.daemon_warming());

    let cand = Path::new(BIN_B);
    let req = |b: Option<&str>| b != Some("current");
    reload::start_candidates(hosts.iter_mut().map(|(k, h)| (*k, h)), cand, req);
    for h in hosts.values_mut() {
        h.wait_for_warmup();
    }
    let commit = reload::stage(hosts.iter_mut().map(|(k, h)| (*k, h)), cand, req).unwrap();
    assert_eq!(
        commit,
        reload::Commit {
            staged: vec![1],
            restarted: vec![3]
        }
    );
    for h in hosts.values_mut() {
        h.shutdown();
    }

    let fail_p = PeerBehavior::default().with(|b| b.fail_hello = true).tel();
    let mut failing = BTreeMap::from([(1_u32, mk(vec![peer("old").tel(), fail_p], 3))]);
    reload::start_candidates(failing.iter_mut().map(|(k, h)| (*k, h)), cand, req);
    failing.get_mut(&1).unwrap().wait_for_warmup();
    assert!(reload::stage(failing.iter_mut().map(|(k, h)| (*k, h)), cand, req).is_err());
    failing.get_mut(&1).unwrap().shutdown();

    for via_abort in [true, false] {
        let mut f = staged_fixture(PeerBehavior::default(), true);
        f.host.crash_staged_candidate();
        f.host.set_output_viewport(1, 320.0, 0.0, 150).unwrap();
        if via_abort {
            f.host.abort_candidate_reload();
        } else {
            reload::start_candidates(
                std::iter::once((1_u32, &mut f.host)),
                Path::new(BIN_C),
                |_| false,
            );
        }
        assert!(reload::stage(std::iter::once((1_u32, &mut f.host)), cand, |_| false).is_ok());
        f.host.shutdown();
    }
}

#[test]
fn retained_scene_payload_forwarding_tracks_revisions_reloads_and_captures() {
    use crate::compositor::hardware_outputs::{
        submit_retained_scene_capture_to_host, submit_retained_scene_frame_to_host,
        RetainedSceneFrameInput,
    };
    let (ta, tb) = (tel(), tel());
    let pa = peer("gen-a").with(|b| b.normal_tag_rgba = [100, 120, 140, 255]);
    let pb_p = peer("gen-b").with(|b| b.normal_tag_rgba = [20, 200, 80, 255]);
    let mut host = start_peers(vec![(pa, ta.clone()), (pb_p, tb.clone())], BIN_A);
    cfg_out(&mut host, 1, 16, 16, 144_000, 100);
    assert!(host.output_matches(1, &shape(16, 16, 144_000, 100)));
    assert!(!host.output_matches(1, &shape(32, 32, 144_000, 100)));

    let submit_ret = |h: &mut RenderDaemonHost, ns, payload| {
        let inp = RetainedSceneFrameInput {
            output_id: 1,
            target_present_ns: ns,
            scene_plane: crate::desktop_protocol::ScenePlane::Chrome,
            payload,
            background_rgba: [0.0, 0.0, 0.0, 1.0],
            pointer_pos: [4.0, 8.0],
            pointer_vel: [0.0, 0.0],
            reduce_motion: false,
            high_contrast: false,
            screen_effects_off: false,
            host_card_shown: false,
        };
        match submit_retained_scene_frame_to_host(h, &inp).unwrap() {
            FrameOutcome::Presented { swapchain_slot, .. } => swapchain_slot,
            other => panic!("expected Presented, got {other:?}"),
        }
    };

    let full = retained_payload(7, 1, true, b"opaque-scene-reset-v1");
    assert_eq!(
        host.delta_bytes_for_frame(1, Normal, &full),
        b"opaque-scene-reset-v1"
    );
    let s0 = submit_ret(&mut host, 6_944_444, &full);
    assert_eq!(slot_px(&host, 1, s0, 0, 0), [100, 120, 140, 255]);
    assert!(host.delta_bytes_for_frame(1, Normal, &full).is_empty());

    let inc = crate::desktop_protocol::RetainedScenePayload {
        has_active_animations: true,
        ..retained_payload(7, 2, false, b"opaque-scene-delta-v2")
    };
    assert_eq!(
        host.delta_bytes_for_frame(1, Normal, &inc),
        b"opaque-scene-delta-v2"
    );
    let _ = submit_ret(&mut host, 13_888_888, &inc);
    assert!(host.delta_bytes_for_frame(1, Normal, &inc).is_empty());

    host.begin_candidate_reload_and_wait(pb(BIN_B)).unwrap();
    assert_eq!(host.commit_candidate_on_vblank().unwrap().build_id, "gen-b");
    assert_eq!(ta.log().drains, 1);
    assert_eq!(
        host.delta_bytes_for_frame(1, Normal, &inc),
        b"opaque-scene-delta-v2"
    );
    let s1 = submit_ret(&mut host, 20_833_333, &inc);
    assert_eq!(slot_px(&host, 1, s1, 0, 0), [20, 200, 80, 255]);

    let cap_p = retained_payload(77, 1, true, b"opaque-capture-v1");
    assert_eq!(
        host.delta_bytes_for_capture(1, &cap_p),
        b"opaque-capture-v1"
    );
    let cap =
        submit_retained_scene_capture_to_host(&mut host, 1, 16, 16, &cap_p, [0.0, 0.0, 0.0, 1.0])
            .unwrap();
    assert_cap_px(cap, [20, 200, 80, 255]);
    assert!(host.delta_bytes_for_capture(1, &cap_p).is_empty());
    assert_eq!(tb.log().captures, 1);
}

#[test]
fn staged_candidate_fanout_abandonment_and_refusals() {
    type Apply = fn(&mut RenderDaemonHost, &mut Vec<SealedMemfd>);
    type Kept = fn(&RenderDaemonHost) -> bool;
    let changes: [(&str, Apply, Kept); 8] = [
        (
            "swapchain",
            |h, _| cfg_def(h, 2),
            |h| h.output_swapchain(2).is_some(),
        ),
        (
            "viewport",
            |h, _| h.set_output_viewport(1, 320.0, 0.0, 150).unwrap(),
            |h| h.output_viewport(1) == Some((320.0, 0.0, 150)),
        ),
        (
            "theme",
            |h, _| h.stage_theme_bundle("paper", None, Trust::BuiltIn).unwrap(),
            |h| {
                h.active_theme_bundle()
                    .is_some_and(|t| t.theme_name == "paper")
            },
        ),
        (
            "output-color",
            |h, _| {
                let st = OutputColorState {
                    linear_mode: false,
                    matrix_3x3: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                    encode_luts: None,
                    opacity: 0.5,
                };
                h.set_output_color(1, st).unwrap()
            },
            |h| h.retained_output_color(1).is_some_and(|c| c.opacity == 0.5),
        ),
        (
            "source-color",
            |h, _| {
                h.set_source_color_description(8, source_color(false))
                    .unwrap()
            },
            |h| h.retained_source_color(8) == Some(&source_color(false)),
        ),
        (
            "drop-source",
            |h, _| h.drop_source_color_description(7).unwrap(),
            |h| h.retained_source_color(7).is_none(),
        ),
        (
            "client-buf",
            |h, m| {
                let buf = shm_memfd("staged-buf", 4, 4);
                assert!(reg_shm(h, 10, 10, 31, &buf, 4, 4).unwrap());
                m.push(buf);
            },
            |h| h.client_buffer_ids().contains(&10),
        ),
        (
            "release-buf",
            |h, _| h.release_client_buffer(9).unwrap(),
            |h| !h.client_buffer_ids().contains(&9),
        ),
    ];
    for (label, apply, kept) in changes {
        let mut f = staged_fixture(PeerBehavior::default(), false);
        f.host.crash_staged_candidate();
        apply(&mut f.host, &mut f.memory);
        assert!(kept(&f.host), "{label}");
        assert_abandoned(&mut f.host, label);
        f.host.shutdown();
    }

    let buf = shm_memfd("cand-buf", 4, 4);

    let mut f = staged_fixture(
        PeerBehavior::default().with(|b| b.crash_on_client_buffer = true),
        true,
    );
    assert!(reg_shm(&mut f.host, 10, 10, 31, &buf, 4, 4).unwrap());
    assert!(f.host.client_buffer_ids().contains(&10));
    assert_abandoned(&mut f.host, "answered-buffer");
    f.host.shutdown();

    let mut f = staged_fixture(
        PeerBehavior::default().with(|b| b.refuse_client_buffer = true),
        true,
    );
    assert!(reg_shm(&mut f.host, 10, 11, 31, &buf, 4, 4).unwrap());
    assert!(f.host.has_staged_candidate());
    assert!(f.host.client_buffer_ids().contains(&10));
    assert!(!f.host.client_buffer_refused(11));
    f.host.commit_candidate_on_vblank().unwrap();
    assert!(!f.host.client_buffer_ids().contains(&10));
    assert!(f.host.client_buffer_refused(11));
    f.host.shutdown();
}

#[test]
fn abandoned_candidate_moves_device_to_new_renderer_across_commit_and_capture() {
    let _clock = ScopedRespawnClock::install();

    let mut f = staged_fixture(PeerBehavior::default(), true);
    abandon_after_release(&mut f);
    assert_moves_new(&mut f, 0);
    f.host.shutdown();

    let mut f = staged_fixture(PeerBehavior::default(), true);
    f.host.crash_staged_candidate();
    f.host.set_output_viewport(1, 320.0, 0.0, 150).unwrap();
    f.host.release_staged_candidate();
    assert_moves_new(&mut f, 0);
    f.host.shutdown();

    let mut f = staged_fixture(PeerBehavior::default(), true);
    abandon_after_release(&mut f);
    f.host.begin_candidate_reload(pb(BIN_C)).unwrap();
    f.host.abort_candidate_reload();
    assert_moves_new(&mut f, 0);
    f.host.shutdown();

    let mut f = staged_fixture(PeerBehavior::default(), true);
    abandon_after_release(&mut f);
    f.host.begin_candidate_reload(pb(BIN_C)).unwrap();
    assert_not_running(sub(&mut f.host, 1), true);
    f.host.wait_for_warmup();
    assert_eq!(f.launches.lock().unwrap().last(), Some(&pb(BIN_B)));
    assert!(f.host.is_running());
    assert_eq!(f.host.staged_candidate_binary(), Some(Path::new(BIN_C)));
    f.host.shutdown();

    let cfg = RenderDaemonConfig {
        max_consecutive_respawns: 1,
        ..sync_cfg()
    };
    let mut f = staged_fixture_with(cfg, PeerBehavior::default(), true);
    f.host.crash_active();
    assert!(f.host.set_output_viewport(1, 100.0, 0.0, 100).is_err());
    f.host.wait_for_warmup();
    assert!(f.host.is_running());
    f.host.set_output_viewport(1, 100.0, 0.0, 100).unwrap();
    abandon_after_release(&mut f);
    assert_moves_new(&mut f, 1);
    f.host.shutdown();

    let mut f = staged_fixture(PeerBehavior::default(), true);
    f.host
        .stage_theme_bundle("paper", None, Trust::BuiltIn)
        .unwrap();
    submit_ok(&mut f.host, 1);
    abandon_after_release(&mut f);
    let cap = f.host.submit_capture(cap_req(1, 8, 8)).unwrap();
    assert!(matches!(
        cap,
        CaptureOutcome::DaemonFailed {
            reason: DaemonFailureReason::NotRunning,
            recovering: true,
            ..
        }
    ));
    f.host.wait_for_warmup();
    assert_eq!(f.launches.lock().unwrap().last(), Some(&pb(BIN_B)));
    assert_eq!(
        f.restarted.log().staged_themes,
        vec![staged("paper", None, Trust::BuiltIn)]
    );
    f.host.shutdown();
}

#[test]
fn each_daemon_request_waits_on_the_watchdog_of_where_it_runs() {
    let mut f = staged_fixture(PeerBehavior::default(), true);
    let h = &mut f.host;
    let (frame, req) = (DAEMON_FRAME_WATCHDOG, DAEMON_REQUEST_WATCHDOG);
    let obs = crate::clock::patience::observe();

    let buf = shm_memfd("wd-buf", 4, 4);
    assert!(reg_shm(h, 10, 10, 31, &buf, 4, 4).unwrap());
    assert_eq!(obs.given(LOOP_FRAME_ANSWER), vec![frame; 2]);
    cfg_def(h, 2);
    assert_eq!(obs.given(LOOP_REQUEST_ANSWER), vec![req; 2]);
    assert!(h
        .register_raster_image(77, 1, 1, &[0, 0, 0, 255], true)
        .unwrap());
    assert_eq!(obs.given(LOOP_REQUEST_ANSWER), vec![req; 3]);
    submit_ok(h, 1);
    assert_eq!(obs.given(LOOP_FRAME_ANSWER), vec![frame; 3]);
    assert!(obs.given(WARMUP_THREAD_ANSWER).is_empty());
    h.shutdown();
}

#[test]
fn an_active_daemon_that_cannot_take_a_message_is_replaced() {
    let mut f = staged_fixture(PeerBehavior::default(), false);
    f.host.crash_active();
    assert!(f.host.release_client_buffer(9).is_err());
    assert_eq!(f.host.total_failures(), 1);
    assert!(!f.host.is_running());
    assert!(f.host.drop_source_color_description(7).is_ok());
    assert_eq!(f.host.total_failures(), 1);
    f.host.wait_for_warmup();
    assert!(f.host.is_running());
    f.host.shutdown();
}

#[test]
fn render_mode_forced_tier_failure_broker_suspend_and_file_following() {
    use super::super::render_mode::RenderMode;
    use crate::compositor::hardware_render_mode::RenderModeState;

    let launcher = ScriptedLauncher::sync(Vec::new()).with_fallback(PeerBehavior::default(), tel());
    let tiers = Arc::clone(&launcher.forced_tiers);
    let cfg = RenderDaemonConfig {
        forced_tier: Some(Tier::Gles3),
        ..sync_cfg()
    };
    let (mut host, _c) = render_mode_host(cfg, launcher);
    assert_eq!(host.active_capabilities().unwrap().backend, Tier::Gles3);
    host.crash_active();
    assert!(host.set_output_viewport(1, 0.0, 0.0, 100).is_err());
    host.wait_for_warmup();
    assert!(host.is_running());
    assert_eq!(
        host.begin_candidate_reload_and_wait(pb(BIN_B))
            .unwrap()
            .backend,
        Tier::Gles3
    );
    assert_eq!(*tiers.lock().unwrap(), vec![Some(Tier::Gles3); 3]);

    host.apply_render_mode(RenderMode::Tier(Tier::Cpu), pb(BIN_B));
    assert!(!host.has_staged_candidate());
    assert_not_running(sub(&mut host, 1), true);
    host.wait_for_warmup();
    assert_eq!(host.active_capabilities().unwrap().backend, Tier::Cpu);
    assert_eq!(tiers.lock().unwrap().last(), Some(&Some(Tier::Cpu)));
    assert_eq!(host.client_buffer_ids(), vec![7]);
    submit_ok(&mut host, 1);

    host.apply_render_mode(RenderMode::Auto, pb(BIN_B));
    assert!(host.poll_warmup() || host.daemon_warming());
    host.wait_for_warmup();
    assert!(host.is_running());
    assert_eq!(tiers.lock().unwrap().last(), Some(&None));
    assert_eq!(tiers.lock().unwrap().len(), 5);
    host.shutdown();

    let mk_no_vk = || {
        ScriptedLauncher::sync(Vec::new())
            .with_fallback(PeerBehavior::default(), tel())
            .without_tier(Tier::Vulkan)
    };
    let launcher = mk_no_vk();
    let tiers = Arc::clone(&launcher.forced_tiers);
    let cfg = RenderDaemonConfig {
        forced_tier: Some(Tier::Vulkan),
        ..sync_cfg()
    };
    let mut host = RenderDaemonHost::with_launcher(cfg, Box::new(launcher));
    let err = host.start_and_wait(pb(BIN_A)).unwrap_err();
    assert!(format!("{err:#}").contains("RendererHello failed"));
    assert!(!host.is_running() && !host.daemon_warming());
    assert_eq!(*tiers.lock().unwrap(), vec![Some(Tier::Vulkan)]);

    let launcher = mk_no_vk();
    let tiers = Arc::clone(&launcher.forced_tiers);
    let (mut host, _c) = render_mode_host(sync_cfg(), launcher);
    host.apply_render_mode(RenderMode::Tier(Tier::Vulkan), pb(BIN_A));
    host.poll_warmup();
    host.wait_for_warmup();
    assert!(!host.is_running());
    assert!(host.take_restart_failure().is_some());
    let seen = tiers.lock().unwrap().clone();
    assert!(seen[0].is_none() && seen.len() > 1);
    assert!(seen[1..].iter().all(|t| *t == Some(Tier::Vulkan)));
    assert!(matches!(
        sub(&mut host, 1),
        FrameOutcome::DaemonFailed {
            reason: DaemonFailureReason::NotRunning,
            ..
        }
    ));
    assert_eq!(host.client_buffer_ids(), vec![7]);
    host.shutdown();

    let t = tel();
    let launcher =
        ScriptedLauncher::sync(Vec::new()).with_fallback(PeerBehavior::default(), t.clone());
    let launches = Arc::clone(&launcher.launches);
    let (mut host, _c) = render_mode_host(sync_cfg(), launcher);
    submit_ok(&mut host, 1);
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.apply_render_mode(RenderMode::Broker, pb(BIN_A));
    assert!(host.suspended() && !host.is_running());
    for _ in 0..3 {
        assert_not_running(sub(&mut host, 1), false);
        assert!(!host.poll_warmup());
    }
    assert!(!reload::needs_candidate(&host, |_| true));
    host.restart_on(pb(BIN_B));
    assert!(!host.poll_warmup() && !host.daemon_warming());
    assert!(host.begin_candidate_reload(pb(BIN_B)).is_err());
    assert_eq!(launches.lock().unwrap().len(), 1);
    assert!(host.output_swapchain(1).is_some());
    assert_eq!(host.client_buffer_ids(), vec![7]);
    let before = t.log().buffers_registered;
    host.apply_render_mode(RenderMode::Tier(Tier::Gles3), pb(BIN_B));
    assert!(!host.suspended());
    host.poll_warmup();
    host.wait_for_warmup();
    assert_eq!(host.active_capabilities().unwrap().backend, Tier::Gles3);
    assert_eq!(launches.lock().unwrap().last(), Some(&pb(BIN_B)));
    assert_eq!(t.log().buffers_registered, before + 1);
    submit_ok(&mut host, 1);
    host.shutdown();

    let launcher = ScriptedLauncher::sync(Vec::new()).with_fallback(PeerBehavior::default(), tel());
    let tiers = Arc::clone(&launcher.forced_tiers);
    let (mut host, _c) = render_mode_host(sync_cfg(), launcher);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(super::super::render_mode::FILE_NAME);
    let mut state = RenderModeState::in_directory(dir.path());
    let (mut gave_up, mut run_gave_up) = (Some(pb(BIN_A)), None);
    seeddesk_atomic_file::write(&file, b"gles\n").unwrap();
    assert!(state.follow_file(
        Path::new(BIN_A),
        [(Some(&mut host), &mut run_gave_up), (None, &mut gave_up)]
    ));
    assert_eq!(gave_up, None);
    host.poll_warmup();
    host.wait_for_warmup();
    assert_eq!(host.active_capabilities().unwrap().backend, Tier::Gles3);
    assert_eq!(*tiers.lock().unwrap(), vec![None, Some(Tier::Gles3)]);
    submit_ok(&mut host, 1);
    seeddesk_atomic_file::write(&file, b"GLES").unwrap();
    assert!(!state.follow_file(Path::new(BIN_A), [(Some(&mut host), &mut run_gave_up)]));
    assert!(!host.poll_warmup());
    assert_eq!(tiers.lock().unwrap().len(), 2);
    seeddesk_atomic_file::write(&file, b"broker").unwrap();
    assert!(state.follow_file(Path::new(BIN_A), [(Some(&mut host), &mut run_gave_up)]));
    assert!(host.suspended() && !host.is_running() && !host.poll_warmup());
    assert_eq!(tiers.lock().unwrap().len(), 2);
    host.shutdown();
}

#[test]
fn new_renderer_restart_failure_give_up_and_untaken_error_isolation() {
    let _clock = ScopedRespawnClock::install();
    let (old_first, rel) = held("old-first");
    let launcher =
        ScriptedLauncher::sync(vec![old_first.tel()]).with_fallback(peer("new-renderer"), tel());
    let launches = Arc::clone(&launcher.launches);
    let mut host = RenderDaemonHost::with_launcher(sync_cfg(), Box::new(launcher));
    host.start(pb(BIN_A)).unwrap();
    restart_single(&mut host, &mut None, Path::new(BIN_B), true);
    assert!(!host.poll_warmup());
    rel.send(()).unwrap();
    host.wait_for_one_warmup();
    assert!(!host.is_running() && host.daemon_warming());
    host.wait_for_warmup();
    assert_build(&host, "new-renderer");
    assert_eq!(*launches.lock().unwrap(), [BIN_A, BIN_B].map(pb));
    assert!(host.take_start_failure().is_none());
    host.shutdown();

    let broken = peer("broken-new").with(|b| b.fail_ping = true);
    let launcher = ScriptedLauncher::sync(vec![def_peer()]).with_fallback(broken, tel());
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    cfg_def(&mut host, 1);
    host.stage_theme_bundle("paper", None, Trust::BuiltIn)
        .unwrap();
    submit_ok(&mut host, 1);
    restart_single(&mut host, &mut None, Path::new(BIN_B), true);
    let _ = sub(&mut host, 1);
    host.wait_for_warmup();
    assert!(host.take_restart_failure().is_some());
    assert!(host.take_restart_failure().is_none());
    for _ in 0..3 {
        assert_not_running(sub(&mut host, 1), false);
        assert!(!host.poll_warmup());
    }
    // Retried once with Original, which fails too: the renderer is at
    // fault, and the theme stays.
    assert_eq!(launches.lock().unwrap().len(), 3);
    assert_eq!(
        host.active_theme_bundle().map(|t| t.theme_name.as_str()),
        Some("paper")
    );
    assert!(host.quarantined_themes.is_empty());
    assert!(host.output_swapchain(1).is_some());
    host.shutdown();

    let launcher = ScriptedLauncher::sync(vec![def_peer()]);
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    restart_single(&mut host, &mut None, Path::new(BIN_B), false);
    assert!(host.take_restart_failure().is_some());
    assert!(!host.is_running() && !host.poll_warmup() && !host.daemon_warming());
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.shutdown();

    let missing = pb("/gen-n/seeddesk-renderer");
    let launcher = ScriptedLauncher::sync(vec![def_peer()]).with_fallback(peer("working"), tel());
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    cfg_def(&mut host, 1);
    let shown = submit_ok(&mut host, 1);
    host.mark_slot_displayed(1, shown);
    let mut given_up = None;
    restart_single(&mut host, &mut given_up, &missing, false);
    host.poll_warmup();
    assert!(reload::note_restart_failure(
        1_u32,
        &mut host,
        &mut given_up
    ));
    assert_eq!(given_up.as_ref(), Some(&missing));
    assert!(!host.is_running());
    assert_eq!(host.scanout_slots(1).0, Some(shown));
    restart_single(&mut host, &mut given_up, Path::new(BIN_B), true);
    assert_eq!(given_up, None);
    let _ = sub(&mut host, 1);
    host.wait_for_warmup();
    assert!(!reload::note_restart_failure(
        1_u32,
        &mut host,
        &mut given_up
    ));
    assert_eq!(given_up, None);
    assert_build(&host, "working");
    submit_ok(&mut host, 1);
    host.shutdown();

    let launcher = ScriptedLauncher::sync(vec![def_peer()]).with_fallback(peer("working"), tel());
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    let mut given_up = None;
    restart_single(&mut host, &mut given_up, &missing, false);
    restart_single(&mut host, &mut given_up, Path::new(BIN_B), true);
    host.poll_warmup();
    assert!(!reload::note_restart_failure(
        1_u32,
        &mut host,
        &mut given_up
    ));
    host.wait_for_warmup();
    assert!(!reload::note_restart_failure(
        1_u32,
        &mut host,
        &mut given_up
    ));
    assert_eq!(given_up, None);
    assert_build(&host, "working");
    host.shutdown();

    for working_next in [true, false] {
        let f_peer = PeerBehavior::default().with(|b| b.fail_hello = true).tel();
        let mut launcher = ScriptedLauncher::sync(vec![f_peer]);
        if working_next {
            launcher = launcher.with_fallback(peer("working"), tel());
        }
        let mut host = RenderDaemonHost::with_launcher(sync_cfg(), Box::new(launcher));
        host.start(pb(BIN_A)).unwrap();
        host.wait_for_one_warmup();
        let mut given_up = None;
        let next = if working_next {
            Path::new(BIN_B)
        } else {
            missing.as_path()
        };
        restart_single(&mut host, &mut given_up, next, working_next);
        assert!(host.take_start_failure().is_none());
        if working_next {
            host.poll_warmup();
            host.wait_for_warmup();
            assert_build(&host, "working");
        } else {
            assert!(reload::note_restart_failure(
                1_u32,
                &mut host,
                &mut given_up
            ));
            assert_eq!(given_up.as_ref(), Some(&missing));
        }
        host.shutdown();
    }

    let broken = peer("broken").with(|b| b.fail_hello = true);
    let launcher = ScriptedLauncher::sync(vec![def_peer()]).with_fallback(broken, tel());
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    let mut given_up = None;
    restart_single(&mut host, &mut given_up, Path::new(BIN_B), true);
    host.poll_warmup();
    host.wait_for_warmup();
    assert!(reload::note_restart_failure(
        1_u32,
        &mut host,
        &mut given_up
    ));
    assert_eq!(given_up.as_deref(), Some(Path::new(BIN_B)));
    assert_eq!(launches.lock().unwrap().len(), 2);
    restart_single(&mut host, &mut given_up, Path::new(BIN_B), true);
    host.poll_warmup();
    assert!(!host.daemon_warming());
    assert_eq!(launches.lock().unwrap().len(), 2);
    assert_eq!(given_up.as_deref(), Some(Path::new(BIN_B)));
    host.shutdown();
}

#[test]
fn a_restart_that_dies_taking_the_bundle_retries_with_original_and_quarantines_it() {
    let _clock = ScopedRespawnClock::install();
    let theme = ("repository:demo:calm", Some("/bundles/calm"));
    let key = (theme.0.to_owned(), theme.1.map(str::to_owned));
    let tn = tel();
    let new = peer("new-renderer").with(|b| b.crash_on_bundle = true);
    let launcher = ScriptedLauncher::sync(vec![def_peer()]).with_fallback(new, tn.clone());
    let launches = Arc::clone(&launcher.launches);
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    cfg_def(&mut host, 1);
    host.stage_theme_bundle(theme.0, theme.1, Trust::AssetRepoExternal)
        .unwrap();
    submit_ok(&mut host, 1);
    restart_single(&mut host, &mut None, Path::new(BIN_B), true);
    host.poll_warmup();
    host.wait_for_warmup();
    assert_build(&host, "new-renderer");
    assert_eq!(*launches.lock().unwrap(), [BIN_A, BIN_B, BIN_B].map(pb));
    assert!(host.take_restart_failure().is_none());
    assert!(host.quarantined_themes.contains(&key));
    assert_eq!(
        tn.log().staged_themes,
        vec![
            staged(theme.0, theme.1, Trust::AssetRepoExternal),
            staged("original", None, Trust::Clear)
        ]
    );
    assert_eq!(
        host.active_theme_bundle().map(|t| t.theme_name.as_str()),
        Some("original")
    );
    // Asked for again, it stays quarantined: Original is drawn.
    host.stage_theme_bundle(theme.0, theme.1, Trust::AssetRepoExternal)
        .unwrap();
    submit_ok(&mut host, 1);
    assert_eq!(tn.log().staged_themes.len(), 2);
    host.shutdown();
}

#[test]
fn a_theme_picked_during_a_restart_retry_stays_whether_the_retry_fails_or_takes_over() {
    let _clock = ScopedRespawnClock::install();
    let theme = ("repository:demo:calm", Some("/bundles/calm"));
    for retry_fails in [true, false] {
        let crash = peer("new-crash").with(|b| b.crash_on_bundle = true);
        let (retry, release) = held("new-retry");
        let retry = retry.with(|b| b.crash_on_bundle = retry_fails);
        let launcher = ScriptedLauncher::sync(vec![def_peer(), crash.tel(), retry.tel()]);
        let launches = Arc::clone(&launcher.launches);
        let mut host = start_with(sync_cfg(), launcher, BIN_A);
        cfg_def(&mut host, 1);
        host.stage_theme_bundle(theme.0, theme.1, Trust::AssetRepoExternal)
            .unwrap();
        submit_ok(&mut host, 1);
        restart_single(&mut host, &mut None, Path::new(BIN_B), true);
        host.poll_warmup();
        // The first attempt dies taking the bundle; its retry then waits
        // for `release` to greet.
        while !host.restart_retry {
            host.wait_for_one_warmup();
        }
        assert!(host.daemon_warming(), "the retry warms up");
        assert_eq!(
            host.active_theme_bundle().map(|t| t.theme_name.as_str()),
            Some("original")
        );
        host.stage_theme_bundle("paper", None, Trust::BuiltIn)
            .unwrap();
        release.send(()).unwrap();
        host.wait_for_warmup();
        assert_eq!(launches.lock().unwrap().len(), 3);
        assert_eq!(
            host.take_restart_failure().is_some(),
            retry_fails,
            "retry_fails={retry_fails}"
        );
        if !retry_fails {
            assert_build(&host, "new-retry");
        }
        assert_eq!(
            host.active_theme_bundle().map(|t| t.theme_name.as_str()),
            Some("paper"),
            "retry_fails={retry_fails}"
        );
        assert!(host.quarantined_themes.is_empty());
        host.shutdown();
    }
}

#[test]
fn frame_particles_respect_protocol_minor_and_sync_full_ring_safely() {
    use seeddesk_core::renderer_protocol::{
        decode_frame_particles, FrameParticle, FrameParticleLayer, RENDERER_FRAME_PARTICLES_MINOR,
    };

    let sample = [FrameParticle {
        layer: FrameParticleLayer::Front,
        sprite: 4,
        custom_sprite_id: 0,
        centre: [24.0, 18.0],
        axis: [1.0, 0.0],
        extent: [5.0, 3.0],
        flip: 1.0,
        colour: [0.8, 0.2, 0.1, 1.0],
        glow: 0.3,
        variant: 0.5,
    }];

    // Modern daemon (minor >= RENDERER_FRAME_PARTICLES_MINOR) receives encoded particles.
    let (mut host, tel) = start_single(PeerBehavior::default(), BIN_A);
    assert!(host.supports_frame_particles());
    cfg_def(&mut host, 1);
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &sample,
        ..frame_req(1, b"delta-with-particles")
    })
    .unwrap();
    let sent = tel.log().particle_payloads.last().cloned().flatten();
    assert_eq!(
        decode_frame_particles(&sent.expect("modern daemon receives particles")).unwrap(),
        sample
    );
    // Empty particle frames omit the optional slice.
    host.submit_frame(frame_req(1, &[])).unwrap();
    assert_eq!(tel.log().particle_payloads.last().cloned().flatten(), None);
    host.shutdown();

    // Older daemon (minor < RENDERER_FRAME_PARTICLES_MINOR) reports unsupported and omits slice.
    let older =
        PeerBehavior::default().with(|b| b.protocol_minor = RENDERER_FRAME_PARTICLES_MINOR - 1);
    let (mut host, tel) = start_single(older, BIN_A);
    assert!(!host.supports_frame_particles());
    cfg_def(&mut host, 1);
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &sample,
        ..frame_req(1, b"older-delta")
    })
    .unwrap();
    assert_eq!(tel.log().particle_payloads.last().cloned().flatten(), None);
    host.shutdown();

    // Custom particle sprites require RENDERER_CUSTOM_PARTICLES_MINOR (SDP2), avoid resending
    // unchanged bitmaps across repeated frames, re-send on bitmap change, and re-send fresh after
    // daemon restart.
    use seeddesk_core::desktop_protocol::CustomParticleSprite;
    use seeddesk_core::renderer_protocol::{
        decode_frame_particles_with_sprites, FrameParticleSprite, RENDERER_CUSTOM_PARTICLES_MINOR,
    };
    let mut rgba = vec![0_u8; 4 * 4 * 4];
    for y in 1..3 {
        for x in 1..3 {
            let idx = (y * 4 + x) * 4;
            rgba[idx] = 255;
            rgba[idx + 3] = 255;
        }
    }
    let custom_sprite = CustomParticleSprite {
        id: 77,
        width: 4,
        height: 4,
        tumble_shade: false,
        rgba: Arc::from(rgba.clone()),
    };
    let expected_wire_sprite = FrameParticleSprite {
        id: custom_sprite.id,
        width: custom_sprite.width,
        height: custom_sprite.height,
        tumble_shade: custom_sprite.tumble_shade,
        rgba: rgba.clone(),
    };
    let custom_particle = [FrameParticle {
        custom_sprite_id: custom_sprite.id,
        ..sample[0]
    }];

    let (ta, tb) = (PeerTelemetry::default(), PeerTelemetry::default());
    let pa = PeerBehavior::default().with(|b| b.crash_on_frame = Some(4));
    let launcher =
        ScriptedLauncher::sync(vec![(pa, ta.clone())]).with_fallback(peer("daemon-b"), tb.clone());
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    assert!(host.supports_custom_particle_sprites());
    cfg_def(&mut host, 1);

    // Frame 1: first upload includes the bitmap in SDP2.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &custom_particle,
        frame_particle_sprites: std::slice::from_ref(&custom_sprite),
        ..frame_req(1, b"delta-with-custom-particles-1")
    })
    .unwrap();
    let sent1 = ta.log().particle_payloads.last().cloned().flatten();
    let (decoded_sprites1, decoded_particles1) =
        decode_frame_particles_with_sprites(&sent1.expect("frame 1 receives SDP2")).unwrap();
    assert_eq!(decoded_sprites1, vec![expected_wire_sprite.clone()]);
    assert_eq!(decoded_particles1, custom_particle);

    // Frame 2: unchanged sprite bitmap is NOT re-sent (empty sprite table in SDP2).
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &custom_particle,
        frame_particle_sprites: std::slice::from_ref(&custom_sprite),
        ..frame_req(1, b"delta-with-custom-particles-2")
    })
    .unwrap();
    let sent2 = ta.log().particle_payloads.last().cloned().flatten();
    let (decoded_sprites2, decoded_particles2) =
        decode_frame_particles_with_sprites(&sent2.expect("frame 2 receives cached SDP2")).unwrap();
    assert!(
        decoded_sprites2.is_empty(),
        "repeated frame must not resend unchanged custom sprite bitmap"
    );
    assert_eq!(decoded_particles2, custom_particle);

    // Frame 3: changed bitmap digest under the same id re-uploads the new bitmap.
    let mut updated_rgba = rgba.clone();
    updated_rgba[(4 + 1) * 4 + 1] = 180;
    let updated_sprite = CustomParticleSprite {
        rgba: Arc::from(updated_rgba.clone()),
        ..custom_sprite.clone()
    };
    let expected_updated_wire = FrameParticleSprite {
        rgba: updated_rgba,
        ..expected_wire_sprite.clone()
    };
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &custom_particle,
        frame_particle_sprites: std::slice::from_ref(&updated_sprite),
        ..frame_req(1, b"delta-with-custom-particles-3")
    })
    .unwrap();
    let sent3 = ta.log().particle_payloads.last().cloned().flatten();
    let (decoded_sprites3, _) =
        decode_frame_particles_with_sprites(&sent3.expect("frame 3 receives updated SDP2"))
            .unwrap();
    assert_eq!(decoded_sprites3, vec![expected_updated_wire.clone()]);

    // Frame 4 crashes daemon-a and respawns daemon-b; frame 5 re-sends the bitmap to daemon-b.
    let crashed = host
        .submit_frame(FrameSubmitRequest {
            frame_particles: &custom_particle,
            frame_particle_sprites: std::slice::from_ref(&updated_sprite),
            ..frame_req(1, b"delta-triggers-crash-4")
        })
        .unwrap();
    assert!(matches!(crashed, FrameOutcome::DaemonFailed { .. }));
    host.wait_for_warmup();
    let recovered = host
        .submit_frame(FrameSubmitRequest {
            frame_particles: &custom_particle,
            frame_particle_sprites: std::slice::from_ref(&updated_sprite),
            ..frame_req(1, b"delta-after-respawn-5")
        })
        .unwrap();
    assert!(matches!(recovered, FrameOutcome::Presented { .. }));
    let sent_after_restart = tb.log().particle_payloads.last().cloned().flatten();
    let (decoded_restart_sprites, decoded_restart_particles) = decode_frame_particles_with_sprites(
        &sent_after_restart.expect("respawned daemon receives fresh SDP2"),
    )
    .unwrap();
    assert_eq!(decoded_restart_sprites, vec![expected_updated_wire]);
    assert_eq!(decoded_restart_particles, custom_particle);
    host.shutdown();

    let pre_custom =
        PeerBehavior::default().with(|b| b.protocol_minor = RENDERER_CUSTOM_PARTICLES_MINOR - 1);
    let (mut host, tel) = start_single(pre_custom, BIN_A);
    assert!(host.supports_frame_particles());
    assert!(!host.supports_custom_particle_sprites());
    cfg_def(&mut host, 1);
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &custom_particle,
        frame_particle_sprites: &[custom_sprite],
        ..frame_req(1, b"pre-custom-delta")
    })
    .unwrap();
    assert_eq!(tel.log().particle_payloads.last().cloned().flatten(), None);
    host.shutdown();
}

/// Host custom particle sprite tracking mirrors the daemon's 16-entry eviction in lockstep when
/// wrapping past 16 sprites, and clears its upload tracking on any `FrameStatus::Rejected` so a
/// rejected frame carrying a 17th sprite can never leave sprite #1 silently un-uploaded.
#[test]
fn custom_particle_sprite_eviction_lockstep_and_rejected_frame_recovery() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_core::desktop_protocol::{CustomParticleSprite, MAX_CUSTOM_PARTICLE_SPRITES};
    use seeddesk_core::renderer_protocol::{
        decode_frame_particles_with_sprites, FrameParticleLayer,
    };

    let make_sprite = |id: u64| {
        let mut rgba = vec![0_u8; 4 * 4 * 4];
        for y in 1..3 {
            for x in 1..3 {
                let idx = (y * 4 + x) * 4;
                rgba[idx] = (id as u8).saturating_mul(13).max(1);
                rgba[idx + 3] = 255;
            }
        }
        CustomParticleSprite {
            id,
            width: 4,
            height: 4,
            tumble_shade: false,
            rgba: Arc::from(rgba),
        }
    };
    let make_particle = |id: u64| FrameParticle {
        layer: FrameParticleLayer::Front,
        sprite: 0,
        custom_sprite_id: id,
        centre: [24.0, 24.0],
        axis: [1.0, 0.0],
        extent: [6.0, 6.0],
        flip: 1.0,
        colour: [1.0, 0.5, 0.25, 1.0],
        glow: 0.0,
        variant: 0.0,
    };

    // Part 1: > 16 eviction lockstep.
    let (mut host, tel) = start_single(PeerBehavior::default(), BIN_A);
    cfg_def(&mut host, 1);
    let sprites_1_to_16: Vec<CustomParticleSprite> = (1..=MAX_CUSTOM_PARTICLE_SPRITES as u64)
        .map(make_sprite)
        .collect();
    let particles_1_to_16: Vec<FrameParticle> = (1..=MAX_CUSTOM_PARTICLE_SPRITES as u64)
        .map(make_particle)
        .collect();
    let sprite_17 = make_sprite(17);

    // Frame 1: uploads all 16 sprites.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &particles_1_to_16,
        frame_particle_sprites: &sprites_1_to_16,
        ..frame_req(1, b"evict-1")
    })
    .unwrap();
    let (s1, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(s1.len(), MAX_CUSTOM_PARTICLE_SPRITES);

    // Frame 2: reusing sprite 1 hits cache (0 bitmaps sent).
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &[make_particle(1)],
        frame_particle_sprites: &sprites_1_to_16,
        ..frame_req(1, b"evict-2")
    })
    .unwrap();
    let (s2, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert!(s2.is_empty(), "sprite 1 must hit cache before eviction");

    // Frame 3: introducing sprite 17 evicts unreferenced 1..=16 in lockstep with the daemon.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &[make_particle(17)],
        frame_particle_sprites: std::slice::from_ref(&sprite_17),
        ..frame_req(1, b"evict-3")
    })
    .unwrap();
    let (s3, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(s3.iter().map(|s| s.id).collect::<Vec<_>>(), vec![17]);

    // Frame 4: reusing sprite 1 after eviction MUST re-send sprite 1's bitmap.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &[make_particle(1)],
        frame_particle_sprites: &sprites_1_to_16,
        ..frame_req(1, b"evict-4")
    })
    .unwrap();
    let (s4, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        s4.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![1],
        "host must re-send sprite 1 after >16 eviction"
    );
    host.shutdown();

    // Part 2: a rejected frame carrying sprite 17 clears host tracking so the next frame using
    // sprite 1 re-sends its bitmap (defense-in-depth against any daemon-side rejection).
    let rejecting = PeerBehavior::default().with(|b| b.reject_on_frame = Some(2));
    let (mut host, tel) = start_single(rejecting, BIN_A);
    cfg_def(&mut host, 1);

    // Frame 1: upload sprites 1..=16.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &particles_1_to_16,
        frame_particle_sprites: &sprites_1_to_16,
        ..frame_req(1, b"rej-1")
    })
    .unwrap();

    // Frame 2: rejected frame carrying sprite 17.
    let outcome2 = host
        .submit_frame(FrameSubmitRequest {
            frame_particles: &[make_particle(17)],
            frame_particle_sprites: std::slice::from_ref(&sprite_17),
            ..frame_req(1, b"rej-2")
        })
        .unwrap();
    assert!(matches!(
        outcome2,
        FrameOutcome::Presented {
            status: FrameStatus::Rejected,
            ..
        }
    ));

    // Frame 3: referencing sprite 1 re-uploads sprite 1 cleanly rather than assuming daemon cache.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &[make_particle(1)],
        frame_particle_sprites: &sprites_1_to_16,
        ..frame_req(1, b"rej-3")
    })
    .unwrap();
    let (s_after_rej, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        s_after_rej.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![1],
        "host must re-send sprite 1 after a rejected frame"
    );
    host.shutdown();

    // Part 3: strict-subset divergence after a rejected frame (`D = {1..=16}`, `H = ∅`):
    // Frame 3 sends `{1, 2, 3}` (`H = {1, 2, 3}`), then frame 4 sends `{1, 17..=29}` (`13` new
    // sprites: `3 + 13 == 16` on host, while `16 + 13 > 16` evicts `2..=16` on daemon). Because
    // host conservatively retains only `active_ids` whenever uploading new sprites, frame 5
    // referencing sprite `2` MUST re-send sprite `2`'s bitmap (`H ⊆ D` preserved inductively).
    let rejecting_subset = PeerBehavior::default().with(|b| b.reject_on_frame = Some(2));
    let (mut host, tel) = start_single(rejecting_subset, BIN_A);
    cfg_def(&mut host, 1);

    // Frame 1: D = {1..=16}, H = {1..=16}.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &particles_1_to_16,
        frame_particle_sprites: &sprites_1_to_16,
        ..frame_req(1, b"subset-1")
    })
    .unwrap();

    // Frame 2 (Rejected): H cleared to ∅ while D remains {1..=16}.
    let rej = host
        .submit_frame(FrameSubmitRequest {
            frame_particles: &[make_particle(1)],
            frame_particle_sprites: &sprites_1_to_16[..1],
            ..frame_req(1, b"subset-2-rejected")
        })
        .unwrap();
    assert!(matches!(
        rej,
        FrameOutcome::Presented {
            status: FrameStatus::Rejected,
            ..
        }
    ));

    // Frame 3: sends {1, 2, 3} -> H = {1, 2, 3}.
    let particles_1_2_3: Vec<FrameParticle> = [1, 2, 3].into_iter().map(make_particle).collect();
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &particles_1_2_3,
        frame_particle_sprites: &sprites_1_to_16[..3],
        ..frame_req(1, b"subset-3")
    })
    .unwrap();
    let (s_sub3, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        s_sub3.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    // Frame 4: sends {1, 17..=29} (13 new sprites; 3 + 13 == 16). Host reuses sprite 1, uploads
    // 17..=29, and drops inactive {2, 3} from H so H = {1, 17..=29} ⊆ D.
    let mut sprites_f4 = vec![sprites_1_to_16[0].clone()];
    let mut particles_f4 = vec![make_particle(1)];
    for id in 17..=29_u64 {
        sprites_f4.push(make_sprite(id));
        particles_f4.push(make_particle(id));
    }
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &particles_f4,
        frame_particle_sprites: &sprites_f4,
        ..frame_req(1, b"subset-4")
    })
    .unwrap();
    let (s_sub4, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        s_sub4.iter().map(|s| s.id).collect::<Vec<_>>(),
        (17..=29_u64).collect::<Vec<_>>(),
        "frame 4 must reuse cached sprite 1 and upload only 17..=29"
    );

    // Frame 5: references sprite 2 -> MUST re-send sprite 2's bitmap.
    host.submit_frame(FrameSubmitRequest {
        frame_particles: &[make_particle(2)],
        frame_particle_sprites: &sprites_1_to_16[1..2],
        ..frame_req(1, b"subset-5")
    })
    .unwrap();
    let (s_sub5, _) = decode_frame_particles_with_sprites(
        &tel.log()
            .particle_payloads
            .last()
            .cloned()
            .flatten()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        s_sub5.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![2],
        "host must re-send sprite 2 after conservative retain dropped inactive sprites on upload"
    );
    host.shutdown();
}

/// A background goes into a slot neither on screen nor behind the broker's
/// last frame, whose GPU work may still read it, and the daemon is told that
/// slot so an unchanged background need not be drawn again.
#[test]
fn a_background_avoids_the_slot_behind_the_brokers_last_frame_and_names_it() {
    seeddesk_test_seal::seal_test!();
    let (mut host, telemetry, shown) = host_showing(PeerBehavior::default());
    assert!(host.supports_background_only());
    let background = |host: &mut RenderDaemonHost| {
        let outcome = host
            .submit_frame(FrameSubmitRequest {
                background_only: true,
                ..frame_req(5, &[])
            })
            .unwrap();
        match outcome {
            FrameOutcome::Presented { swapchain_slot, .. } => swapchain_slot,
            other => panic!("the daemon drew no background: {other:?}"),
        }
    };
    // The display still shows the daemon's last whole frame.
    let first = background(&mut host);
    assert_ne!(first, shown);
    let second = background(&mut host);
    assert!(![shown, first].contains(&second));
    // The broker's own frame replaced it.
    host.clear_scanout_slots(5);
    let mut behind = second;
    for _ in 0..6 {
        let next = background(&mut host);
        assert_ne!(next, behind);
        behind = next;
    }
    // A whole frame is not told of a background, nor the background after it.
    let whole = submit_ok(&mut host, 5);
    assert_ne!(whole, behind);
    background(&mut host);
    let named = telemetry.log().shown_slots.clone();
    assert_eq!(&named[1..4], [None, Some(first), Some(second)]);
    assert_eq!(&named[named.len() - 2..], [None, None]);
    host.shutdown();

    let older =
        PeerBehavior::default().with(|b| b.protocol_minor = RENDERER_BACKGROUND_ONLY_MINOR - 1);
    let (mut host, _) = start_single(older, BIN_A);
    assert!(
        !host.supports_background_only(),
        "an earlier daemon would draw the whole desktop"
    );
    host.shutdown();
}

#[test]
fn surface_effects_capability_tracks_protocol_minor_strips_dedups_and_guards_wire_cap() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_core::renderer_protocol::{
        CompositedSurfaceLayer, SurfaceDeform, SurfaceDeformLattice, SurfaceWindowEffect,
        SurfaceWindowEffectShader, MAX_FRAME_DEFORM_LATTICES, MAX_SURFACE_DEFORM_SIDE,
        RENDERER_SURFACE_EFFECTS_MINOR,
    };

    let sample = || {
        let base = CompositedSurfacePlacement {
            surface_id: 101,
            buffer_id: 1001,
            bounds: [10.0, 20.0, 100.0, 80.0],
            source_rect: [0.0; 4],
            clip: None,
            corner_radius: 0.0,
            opacity: 1.0,
            layer: CompositedSurfaceLayer::Window,
            above_shell: false,
            color_description_id: None,
            y_inverted: false,
            shows_host_card: false,
            deform: None,
            effect: None,
            chrome: None,
        };
        let lattice = SurfaceDeformLattice {
            lattice: [2, 2],
            frame: [10.0, 20.0, 100.0, 80.0],
            smooth: false,
            offsets: vec![[0.0, 0.0]; 4],
            shade: vec![0.0; 4],
        };
        let bent = CompositedSurfacePlacement {
            deform: Some(SurfaceDeform {
                lattice_index: 0,
                unbent_bounds: [10.0, 20.0, 100.0, 80.0],
                scale: [1.0, 1.0],
                pivot: [10.0, 20.0],
                translation: [0.0, 0.0],
            }),
            ..base.clone()
        };
        let effected = CompositedSurfacePlacement {
            surface_id: 102,
            buffer_id: 1002,
            effect: Some(SurfaceWindowEffect {
                shader: SurfaceWindowEffectShader::Builtin("wipe".to_owned()),
                uniforms: [0.0; 16],
                progress: 0.5,
                time_ms: Some(150),
                margin: [0.0; 4],
                unscaled_size: None,
                morph_reach: None,
                reads_backdrop: false,
                quality_cost: 0,
                frame: None,
            }),
            ..base
        };
        (vec![bent, effected], vec![lattice])
    };

    let (mut host, tel) = start_single(PeerBehavior::default(), BIN_A);
    assert!(host.supports_surface_effects());
    cfg_def(&mut host, 1);
    let (surfaces, lattices) = sample();
    host.set_frame_surfaces(1, Normal, false, surfaces, lattices)
        .unwrap();
    submit_ok(&mut host, 1);
    assert_eq!(
        tel.log().frame_surface_flags.last().cloned(),
        Some(vec![(101, true, false), (102, false, true)])
    );

    // Oversized SetFrameSurfaces (> 256 KiB, e.g. 64 maximal 17x17 shaded lattices) must be
    // refused locally WITHOUT killing or respawning the healthy daemon.
    let huge_lattices: Vec<_> = (0..MAX_FRAME_DEFORM_LATTICES)
        .map(|i| {
            let n = usize::from(MAX_SURFACE_DEFORM_SIDE) * usize::from(MAX_SURFACE_DEFORM_SIDE);
            SurfaceDeformLattice {
                lattice: [MAX_SURFACE_DEFORM_SIDE, MAX_SURFACE_DEFORM_SIDE],
                frame: [i as f32, 0.0, 400.0, 300.0],
                smooth: true,
                offsets: vec![[12.34567, -9.87654]; n],
                shade: vec![0.12345; n],
            }
        })
        .collect();
    let (mut huge_surfaces, _) = sample();
    huge_surfaces.pop();
    assert!(host
        .set_frame_surfaces(1, Normal, false, huge_surfaces, huge_lattices)
        .is_err());
    assert!(
        host.is_running(),
        "oversized SetFrameSurfaces must never kill the daemon"
    );
    assert_eq!(host.total_failures(), 0);
    submit_ok(&mut host, 1);
    host.shutdown();

    // Older daemon (minor < 15): strips deform/effect before dedup so repeated sends cost no IPC.
    let older =
        PeerBehavior::default().with(|b| b.protocol_minor = RENDERER_SURFACE_EFFECTS_MINOR - 1);
    let (mut host, tel) = start_single(older, BIN_A);
    assert!(!host.supports_surface_effects());
    cfg_def(&mut host, 1);
    let (surfaces1, lattices1) = sample();
    let (surfaces2, lattices2) = sample();
    host.set_frame_surfaces(1, Normal, false, surfaces1, lattices1)
        .unwrap();
    host.set_frame_surfaces(1, Normal, false, surfaces2, lattices2)
        .unwrap();
    submit_ok(&mut host, 1);
    assert_eq!(
        tel.log().frame_surface_flags.len(),
        1,
        "stripped minor<15 placements must deduplicate cleanly across consecutive frames"
    );
    assert_eq!(
        tel.log().frame_surface_flags.last().cloned(),
        Some(vec![(101, false, false), (102, false, false)])
    );
    host.shutdown();
}

/// Only a daemon from the first minor that draws a bend and an effect together is sent both on one
/// surface; the ones before it drew either alone, and reading both would end them.
#[test]
fn combined_surface_effects_are_supported_from_their_own_protocol_minor() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_core::renderer_protocol::{
        CompositedSurfaceLayer, SurfaceDeform, SurfaceDeformLattice, SurfaceWindowEffect,
        SurfaceWindowEffectShader, RENDERER_COMBINED_SURFACE_EFFECTS_MINOR,
        RENDERER_SURFACE_EFFECTS_MINOR,
    };
    let frame = [10.0, 20.0, 100.0, 80.0];
    let lattice = SurfaceDeformLattice {
        lattice: [2, 2],
        frame,
        smooth: false,
        offsets: vec![[0.0, 0.0]; 4],
        shade: Vec::new(),
    };
    let both = CompositedSurfacePlacement {
        surface_id: 101,
        buffer_id: 1001,
        bounds: frame,
        source_rect: [0.0; 4],
        clip: None,
        corner_radius: 0.0,
        opacity: 1.0,
        layer: CompositedSurfaceLayer::Window,
        above_shell: false,
        color_description_id: None,
        y_inverted: false,
        shows_host_card: false,
        deform: Some(SurfaceDeform {
            lattice_index: 0,
            unbent_bounds: frame,
            scale: [1.0, 1.0],
            pivot: [10.0, 20.0],
            translation: [0.0, 0.0],
        }),
        effect: Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(42),
            uniforms: [0.0; 16],
            progress: 0.5,
            time_ms: Some(150),
            margin: [0.0; 4],
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: false,
            quality_cost: 0,
            frame: None,
        }),
        chrome: None,
    };
    for (minor, alone, combined) in [
        (RENDERER_SURFACE_EFFECTS_MINOR - 1, false, false),
        (RENDERER_SURFACE_EFFECTS_MINOR, true, false),
        (RENDERER_COMBINED_SURFACE_EFFECTS_MINOR - 1, true, false),
        (RENDERER_COMBINED_SURFACE_EFFECTS_MINOR, true, true),
        (RENDERER_PROTOCOL_MINOR, true, true),
    ] {
        let peer = PeerBehavior::default().with(|b| b.protocol_minor = minor);
        let (mut host, telemetry) = start_single(peer, BIN_A);
        assert_eq!(host.supports_surface_effects(), alone, "minor {minor}");
        assert_eq!(
            host.supports_combined_surface_effects(),
            combined,
            "minor {minor}"
        );
        cfg_def(&mut host, 1);
        let sent =
            host.set_frame_surfaces(1, Normal, false, vec![both.clone()], vec![lattice.clone()]);
        // One that draws neither is sent the plain surface, as it is for either alone.
        assert_eq!(sent.is_ok(), combined || !alone, "minor {minor}");
        submit_ok(&mut host, 1);
        assert_eq!(
            telemetry.log().frame_surface_flags.last().cloned(),
            sent.is_ok().then(|| vec![(101, combined, combined)]),
            "minor {minor}"
        );
        assert_eq!(host.total_failures(), 0, "minor {minor}");
        host.shutdown();
        assert!(!host.supports_combined_surface_effects(), "no daemon runs");
    }
}

#[test]
fn socket_backed_daemon_delivers_large_frame_and_refuses_above_clamped_sndbuf_without_killing() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_core::renderer_protocol::{
        CompositedSurfaceLayer, SurfaceDeform, SurfaceDeformLattice, MAX_FRAME_SURFACES,
    };

    let t = tel();
    let launcher = ScriptedLauncher::socket(vec![(PeerBehavior::default(), t.clone())]);
    let mut host = start_with(sync_cfg(), launcher, BIN_A);
    cfg_def(&mut host, 1);

    let max_payload = host.max_frame_surfaces_payload_bytes();
    assert!(
        max_payload >= 230 * 1024,
        "socket-backed daemon should raise SO_SNDBUF past Linux default, got {max_payload}"
    );

    // Build a crowded 512-surface bent frame (~230 KiB, above Linux's 212,960-byte default
    // SO_SNDBUF limit) and verify real SOCK_SEQPACKET delivery succeeds cleanly.
    let lattices: Vec<_> = (0..12)
        .map(|i| SurfaceDeformLattice {
            lattice: [9, 9],
            frame: [i as f32 * 10.5, 20.25, 1280.5, 720.25],
            smooth: true,
            offsets: vec![[-12.3456, 8.9123]; 81],
            shade: vec![0.3456; 81],
        })
        .collect();
    let surfaces: Vec<_> = (0..MAX_FRAME_SURFACES as u64)
        .map(|i| CompositedSurfacePlacement {
            surface_id: 0x0010_0000_0000_0000 + i,
            buffer_id: 0x0020_0000_0000_0000 + i,
            bounds: [12.5 + i as f32, 24.5, 320.25, 240.75],
            source_rect: [0.0, 0.0, 640.0, 480.0],
            clip: Some([0.0, 0.0, 1920.0, 1080.0]),
            corner_radius: 12.0,
            opacity: 0.95,
            layer: CompositedSurfaceLayer::Window,
            above_shell: false,
            color_description_id: Some(0x0030_0000_0000_0000 + i),
            y_inverted: false,
            shows_host_card: false,
            deform: Some(SurfaceDeform {
                lattice_index: (i % lattices.len() as u64) as u16,
                unbent_bounds: [12.5 + i as f32, 24.5, 320.25, 240.75],
                scale: [0.985, 0.985],
                pivot: [160.0, 120.0],
                translation: [1.5, -2.5],
            }),
            effect: None,
            chrome: None,
        })
        .collect();

    host.set_frame_surfaces(1, Normal, false, surfaces.clone(), lattices.clone())
        .unwrap();
    submit_ok(&mut host, 1);
    assert_eq!(
        t.log().frame_surface_flags.last().map(Vec::len),
        Some(MAX_FRAME_SURFACES)
    );
    assert!(host.is_running());
    assert_eq!(host.total_failures(), 0);

    // Lower SO_SNDBUF on the active broker socket (simulating tight net.core.wmem_max) and
    // verify an ~110 KiB payload (below 256 KiB, above clamped SO_SNDBUF) is cleanly refused
    // before send without killing or respawning the daemon.
    let raw_fd = host
        .active
        .as_ref()
        .expect("active socket daemon")
        .conn
        .endpoint
        .as_socket_fd()
        .as_raw_fd();
    let small_buf: libc::c_int = 32 * 1024;
    // SAFETY: `raw_fd` is the live broker socket owned by `host.active`; `small_buf` lives across the call.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                raw_fd,
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const small_buf).cast(),
                std::mem::size_of_val(&small_buf) as libc::socklen_t,
            )
        },
        0
    );
    let clamped_max = host.max_frame_surfaces_payload_bytes();
    assert!(
        clamped_max < 100 * 1024,
        "clamped SO_SNDBUF should lower max_frame_surfaces_payload_bytes, got {clamped_max}"
    );
    let mid_surfaces = surfaces[..256].to_vec();
    assert!(
        host.set_frame_surfaces(1, Normal, false, mid_surfaces, lattices.clone())
            .is_err(),
        "frame exceeding clamped SO_SNDBUF must be refused before send"
    );
    assert!(
        host.is_running(),
        "refusing an over-SO_SNDBUF frame must never kill or respawn the daemon"
    );
    assert_eq!(host.total_failures(), 0);

    // A smaller frame within the clamped socket limit still delivers cleanly over the same socket.
    let small_surfaces = surfaces[..32].to_vec();
    host.set_frame_surfaces(1, Normal, false, small_surfaces, lattices)
        .unwrap();
    submit_ok(&mut host, 1);
    assert_eq!(t.log().frame_surface_flags.last().map(Vec::len), Some(32));
    assert_eq!(host.total_failures(), 0);
    host.shutdown();
}

#[path = "daemon_host_profile_tests.rs"]
mod profiles;

/// A daemon whose every frame says it runs a world module, with the host's own
/// record of what that world was told.
pub(in crate::compositor) fn mock_daemon_running_world(
    output_id: u32,
) -> (RenderDaemonHost, impl Fn() -> Vec<RendererMessage>) {
    let (mut host, t, _) = world_host(RENDERER_PROTOCOL_MINOR);
    cfg_def(&mut host, output_id);
    submit_ok(&mut host, output_id);
    assert!(host.runs_world());
    (host, move || {
        t.log().world.iter().flatten().cloned().collect()
    })
}

fn world_host(minor: u16) -> (RenderDaemonHost, PeerTelemetry, SaidOfWorld) {
    let says: SaidOfWorld = Arc::new(Mutex::new(Some((Vec::new(), None))));
    let (host, t) = start_single(
        PeerBehavior::default().with(|b| {
            b.protocol_minor = minor;
            b.world = Arc::clone(&says);
        }),
        BIN_R,
    );
    (host, t, says)
}

fn world_messages(t: &PeerTelemetry) -> Vec<Option<RendererMessage>> {
    std::mem::take(&mut t.log().world)
}

fn world_answer(h: &mut RenderDaemonHost, out: u32) -> WorldAnswer {
    match sub(h, out) {
        FrameOutcome::Presented { world, .. } => world,
        other => panic!("{other:?}"),
    }
}

/// A daemon older than the message, and a frame naming a display never
/// configured, are told nothing.
#[test]
fn an_unplugged_display_is_dropped_by_every_daemon_that_knows_the_message() {
    let dropped = |t: &PeerTelemetry| {
        world_messages(t)
            .into_iter()
            .flatten()
            .collect::<Vec<RendererMessage>>()
    };
    for (minor, told) in [(RENDERER_WORLD_VM_MINOR, true), (16, false)] {
        let (mut host, t) = start_single(
            PeerBehavior::default().with(|b| b.protocol_minor = minor),
            BIN_R,
        );
        cfg_def(&mut host, 5);
        host.remove_output_swapchain(6);
        assert!(dropped(&t).is_empty());
        host.remove_output_swapchain(5);
        host.remove_output_swapchain(5);
        let want = told.then_some(RendererMessage::DropOutput { output_id: 5 });
        assert_eq!(dropped(&t), Vec::from_iter(want), "minor {minor}");
        assert_eq!(host.total_failures(), 0);
    }

    for (minor, told) in [(RENDERER_WORLD_VM_MINOR, true), (16, false)] {
        let mut f = staged_fixture(
            PeerBehavior::default().with(|b| b.protocol_minor = minor),
            true,
        );
        f.host.remove_output_swapchain(1);
        assert!(f.host.has_staged_candidate());
        let want = told.then_some(RendererMessage::DropOutput { output_id: 1 });
        assert_eq!(dropped(&f.candidate), Vec::from_iter(want));
    }

    // Unplugged while a daemon that was already given the display warms up.
    let (behavior, release) = held("warming");
    let warming = tel();
    let mut host = start_peers(vec![def_peer(), (behavior, warming.clone())], BIN_A);
    cfg_def(&mut host, 1);
    host.begin_candidate_reload(pb(BIN_B)).unwrap();
    host.remove_output_swapchain(1);
    release.send(()).unwrap();
    host.wait_for_warmup();
    assert!(host.has_staged_candidate());
    assert_eq!(
        dropped(&warming),
        [RendererMessage::DropOutput { output_id: 1 }]
    );
}

/// A daemon from before title bars were carried is sent neither those nor where
/// a transition leads.
#[test]
fn an_older_daemon_is_told_neither_of_title_bars_nor_of_a_transitions_end() {
    use super::super::world_feed::{WorldTransition, WorldWindow};
    use seeddesk_core::renderer_protocol::{
        RENDERER_MORPH_CHROME_MINOR, RENDERER_WINDOW_CHROME_MINOR,
    };
    for (minor, told) in [
        (RENDERER_WINDOW_CHROME_MINOR - 1, None),
        (RENDERER_WINDOW_CHROME_MINOR, Some([3.0, 4.0])),
        (RENDERER_MORPH_CHROME_MINOR, Some([3.0, 4.0])),
    ] {
        let (mut host, t, _) = world_host(minor);
        cfg_def(&mut host, 1);
        submit_ok(&mut host, 1);
        assert_eq!(host.moves_window_chrome(), told.is_some());
        let window = |minimized| WorldWindow {
            id: 9,
            rect: [0.0, 0.0, 200.0, 100.0],
            shown: true,
            focused: true,
            minimized,
            maximized: false,
            surface: Some(12),
            transition: minimized.then_some(WorldTransition {
                track: 5,
                progress: 0.5,
                fades_out: true,
                toward: Some([3.0, 4.0]),
                morph: None,
            }),
        };
        for minimized in [false, true] {
            let facts = WorldFacts {
                windows: vec![window(minimized)],
                deform_granted: true,
                ..WorldFacts::default()
            };
            host.send_world_step(&facts).unwrap();
        }
        submit_ok(&mut host, 1);
        let sent = world_messages(&t);
        let bends: Vec<_> = sent
            .iter()
            .flatten()
            .filter_map(|message| match message {
                RendererMessage::WorldStepInput {
                    lattice_requests, ..
                } => lattice_requests.first(),
                _ => None,
            })
            .map(|request| request.toward)
            .collect();
        assert_eq!(bends, [told], "minor {minor}");

        let placement = CompositedSurfacePlacement {
            surface_id: 42,
            buffer_id: 4200,
            bounds: [0.0, 20.0, 4.0, 4.0],
            source_rect: [0.0; 4],
            clip: None,
            corner_radius: 0.0,
            opacity: 1.0,
            layer: seeddesk_core::renderer_protocol::CompositedSurfaceLayer::Window,
            above_shell: false,
            color_description_id: None,
            y_inverted: false,
            shows_host_card: false,
            deform: None,
            effect: Some(seeddesk_core::renderer_protocol::SurfaceWindowEffect {
                shader: seeddesk_core::renderer_protocol::SurfaceWindowEffectShader::Custom(42),
                uniforms: [0.0; 16],
                progress: 0.5,
                time_ms: Some(100),
                margin: [0.0; 4],
                unscaled_size: None,
                morph_reach: Some([0.6, 0.8]),
                reads_backdrop: false,
                quality_cost: 1,
                frame: None,
            }),
            chrome: Some(seeddesk_core::renderer_protocol::SurfaceWindowChrome {
                window: 9,
                frame: [0.0, 0.0, 4.0, 24.0],
                scale: [1.0; 2],
                pivot: [0.0; 2],
                translation: [0.0; 2],
                clip: Some([0.0, 0.0, 2.0, 24.0]),
                opacity: Some(0.0),
            }),
        };
        let normal = ScenePlaneKind::Normal;
        host.set_frame_surfaces(1, normal, false, vec![placement], Vec::new())
            .unwrap();
        let sent = &host.sent_frame_surfaces[&(1, normal)].surfaces[0];
        let clips = minor >= seeddesk_core::renderer_protocol::RENDERER_MORPH_CHROME_MINOR;
        assert_eq!(host.clips_window_chrome(), clips, "minor {minor}");
        assert_eq!(
            sent.effect.as_ref().and_then(|effect| effect.morph_reach),
            clips.then_some([0.6, 0.8]),
            "minor {minor}"
        );
        assert_eq!(sent.chrome.is_some(), told.is_some(), "minor {minor}");
        if let Some(chrome) = sent.chrome {
            assert_eq!(chrome.clip.is_some(), clips, "minor {minor}");
            assert_eq!(chrome.opacity.is_some(), clips, "minor {minor}");
        }
    }
}

#[test]
fn a_theme_without_a_world_costs_no_message_and_a_world_is_fed_ahead_of_its_frame() {
    let facts = WorldFacts::default();
    let (mut host, t, says) = world_host(RENDERER_PROTOCOL_MINOR);
    cfg_def(&mut host, 1);
    *says.lock().unwrap() = None;
    for _ in 0..3 {
        assert_eq!(world_answer(&mut host, 1), WorldAnswer::default());
        assert!(!host.runs_world());
        assert!(host.moves_window_chrome());
        host.world_mut().pointer_moved([1.0, 2.0], 3.0);
        assert!(!host.send_world_step(&facts).unwrap());
        host.output_left_daemon(1, true);
    }
    assert!(world_messages(&t).iter().all(Option::is_none));

    *says.lock().unwrap() = Some((Vec::new(), None));
    assert!(world_answer(&mut host, 1).began);
    host.send_world_step(&facts).unwrap();
    assert!(!world_answer(&mut host, 1).began);
    host.send_world_step(&facts).unwrap();
    submit_ok(&mut host, 1);
    assert!(
        matches!(
            world_messages(&t)[..],
            [
                None,
                Some(RendererMessage::WorldStepInput { .. }),
                None,
                None
            ]
        ),
        "an unchanged session is not told again"
    );
    // Its module was stopped: it is told nothing more.
    *says.lock().unwrap() = None;
    submit_ok(&mut host, 1);
    host.world_mut().pointer_moved([4.0, 2.0], 5.0);
    host.send_world_step(&facts).unwrap();
    assert_eq!(world_messages(&t), [None]);
}

#[test]
fn direct_scanout_clears_only_the_lockdown_and_keeps_the_swapchain() {
    let clears = |t: &PeerTelemetry| {
        world_messages(t)
            .into_iter()
            .flatten()
            .filter(|message| matches!(message, RendererMessage::ClearOutputLockdown { .. }))
            .count()
    };
    let (mut host, t, says) = world_host(RENDERER_PROTOCOL_MINOR);
    cfg_def(&mut host, 1);
    cfg_def(&mut host, 2);
    let lock = |host: &mut RenderDaemonHost, out| {
        host.submit_frame(FrameSubmitRequest {
            plane: Exclusive,
            ..frame_req(out, &[])
        })
        .unwrap()
    };
    lock(&mut host, 1);
    lock(&mut host, 2);
    let generation = host.swapchain_generation(1);
    assert!(host.drew_output(1) && host.drew_output(2));
    assert!(host.output_left_daemon(1, true));
    assert!(!host.output_left_daemon(1, true), "told once each time");
    assert!(!host.drew_output(1) && host.drew_output(2));
    assert_eq!(clears(&t), 1);
    assert!(host.output_swapchain(1).is_some());
    assert_eq!(host.swapchain_generation(1), generation);
    submit_ok(&mut host, 1);
    assert_eq!(t.log().outputs, 2, "it returns without a new swapchain");
    assert!(host.output_left_daemon(1, true));
    assert_eq!(clears(&t), 1);

    // Something protected may still show there: the daemon holds the world back
    // until it is known to be gone, though it draws the display no more.
    lock(&mut host, 1);
    assert!(!host.output_left_daemon(1, false));
    assert!(!host.drew_output(1));
    assert_eq!(clears(&t), 0);
    assert!(host.output_left_daemon(1, true));
    assert_eq!(clears(&t), 1);

    // Locked under a theme without a world, whose successor brings one.
    *says.lock().unwrap() = None;
    submit_ok(&mut host, 2);
    lock(&mut host, 1);
    assert!(!host.output_left_daemon(1, true));
    assert_eq!(clears(&t), 0);
    *says.lock().unwrap() = Some((Vec::new(), None));
    submit_ok(&mut host, 2);
    let private = WorldFacts {
        withheld: true,
        ..WorldFacts::default()
    };
    host.send_world_step(&private).unwrap();
    assert_eq!(clears(&t), 0, "never while something private shows");
    host.send_world_step(&WorldFacts::default()).unwrap();
    assert_eq!(clears(&t), 1);

    let (mut old, t, _) = world_host(16);
    cfg_def(&mut old, 1);
    lock(&mut old, 1);
    old.output_left_daemon(1, true);
    old.send_world_step(&WorldFacts::default()).unwrap();
    assert!(world_messages(&t).iter().all(Option::is_none));
}

#[test]
fn a_frame_hands_over_the_worlds_voices_and_wake_and_a_new_daemon_begins_anew() {
    let voice = WireSynthVoice {
        waveform: 3,
        frequency_hz: 440.0,
        duration_ms: 100.0,
        gain: 0.5,
        attack_ms: 1.0,
        decay_ms: 50.0,
        brightness: 0.5,
        pan: 0.0,
        time_ms: 1.0,
    };
    let mut behavior = peer("rejects-second").with(|b| b.reject_on_frame = Some(2));
    behavior.world = Arc::new(Mutex::new(Some((vec![voice], Some(250)))));
    let (mut host, _) = start_single(behavior, BIN_R);
    cfg_def(&mut host, 1);
    assert_eq!(
        world_answer(&mut host, 1),
        WorldAnswer {
            synth_voices: vec![voice],
            wake_after_ms: Some(250),
            began: true,
        }
    );
    assert!(!world_answer(&mut host, 1).began);
    assert!(host.runs_world(), "a rejected frame says nothing of it");
    host.crash_active();
    let _ = sub(&mut host, 1);
    assert!(!host.runs_world());
    assert!(!host.drew_output(1));
}

#[test]
fn a_rejected_frame_draws_no_display() {
    let (mut host, _) = start_single(
        peer("rejects-first").with(|b| b.reject_on_frame = Some(1)),
        BIN_R,
    );
    cfg_def(&mut host, 1);
    let _ = sub(&mut host, 1);
    assert!(!host.drew_output(1));
    submit_ok(&mut host, 1);
    assert!(host.drew_output(1));
}
