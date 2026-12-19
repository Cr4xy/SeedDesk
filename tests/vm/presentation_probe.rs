//! VM Wayland probe for ordered presentation (DMA-BUF + explicit sync + presentation-time, holding
//! frame 2 on an unsignalled acquire fence; blocked-client pointer checks live in
//! compositor::headless::pointer) and late-child subsurface scaling (--surface-scale).

use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use smithay::{
    backend::{
        allocator::{
            dmabuf::AsDmabuf,
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
            Allocator as _, Buffer as _, Fourcc, Modifier,
        },
        drm::DrmDeviceFd,
    },
    reexports::drm::control::{syncobj, Device as _},
    utils::DeviceFd,
};
use smithay_client_toolkit::{
    compositor::CompositorState,
    dmabuf::{DmabufFeedback, DmabufHandler, DmabufState},
    output::OutputState,
    reexports::protocols::{
        wp::{
            fractional_scale::v1::client::{
                wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
                wp_fractional_scale_v1::{self, WpFractionalScaleV1},
            },
            linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
            linux_drm_syncobj::v1::client::{
                wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
                wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
                wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
            },
            presentation_time::client::{
                wp_presentation::{self, WpPresentation},
                wp_presentation_feedback::{self, WpPresentationFeedback},
            },
        },
        xdg::toplevel_drag::v1::client::xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1,
    },
    registry::RegistryState,
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm},
};
use wayland_client::{
    protocol::{wl_buffer, wl_callback, wl_subcompositor, wl_subsurface, wl_surface},
    Connection, Dispatch, QueueHandle,
};

use crate::fixture_probe::{self, probe_support};

const DEFAULT_WIDTH: u32 = 320;
const DEFAULT_HEIGHT: u32 = 240;
// A probe's own wait for the compositor is a positive wait on a guest that a
// loaded host may starve for seconds at a time, so it gets the same order of
// budget the harness gives every outcome, not the idle-host habit.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
const SURFACE_SCALE_ANSWER: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.wayland_surface_scale");
const ORDERED_PRESENTATION: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.wayland_ordered_presentation");
const FRAME_A: u32 = 1;
const FRAME_B: u32 = 2;
const SCALE_PROBE_WIDTH: i32 = 320;
const SCALE_PROBE_HEIGHT: i32 = 240;

const BLUE: [u8; 4] = [255, 0, 0, 255];
const STALE_RED: [u8; 4] = [0, 0, 255, 255];
const READY_GREEN: [u8; 4] = [0, 255, 0, 255];

#[derive(Clone, Copy, Debug)]
enum ScaleTarget {
    Parent,
    Child,
}

#[derive(Debug, Serialize)]
struct SurfaceScaleReport {
    expected_fractional_scale: u32,
    parent_fractional_scale: u32,
    child_fractional_scale: u32,
    expected_integer_scale: i32,
    parent_integer_scale: i32,
    child_integer_scale: i32,
}

/// Tests late subsurface scale propagation: child requests wp_fractional_scale_v1 before acquiring
/// its subsurface role, so creating the role must emit both the inherited fractional scale and
/// wl_surface.enter (required by integer-scale clients).
struct SurfaceScaleProbe {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    compositor: CompositorState,
    subcompositor: wl_subcompositor::WlSubcompositor,
    fractional_scale_manager: WpFractionalScaleManagerV1,
    window: Window,
    _parent_fractional_scale: WpFractionalScaleV1,
    child_surface: Option<wl_surface::WlSurface>,
    _child_subsurface: Option<wl_subsurface::WlSubsurface>,
    _child_fractional_scale: Option<WpFractionalScaleV1>,
    state_directory: PathBuf,
    configured_size: Option<(i32, i32)>,
    parent_buffer_sent: bool,
    parent_entered: bool,
    child_entered: bool,
    parent_fractional_scale: Option<u32>,
    child_fractional_scale: Option<u32>,
    parent_integer_scale: Option<i32>,
    child_integer_scale: Option<i32>,
    expected_fractional_scale: u32,
    complete: bool,
    failure: Option<String>,
}

