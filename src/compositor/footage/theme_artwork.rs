//! The theme's whole background in a recording (`theme-artwork full`): a
//! render daemon on Mesa's software Vulkan draws what only a daemon can, the
//! theme bundle's materials, emblem and ornaments, behind every frame the
//! recorder's broker composes, at the recording's own time.

use super::player::recorded_executable;
use super::script::Display;
use crate::compositor::headless::background_daemon::{BackgroundDaemon, BACKGROUND_OUTPUT};
use crate::compositor::rendering::daemon_host::{
    spawn_renderer, DaemonConnection, DaemonLauncher, OutputShape, RenderDaemonConfig,
    RenderDaemonHost, SwapchainBacking,
};
use crate::model::Rect;
use anyhow::{ensure, Context, Result};
use seeddesk_core::renderer_protocol::{RendererBackendKind, TransportKind};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// The daemon's footage role, in its own test executable
/// (`crates/seeddesk-renderer/src/server/footage.rs`).
const ROLE: &str = "server::footage::recorded_daemon";

/// How long one answer may take. A live display's broker gives a daemon a
/// quarter of a second and then draws without it; a recording draws in
/// software, on a machine that may be busy, and must not go on without it.
const ANSWER_LIMIT: Duration = Duration::from_secs(5 * 60);

struct RecordedDaemon {
    libraries: OsString,
}

impl DaemonLauncher for RecordedDaemon {
    fn launch(
        &mut self,
        binary: &Path,
        _forced_tier: Option<RendererBackendKind>,
    ) -> Result<DaemonConnection> {
        spawn_renderer(binary, |command, socket, ring| {
            command
                .args([
                    "--exact",
                    ROLE,
                    "--include-ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("LD_LIBRARY_PATH", &self.libraries)
                .env("SEEDDESK_FOOTAGE_RENDERER_SOCKET", socket.to_string())
                .env("SEEDDESK_FOOTAGE_RENDERER_RING", ring.to_string());
        })
    }
}

/// Starts the daemon for `display`, whose logical rectangle is `rectangle`.
pub(super) fn start(display: &Display, rectangle: Rect) -> Result<BackgroundDaemon> {
    let (executable, libraries) =
        recorded_executable("root-all-features", "lib", "seeddesk_renderer")?;
    let mut config = RenderDaemonConfig {
        preferred_transport: TransportKind::MemfdShm,
        forced_tier: Some(RendererBackendKind::Vulkan),
        device: "the recording".to_owned(),
        ..RenderDaemonConfig::default()
    };
    for watchdog in [
        &mut config.frame_watchdog,
        &mut config.request_watchdog,
        &mut config.warmup_watchdog,
    ] {
        watchdog.limit = ANSWER_LIMIT;
    }
    let mut host = RenderDaemonHost::with_launcher(config, Box::new(RecordedDaemon { libraries }));
    let backend = host
        .start_and_wait(executable)
        .context(
            "start the render daemon `theme-artwork full` needs, which draws with Mesa's software \
             Vulkan (lavapipe)",
        )?
        .backend;
    ensure!(
        backend == RendererBackendKind::Vulkan,
        "the recording's render daemon draws with {backend:?}, not Vulkan"
    );
    let (width, height) = (u32::from(display.width), u32::from(display.height));
    let scale = u16::try_from(display.scale_percent).context("the display's scale")?;
    host.configure_output_swapchain(
        BACKGROUND_OUTPUT,
        OutputShape {
            width,
            height,
            refresh_mhz: u32::from(display.refresh_hz) * 1000,
            scale_percent: scale,
            scans_out: false,
        },
        SwapchainBacking::allocate_memfd_shm(width, height, None)?,
    )?;
    host.set_output_viewport(
        BACKGROUND_OUTPUT,
        rectangle.x as f32,
        rectangle.y as f32,
        scale,
    )?;
    Ok(BackgroundDaemon::recording(host))
}