impl SurfaceScaleProbe {
    fn tick(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        if !self.parent_buffer_sent {
            let Some(size) = self.configured_size else {
                return Ok(());
            };
            probe_support::draw_solid_window(
                &mut self.pool,
                &self.window,
                size,
                None,
                BLUE,
                "scale probe parent",
            )?;
            self.parent_buffer_sent = true;
        }

        let expected_integer_scale = i32::try_from(self.expected_fractional_scale.div_ceil(120))
            .context("expected integer scale is too large")?;
        if self.child_surface.is_none()
            && self.parent_entered
            && self.parent_fractional_scale == Some(self.expected_fractional_scale)
            && self.parent_integer_scale == Some(expected_integer_scale)
        {
            let child = self.compositor.create_surface(qh);
            // Request fractional scale before assigning the subsurface role so the test verifies
            // scale updates on role assignment.
            let fractional =
                self.fractional_scale_manager
                    .get_fractional_scale(&child, qh, ScaleTarget::Child);
            let subsurface =
                self.subcompositor
                    .get_subsurface(&child, self.window.wl_surface(), qh, ());
            subsurface.set_position(16, 16);
            self.child_surface = Some(child);
            self._child_subsurface = Some(subsurface);
            self._child_fractional_scale = Some(fractional);
        }

        if self.child_surface.is_some()
            && self.child_entered
            && self.child_fractional_scale == Some(self.expected_fractional_scale)
            && self.child_integer_scale == Some(expected_integer_scale)
        {
            let report = SurfaceScaleReport {
                expected_fractional_scale: self.expected_fractional_scale,
                parent_fractional_scale: self.parent_fractional_scale.unwrap_or_default(),
                child_fractional_scale: self.child_fractional_scale.unwrap_or_default(),
                expected_integer_scale,
                parent_integer_scale: self.parent_integer_scale.unwrap_or_default(),
                child_integer_scale: self.child_integer_scale.unwrap_or_default(),
            };
            let mut bytes = serde_json::to_vec_pretty(&report).context("encode scale report")?;
            bytes.push(b'\n');
            seeddesk_atomic_file::write(self.state_directory.join("surface-scale.json"), bytes)
                .context("write scale report")?;
            self.complete = true;
        }
        Ok(())
    }

    fn fail(&mut self, message: impl Into<String>) {
        if self.failure.is_none() {
            self.failure = Some(message.into());
        }
    }

    fn note_integer_scale(&mut self, surface: &wl_surface::WlSurface, factor: i32) {
        if surface == self.window.wl_surface() {
            self.parent_integer_scale = Some(factor);
        } else if self.child_surface.as_ref() == Some(surface) {
            self.child_integer_scale = Some(factor);
        }
    }
}

impl probe_support::ProbeCompositor for SurfaceScaleProbe {
    fn on_scale_factor(&mut self, surface: &wl_surface::WlSurface, factor: i32) {
        self.note_integer_scale(surface, factor);
    }

    fn on_surface_enter(&mut self, surface: &wl_surface::WlSurface) {
        if surface == self.window.wl_surface() {
            self.parent_entered = true;
        } else if self.child_surface.as_ref() == Some(surface) {
            self.child_entered = true;
        }
    }

    fn on_surface_leave(&mut self, surface: &wl_surface::WlSurface) {
        if surface == self.window.wl_surface() {
            self.parent_entered = false;
        } else if self.child_surface.as_ref() == Some(surface) {
            self.child_entered = false;
        }
    }
}

impl WindowHandler for SurfaceScaleProbe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.fail("the compositor closed the surface-scale probe window");
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        self.configured_size = Some(probe_support::configured_size(
            &configure,
            SCALE_PROBE_WIDTH,
            SCALE_PROBE_HEIGHT,
        ));
    }
}

impl Dispatch<WpFractionalScaleV1, ScaleTarget> for SurfaceScaleProbe {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        target: &ScaleTarget,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            return;
        };
        match target {
            ScaleTarget::Parent => state.parent_fractional_scale = Some(scale),
            ScaleTarget::Child => state.child_fractional_scale = Some(scale),
        }
    }
}

fixture_probe::impl_compositor_handler!(SurfaceScaleProbe);
fixture_probe::impl_probe_registry!(SurfaceScaleProbe; shm; OutputState);
wayland_client::delegate_noop!(SurfaceScaleProbe: ignore WpFractionalScaleManagerV1);
wayland_client::delegate_noop!(SurfaceScaleProbe: ignore wl_subcompositor::WlSubcompositor);
wayland_client::delegate_noop!(SurfaceScaleProbe: ignore wl_subsurface::WlSubsurface);

#[derive(Clone, Copy, Debug)]
struct AdvertisedFormat {
    main_device: u64,
    modifier: Modifier,
}

#[derive(Debug)]
struct TestBuffer {
    storage: GbmBuffer,
    wayland: wl_buffer::WlBuffer,
}

#[derive(Debug)]
struct GpuResources {
    device: DrmDeviceFd,
    syncobj: syncobj::Handle,
    timeline: WpLinuxDrmSyncobjTimelineV1,
    buffers: [TestBuffer; 2],
}

impl Drop for GpuResources {
    fn drop(&mut self) {
        let _ = self.device.destroy_syncobj(self.syncobj);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Preparing,
    AwaitingFirstPresentation,
    AwaitingBlockedRoundtrip,
    AcquireBlocked,
    AwaitingSecondPresentation,
    Complete,
}

#[derive(Clone, Debug, Serialize)]
struct FeedbackRecord {
    frame: u32,
    sequence: u64,
    refresh_ns: u32,
    timestamp_ns: u32,
    flags: u32,
}

#[derive(Debug, Serialize)]
struct ProbeReport {
    clock_id: u32,
    feedback: Vec<FeedbackRecord>,
}

#[derive(Debug)]
struct BlockedCommitSync;

struct Probe {
    registry_state: RegistryState,
    output_state: OutputState,
    dmabuf_state: DmabufState,
    window: Window,
    presentation: WpPresentation,
    sync_surface: WpLinuxDrmSyncobjSurfaceV1,
    sync_manager: WpLinuxDrmSyncobjManagerV1,
    state_directory: PathBuf,
    configured_size: Option<(u32, u32)>,
    advertised_format: Option<AdvertisedFormat>,
    presentation_clock: Option<u32>,
    gpu: Option<GpuResources>,
    feedback: Vec<FeedbackRecord>,
    stage: Stage,
    failure: Option<String>,
}

impl Probe {
    fn tick(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        match self.stage {
            Stage::Preparing => {
                let (Some(size), Some(format), Some(_)) = (
                    self.configured_size,
                    self.advertised_format,
                    self.presentation_clock,
                ) else {
                    return Ok(());
                };
                let mut gpu =
                    create_gpu_resources(format, size, &self.dmabuf_state, &self.sync_manager, qh)?;
                fill_buffer(&mut gpu.buffers[0].storage, size, BLUE)?;
                fill_buffer(&mut gpu.buffers[1].storage, size, STALE_RED)?;
                gpu.device
                    .syncobj_timeline_signal(&[gpu.syncobj], &[1])
                    .context("signal the first frame's acquire point")?;
                self.gpu = Some(gpu);
                self.commit_frame(qh, FRAME_A, 0, 1, 2)?;
                self.stage = Stage::AwaitingFirstPresentation;
            }
            Stage::AcquireBlocked if self.state_directory.join("signal-acquire").exists() => {
                let size = self
                    .configured_size
                    .context("the configured size disappeared while acquire was blocked")?;
                let gpu = self.gpu.as_mut().context("GPU resources disappeared")?;
                fill_buffer(&mut gpu.buffers[1].storage, size, READY_GREEN)?;
                gpu.device
                    .syncobj_timeline_signal(&[gpu.syncobj], &[3])
                    .context("signal the delayed second-frame acquire point")?;
                write_marker(&self.state_directory, "acquire-signaled", "green\n")?;
                self.stage = Stage::AwaitingSecondPresentation;
            }
            _ => {}
        }
        Ok(())
    }

    fn commit_frame(
        &self,
        qh: &QueueHandle<Self>,
        frame: u32,
        buffer_index: usize,
        acquire: u64,
        release: u64,
    ) -> Result<()> {
        let gpu = self.gpu.as_ref().context("commit without GPU resources")?;
        let surface = self.window.wl_surface();
        self.sync_surface
            .set_acquire_point(&gpu.timeline, (acquire >> 32) as u32, acquire as u32);
        self.sync_surface
            .set_release_point(&gpu.timeline, (release >> 32) as u32, release as u32);
        self.presentation.feedback(surface, qh, frame);
        surface.attach(Some(&gpu.buffers[buffer_index].wayland), 0, 0);
        let (width, height) = self.configured_size.context("commit before configure")?;
        surface.damage_buffer(0, 0, width as i32, height as i32);
        self.window.commit();
        Ok(())
    }

    fn presented(
        &mut self,
        record: FeedbackRecord,
        connection: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if record.refresh_ns == 0 {
            self.fail(format!(
                "frame {} carried a zero presentation refresh interval",
                record.frame
            ));
            return;
        }
        if record.timestamp_ns >= 1_000_000_000 {
            self.fail(format!(
                "frame {} carried invalid presentation nanoseconds {}",
                record.frame, record.timestamp_ns
            ));
            return;
        }
        match (record.frame, self.stage) {
            (FRAME_A, Stage::AwaitingFirstPresentation) => {
                self.feedback.push(record);
                if let Err(error) = self.commit_frame(qh, FRAME_B, 1, 3, 4) {
                    self.fail(format!("commit delayed frame: {error:#}"));
                    return;
                }
                // Sync after commit so the blocked-frame milestone isn't published before the
                // compositor processes it.
                connection.display().sync(qh, BlockedCommitSync);
                self.stage = Stage::AwaitingBlockedRoundtrip;
            }
            (FRAME_B, Stage::AcquireBlocked) => {
                self.fail("the second frame was presented before its acquire point was signalled")
            }
            (FRAME_B, Stage::AwaitingSecondPresentation) => {
                self.feedback.push(record);
                if self.feedback.len() != 2
                    || self.feedback[1].sequence <= self.feedback[0].sequence
                {
                    self.fail(format!(
                        "presentation sequences did not advance: {:?}",
                        self.feedback
                            .iter()
                            .map(|item| item.sequence)
                            .collect::<Vec<_>>()
                    ));
                    return;
                }
                let Some(clock_id) = self.presentation_clock else {
                    self.fail("the compositor never announced a presentation clock");
                    return;
                };
                if clock_id != libc::CLOCK_MONOTONIC as u32 {
                    self.fail(format!(
                        "the compositor announced presentation clock {clock_id}, not CLOCK_MONOTONIC"
                    ));
                    return;
                }
                let report = ProbeReport {
                    clock_id,
                    feedback: self.feedback.clone(),
                };
                match serde_json::to_vec_pretty(&report)
                    .context("encode probe report")
                    .and_then(|mut bytes| {
                        bytes.push(b'\n');
                        seeddesk_atomic_file::write(
                            self.state_directory.join("complete.json"),
                            bytes,
                        )
                        .context("write probe report")
                    }) {
                    Ok(()) => self.stage = Stage::Complete,
                    Err(error) => self.fail(format!("finish probe: {error:#}")),
                }
            }
            _ => self.fail(format!(
                "unexpected presentation feedback for frame {} during {:?}",
                record.frame, self.stage
            )),
        }
    }

    fn fail(&mut self, message: impl Into<String>) {
        if self.failure.is_none() {
            self.failure = Some(message.into());
        }
    }
}

fn write_marker(directory: &Path, name: &str, contents: &str) -> Result<()> {
    probe_support::write_marker(directory, name, contents, "probe")
}

fn drm_sysfs_device(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    fs::canonicalize(Path::new("/sys/class/drm").join(name).join("device")).ok()
}

fn is_primary_drm_node(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("card"))
        .is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn open_allocation_device(device: u64) -> Result<File> {
    let mut entries = fs::read_dir("/dev/dri")
        .context("read /dev/dri")?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect::<Vec<_>>();
    entries.sort();
    let advertised = entries
        .iter()
        .find_map(|path| {
            let metadata = fs::metadata(path)
                .with_context(|| format!("stat advertised DRM device {}", path.display()))
                .ok()?;
            (metadata.rdev() == device).then(|| path.clone())
        })
        .with_context(|| format!("no /dev/dri node has advertised device number {device:#x}"))?;

    // Prefer the primary DRM node over render nodes: non-3D virtio falls back to linear dumb
    // buffers, which render nodes reject.
    let physical_device = drm_sysfs_device(&advertised);
    let allocation = entries
        .iter()
        .find(|candidate| {
            is_primary_drm_node(candidate)
                && physical_device.is_some()
                && drm_sysfs_device(candidate) == physical_device
        })
        .unwrap_or(&advertised);
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(allocation)
        .with_context(|| format!("open allocation DRM device {}", allocation.display()))
}

fn create_gpu_resources(
    advertised: AdvertisedFormat,
    size: (u32, u32),
    dmabuf_state: &DmabufState,
    sync_manager: &WpLinuxDrmSyncobjManagerV1,
    qh: &QueueHandle<Probe>,
) -> Result<GpuResources> {
    let file = open_allocation_device(advertised.main_device)?;
    let drm_file = file
        .try_clone()
        .context("duplicate advertised DRM device")?;
    let device = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(drm_file)));
    let gbm = GbmDevice::new(file).context("open advertised device through GBM")?;
    let mut allocator = GbmAllocator::new(gbm, GbmBufferFlags::LINEAR);
    let first = create_test_buffer(&mut allocator, advertised.modifier, size, dmabuf_state, qh)?;
    let second = create_test_buffer(&mut allocator, advertised.modifier, size, dmabuf_state, qh)?;

    let syncobj = device
        .create_syncobj(false)
        .context("create client DRM timeline syncobj")?;
    let timeline_fd = match device.syncobj_to_fd(syncobj, false) {
        Ok(fd) => fd,
        Err(error) => {
            let _ = device.destroy_syncobj(syncobj);
            return Err(error).context("export client DRM timeline syncobj");
        }
    };
    let timeline = sync_manager.import_timeline(timeline_fd.as_fd(), qh, ());
    Ok(GpuResources {
        device,
        syncobj,
        timeline,
        buffers: [first, second],
    })
}

fn create_test_buffer(
    allocator: &mut GbmAllocator<File>,
    modifier: Modifier,
    (width, height): (u32, u32),
    dmabuf_state: &DmabufState,
    qh: &QueueHandle<Probe>,
) -> Result<TestBuffer> {
    let storage = allocator
        .create_buffer(width, height, Fourcc::Argb8888, &[modifier])
        .context("allocate linear ARGB8888 test buffer")?;
    let exported = storage.export().context("export test DMA-BUF")?;
    let params = dmabuf_state
        .create_params(qh)
        .context("create linux-dmabuf parameters")?;
    for (index, ((fd, offset), stride)) in exported
        .handles()
        .zip(exported.offsets())
        .zip(exported.strides())
        .enumerate()
    {
        params.add(
            fd,
            index as u32,
            offset,
            stride,
            u64::from(storage.format().modifier),
        );
    }
    let (wayland, _params) = params.create_immed(
        width as i32,
        height as i32,
        Fourcc::Argb8888 as u32,
        zwp_linux_buffer_params_v1::Flags::empty(),
        qh,
    );
    Ok(TestBuffer { storage, wayland })
}

fn fill_buffer(buffer: &mut GbmBuffer, (width, height): (u32, u32), color: [u8; 4]) -> Result<()> {
    buffer
        .map_mut(0, 0, width, height, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer_mut();
            for row in bytes.chunks_mut(stride).take(height as usize) {
                for pixel in row[..width as usize * 4].as_chunks_mut::<4>().0 {
                    pixel.copy_from_slice(&color);
                }
            }
        })
        .context("map and paint test DMA-BUF")
}

impl WindowHandler for Probe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.fail("the compositor closed the probe window");
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        self.configured_size = Some((
            configure
                .new_size
                .0
                .map(|value| value.get())
                .unwrap_or(DEFAULT_WIDTH),
            configure
                .new_size
                .1
                .map(|value| value.get())
                .unwrap_or(DEFAULT_HEIGHT),
        ));
    }
}

impl DmabufHandler for Probe {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_feedback(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        feedback: DmabufFeedback,
    ) {
        let linear = u64::from(Modifier::Linear);
        let implicit = u64::from(Modifier::Invalid);
        let format = Fourcc::Argb8888 as u32;
        let modifier = feedback
            .format_table()
            .iter()
            .filter(|candidate| candidate.format == format)
            .map(|candidate| candidate.modifier)
            .find(|candidate| *candidate == linear)
            .or_else(|| {
                feedback
                    .format_table()
                    .iter()
                    .filter(|candidate| candidate.format == format)
                    .map(|candidate| candidate.modifier)
                    .find(|candidate| *candidate == implicit)
            });
        match modifier {
            Some(modifier) => {
                self.advertised_format = Some(AdvertisedFormat {
                    main_device: feedback.main_device(),
                    modifier: Modifier::from(modifier),
                });
            }
            None => self.fail("the DMA-BUF feedback advertises no linear ARGB8888 format"),
        }
    }

    fn created(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        _: wl_buffer::WlBuffer,
    ) {
    }

    fn failed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    ) {
        self.fail("the compositor rejected the probe DMA-BUF");
    }

    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_buffer::WlBuffer) {}
}

impl Dispatch<WpPresentation, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.presentation_clock = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, u32> for Probe {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        frame: &u32,
        connection: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
                ..
            } => state.presented(
                FeedbackRecord {
                    frame: *frame,
                    sequence: (u64::from(seq_hi) << 32) | u64::from(seq_lo),
                    refresh_ns: refresh,
                    timestamp_ns: tv_nsec,
                    flags: flags.into(),
                },
                connection,
                qh,
            ),
            wp_presentation_feedback::Event::Discarded => {
                state.fail(format!(
                    "presentation feedback for frame {frame} was discarded"
                ));
            }
            wp_presentation_feedback::Event::SyncOutput { .. } => {}
            _ => unreachable!(),
        }
    }
}

impl Dispatch<wl_callback::WlCallback, BlockedCommitSync> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &BlockedCommitSync,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            unreachable!();
        }
        if state.stage != Stage::AwaitingBlockedRoundtrip {
            state.fail(format!(
                "the blocked-commit roundtrip completed during {:?}",
                state.stage
            ));
            return;
        }
        if let Err(error) = write_marker(
            &state.state_directory,
            "acquire-blocked",
            "blue must remain visible\n",
        ) {
            state.fail(format!("write blocked-acquire marker: {error:#}"));
            return;
        }
        state.stage = Stage::AcquireBlocked;
    }
}

fixture_probe::impl_noop_compositor_handler!(Probe);
fixture_probe::impl_probe_registry!(Probe; OutputState);
wayland_client::delegate_noop!(Probe: WpLinuxDrmSyncobjManagerV1);
wayland_client::delegate_noop!(Probe: WpLinuxDrmSyncobjSurfaceV1);
wayland_client::delegate_noop!(Probe: WpLinuxDrmSyncobjTimelineV1);
wayland_client::delegate_noop!(Probe: XdgToplevelDragManagerV1);

struct ProbeArguments {
    state_directory: PathBuf,
    expected_surface_scale: Option<u32>,
}

fn probe_arguments() -> Result<ProbeArguments> {
    let mut arguments = std::env::args_os().skip(1);
    let mut state_directory = None;
    let mut expected_surface_scale = None;
    while let Some(argument) = arguments.next() {
        if argument == std::ffi::OsStr::new("--state-directory") {
            ensure!(state_directory.is_none(), "duplicate --state-directory");
            state_directory = Some(PathBuf::from(
                arguments.next().context("missing probe state directory")?,
            ));
        } else if argument == std::ffi::OsStr::new("--surface-scale") {
            ensure!(
                expected_surface_scale.is_none(),
                "duplicate --surface-scale"
            );
            let value = arguments.next().context("missing expected surface scale")?;
            let value = value
                .to_str()
                .context("expected surface scale is not UTF-8")?;
            expected_surface_scale = Some(
                value
                    .parse::<u32>()
                    .with_context(|| format!("invalid expected surface scale {value:?}"))?,
            );
        } else {
            bail!(
                "unexpected probe argument {:?}; usage: seeddesk-wayland-probe \
                 --state-directory PATH [--surface-scale SCALE_IN_120THS]",
                argument
            );
        }
    }
    let state_directory = state_directory.context("missing --state-directory")?;
    if let Some(scale) = expected_surface_scale {
        ensure!(scale >= 120, "expected surface scale must be at least 120");
    }
    probe_support::ensure_state_directory(&state_directory, "probe")?;
    Ok(ProbeArguments {
        state_directory,
        expected_surface_scale,
    })
}

fn run_surface_scale_probe(state_directory: PathBuf, expected_scale: u32) -> Result<()> {
    let mut wl = probe_support::WaylandLoop::<SurfaceScaleProbe>::connect("surface-scale probe")?;
    let (compositor, xdg_shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "surface-scale probe")?;
    let subcompositor = wl
        .globals
        .bind::<wl_subcompositor::WlSubcompositor, _, _>(&wl.queue, 1..=1, ())
        .context("SeedDesk omitted wl_subcompositor")?;
    let fractional_scale_manager = wl
        .globals
        .bind::<WpFractionalScaleManagerV1, _, _>(&wl.queue, 1..=1, ())
        .context("SeedDesk omitted wp_fractional_scale_manager_v1")?;
    let surface = compositor.create_surface(&wl.queue);
    let parent_fractional_scale =
        fractional_scale_manager.get_fractional_scale(&surface, &wl.queue, ScaleTarget::Parent);
    let window = xdg_shell.create_window(surface, WindowDecorations::None, &wl.queue);
    window.set_title("SeedDesk surface-scale probe");
    window.set_app_id("org.seeddesk.SurfaceScaleProbe");
    window.set_min_size(Some((SCALE_PROBE_WIDTH as u32, SCALE_PROBE_HEIGHT as u32)));
    window.commit();
    let pool = SlotPool::new(
        usize::try_from(SCALE_PROBE_WIDTH * SCALE_PROBE_HEIGHT * 4).unwrap_or_default(),
        &shm,
    )
    .context("create surface-scale probe shared-memory pool")?;

    let mut probe = SurfaceScaleProbe {
        registry_state: RegistryState::new(&wl.globals),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        shm,
        pool,
        compositor,
        subcompositor,
        fractional_scale_manager,
        window,
        _parent_fractional_scale: parent_fractional_scale,
        child_surface: None,
        _child_subsurface: None,
        _child_fractional_scale: None,
        state_directory,
        configured_size: None,
        parent_buffer_sent: false,
        parent_entered: false,
        child_entered: false,
        parent_fractional_scale: None,
        child_fractional_scale: None,
        parent_integer_scale: None,
        child_integer_scale: None,
        expected_fractional_scale: expected_scale,
        complete: false,
        failure: None,
    };

    let deadline = SURFACE_SCALE_ANSWER.deadline(PROBE_TIMEOUT);
    while probe.failure.is_none() && !probe.complete && !SURFACE_SCALE_ANSWER.expired(deadline) {
        wl.event_loop
            .dispatch(Duration::from_millis(10), &mut probe)
            .context("dispatch surface-scale probe Wayland events")?;
        probe.tick(&wl.queue)?;
    }
    if let Some(failure) = probe.failure {
        bail!(failure);
    }
    ensure!(
        probe.complete,
        "surface-scale probe timed out: parent enter={} integer={:?} fractional={:?}; \
         child created={} enter={} integer={:?} fractional={:?}; expected fractional={}",
        probe.parent_entered,
        probe.parent_integer_scale,
        probe.parent_fractional_scale,
        probe.child_surface.is_some(),
        probe.child_entered,
        probe.child_integer_scale,
        probe.child_fractional_scale,
        probe.expected_fractional_scale
    );
    Ok(())
}

fn run_ordered_presentation_probe(state_directory: PathBuf) -> Result<()> {
    let mut wl = probe_support::WaylandLoop::<Probe>::connect("probe")?;
    let compositor =
        CompositorState::bind(&wl.globals, &wl.queue).context("SeedDesk omitted wl_compositor")?;
    let xdg_shell = XdgShell::bind(&wl.globals, &wl.queue).context("SeedDesk omitted xdg-shell")?;
    let dmabuf_state = DmabufState::new(&wl.globals, &wl.queue);
    ensure!(
        dmabuf_state.version().is_some_and(|version| version >= 4),
        "SeedDesk omitted linux-dmabuf feedback"
    );
    dmabuf_state
        .get_default_feedback(&wl.queue)
        .context("request default DMA-BUF feedback")?;
    let presentation = wl
        .globals
        .bind::<WpPresentation, _, _>(&wl.queue, 1..=2, ())
        .context("SeedDesk omitted wp_presentation")?;
    let sync_manager = wl
        .globals
        .bind::<WpLinuxDrmSyncobjManagerV1, _, _>(&wl.queue, 1..=1, ())
        .context("SeedDesk omitted linux-drm-syncobj-v1")?;
    let _toplevel_drag_manager = wl
        .globals
        .bind::<XdgToplevelDragManagerV1, _, _>(&wl.queue, 1..=1, ())
        .context("SeedDesk omitted xdg-toplevel-drag-v1")?;
    let surface = compositor.create_surface(&wl.queue);
    let sync_surface = sync_manager.get_surface(&surface, &wl.queue, ());
    let window = xdg_shell.create_window(surface, WindowDecorations::None, &wl.queue);
    window.set_title("SeedDesk ordered-presentation probe");
    window.set_app_id("org.seeddesk.OrderedPresentationProbe");
    window.set_min_size(Some((DEFAULT_WIDTH, DEFAULT_HEIGHT)));
    window.commit();

    let mut probe = Probe {
        registry_state: RegistryState::new(&wl.globals),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        dmabuf_state,
        window,
        presentation,
        sync_surface,
        sync_manager,
        state_directory,
        configured_size: None,
        advertised_format: None,
        presentation_clock: None,
        gpu: None,
        feedback: Vec::new(),
        stage: Stage::Preparing,
        failure: None,
    };

    let deadline = ORDERED_PRESENTATION.deadline(PROBE_TIMEOUT + Duration::from_secs(25));
    let capture_complete = probe.state_directory.join("capture-complete");
    while probe.failure.is_none() && !ORDERED_PRESENTATION.expired(deadline) {
        wl.event_loop
            .dispatch(Duration::from_millis(10), &mut probe)
            .context("dispatch probe Wayland events")?;
        probe.tick(&wl.queue)?;
        if probe.stage == Stage::Complete && capture_complete.exists() {
            break;
        }
    }
    if let Some(failure) = probe.failure {
        bail!(failure);
    }
    ensure!(
        probe.stage == Stage::Complete,
        "ordered-presentation probe timed out"
    );
    ensure!(
        capture_complete.exists(),
        "ordered-presentation probe timed out waiting for its final screenshot"
    );
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    let arguments = probe_arguments()?;
    match arguments.expected_surface_scale {
        Some(scale) => run_surface_scale_probe(arguments.state_directory, scale),
        None => run_ordered_presentation_probe(arguments.state_directory),
    }
}
