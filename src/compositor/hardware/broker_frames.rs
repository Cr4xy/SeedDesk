//! Which renderer draws a display's frames, and why the broker's own does
//! where the render daemon would.
//!
//! Every path that hands a frame back to the broker answers a [`BrokerDraw`].
//! Each broker-drawn frame is counted under its reason in the minute
//! performance record; a display's [`DrawerLog`] writes a line only when its
//! drawer changes, at most [`MAX_LINES`] in each [`LINE_WINDOW`].

use super::*;
use crate::performance::BrokerFrameReason;
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::backend::renderer::{buffer_dimensions, buffer_type, BufferType};

/// The longest daemon refusal a log line repeats.
const MAX_REFUSAL_CHARS: usize = 200;
/// The lines one display may write about its drawer in each window.
const MAX_LINES: u32 = 8;
const LINE_WINDOW: Duration = Duration::from_secs(60);

/// What kind of surface kept a display from the daemon: nothing that names
/// its content.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SurfaceFacts {
    /// `x11` or `wayland`.
    pub(super) window_system: &'static str,
    /// The application its launch records, if a launch is known for it.
    pub(super) application_id: Option<String>,
    /// `dmabuf`, `shm`, `other` or `none`.
    pub(super) buffer: &'static str,
    /// DRM FourCC of a DMA-BUF, `wl_shm` format of a shared-memory buffer.
    pub(super) format: Option<String>,
    pub(super) modifier: Option<u64>,
    pub(super) planes: usize,
    pub(super) size: (i32, i32),
    pub(super) buffer_scale: i32,
    /// Device pixels per logical one its client is measured in.
    pub(super) client_scale: f64,
    pub(super) transform: String,
    /// Why the daemon does not take its buffer.
    pub(super) refusal: Option<String>,
}

impl SurfaceFacts {
    /// The facts of `surface` as it stands committed.
    pub(super) fn of(wayland: &WaylandState, surface: &WlSurface, refusal: Option<&str>) -> Self {
        let client = surface.client();
        let x_server = client
            .as_ref()
            .and_then(|client| client.get_data::<XWaylandClientData>());
        let mut facts = Self {
            window_system: if x_server.is_some() { "x11" } else { "wayland" },
            application_id: client
                .as_ref()
                .and_then(|client| wayland.launch_application_id(client)),
            buffer: "none",
            client_scale: x_server.map_or(1.0, |data| data.compositor_state.client_scale()),
            refusal: refusal.map(|reason| reason.chars().take(MAX_REFUSAL_CHARS).collect()),
            ..Self::default()
        };
        let _ = with_renderer_surface_state(surface, |state| {
            facts.buffer_scale = state.buffer_scale();
            facts.transform = format!("{:?}", state.buffer_transform());
            let Some(buffer) = state.buffer() else {
                return;
            };
            if let Some(size) = buffer_dimensions(buffer) {
                facts.size = (size.w, size.h);
            }
            facts.buffer = match buffer_type(buffer) {
                Some(BufferType::Dma) => "dmabuf",
                Some(BufferType::Shm) => "shm",
                _ => "other",
            };
            if let Ok(dmabuf) = get_dmabuf(buffer) {
                use smithay::backend::allocator::Buffer as _;
                let format = dmabuf.format();
                facts.format = Some(format!("{:#010x}", format.code as u32));
                facts.modifier = Some(u64::from(format.modifier));
                facts.planes = dmabuf.num_planes();
            } else if let Ok(format) =
                smithay::wayland::shm::with_buffer_contents(buffer, |_, _, spec| spec.format)
            {
                facts.format = Some(format!("{format:?}"));
            }
        });
        facts
    }

    /// Whether both describe the same kind of surface: a window being resized
    /// is no new reason.
    fn same_kind(&self, other: &Self) -> bool {
        (
            self.window_system,
            &self.application_id,
            self.buffer,
            &self.format,
            self.modifier,
            &self.transform,
            &self.refusal,
        ) == (
            other.window_system,
            &other.application_id,
            other.buffer,
            &other.format,
            other.modifier,
            &other.transform,
            &other.refusal,
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct BrokerDraw {
    pub(super) reason: BrokerFrameReason,
    pub(super) surface: Option<Box<SurfaceFacts>>,
}

impl From<BrokerFrameReason> for BrokerDraw {
    fn from(reason: BrokerFrameReason) -> Self {
        Self {
            reason,
            surface: None,
        }
    }
}

impl BrokerDraw {
    pub(super) fn about(
        reason: BrokerFrameReason,
        wayland: &WaylandState,
        surface: &WlSurface,
        refusal: Option<&str>,
    ) -> Self {
        Self {
            reason,
            surface: Some(Box::new(SurfaceFacts::of(wayland, surface, refusal))),
        }
    }

    pub(super) fn with_surface(mut self, surface: Option<SurfaceFacts>) -> Self {
        self.surface = surface.map(Box::new);
        self
    }

    fn same_kind(&self, other: &Self) -> bool {
        self.reason == other.reason
            && match (&self.surface, &other.surface) {
                (None, None) => true,
                (Some(this), Some(other)) => this.same_kind(other),
                _ => false,
            }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Drawer {
    Daemon,
    Broker(BrokerDraw),
}

impl Drawer {
    fn same_kind(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Daemon, Self::Daemon) => true,
            (Self::Broker(this), Self::Broker(other)) => this.same_kind(other),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DrawerChange {
    pub(super) drawer: Drawer,
    /// The daemon drew this display's frames when the last line was written.
    pub(super) daemon_before: bool,
    /// Changes since the last line that wrote none of their own.
    pub(super) unlogged: u64,
}

#[derive(Default)]
pub(super) struct DrawerLog {
    current: Option<Drawer>,
    logged: Option<Drawer>,
    window_start: Option<Instant>,
    lines: u32,
    unlogged: u64,
}

impl DrawerLog {
    /// Emits a log line if the drawer differs from the last logged one and the rate window allows;
    /// suppressed changes emit once the window opens if still current.
    pub(super) fn note(&mut self, drawer: Drawer, now: Instant) -> Option<DrawerChange> {
        let changed = !self
            .current
            .as_ref()
            .is_some_and(|current| current.same_kind(&drawer));
        if changed {
            self.unlogged = self.unlogged.saturating_add(1);
            self.current = Some(drawer.clone());
        }
        if self
            .logged
            .as_ref()
            .is_some_and(|logged| logged.same_kind(&drawer))
        {
            return None;
        }
        if self
            .window_start
            .is_none_or(|start| now.saturating_duration_since(start) >= LINE_WINDOW)
        {
            self.window_start = Some(now);
            self.lines = 0;
        }
        if self.lines >= MAX_LINES {
            return None;
        }
        self.lines += 1;
        let daemon_before = matches!(self.logged, Some(Drawer::Daemon));
        self.logged = Some(drawer.clone());
        Some(DrawerChange {
            drawer,
            daemon_before,
            unlogged: std::mem::take(&mut self.unlogged).saturating_sub(1),
        })
    }
}

/// Writes `change` for the display `output`, at a level kept by default.
pub(super) fn log_drawer_change(
    node: impl std::fmt::Debug,
    crtc: impl std::fmt::Debug,
    output: &str,
    change: &DrawerChange,
) {
    let unlogged_changes = change.unlogged;
    let Drawer::Broker(draw) = &change.drawer else {
        info!(
            event = "render_daemon_kms_scanout_active",
            ?node,
            ?crtc,
            output,
            unlogged_changes,
            "the render daemon's frames are shown on this display"
        );
        return;
    };
    let reason = draw.reason.key();
    let facts = draw.surface.as_deref();
    let message = if change.daemon_before {
        "the broker's renderer draws this display again"
    } else {
        "the broker's renderer draws this display"
    };
    macro_rules! write_line {
        ($event:literal) => {
            info!(
                event = $event,
                ?node,
                ?crtc,
                output,
                reason,
                unlogged_changes,
                window_system = facts.map(|facts| facts.window_system),
                application_id = facts.and_then(|facts| facts.application_id.as_deref()),
                buffer = facts.map(|facts| facts.buffer),
                format = facts.and_then(|facts| facts.format.as_deref()),
                modifier = facts
                    .and_then(|facts| facts.modifier)
                    .map(|modifier| format!("{modifier:#018x}"))
                    .as_deref(),
                planes = facts.map(|facts| facts.planes),
                width = facts.map(|facts| facts.size.0),
                height = facts.map(|facts| facts.size.1),
                buffer_scale = facts.map(|facts| facts.buffer_scale),
                client_scale = facts.map(|facts| facts.client_scale),
                transform = facts.map(|facts| facts.transform.as_str()),
                refusal = facts.and_then(|facts| facts.refusal.as_deref()),
                "{message}"
            )
        };
    }
    if change.daemon_before {
        write_line!("render_daemon_kms_scanout_left");
    } else {
        write_line!("render_daemon_kms_scanout_away");
    }
}

impl WaylandState {
    fn launch_application_id(&self, client: &Client) -> Option<String> {
        if let Some(instance) = self
            .xwayland
            .iter()
            .find(|instance| instance.client.id() == client.id())
        {
            return Some(instance.application_id.clone());
        }
        client
            .get_data::<ClientState>()
            .and_then(|data| data.application.as_ref())
            .map(|application| application.application_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broker(reason: BrokerFrameReason) -> Drawer {
        Drawer::Broker(reason.into())
    }

    fn surface(size: (i32, i32), modifier: u64) -> Drawer {
        Drawer::Broker(BrokerDraw {
            reason: BrokerFrameReason::BufferLayout,
            surface: Some(Box::new(SurfaceFacts {
                window_system: "x11",
                application_id: Some("desktop-entry".to_owned()),
                buffer: "dmabuf",
                modifier: Some(modifier),
                size,
                ..SurfaceFacts::default()
            })),
        })
    }

    /// Minutes of frames away from the daemon at 144 Hz are one line, a change
    /// of reason is another, and the return a third.
    #[test]
    fn a_display_away_for_minutes_writes_one_line_for_each_change() {
        let start = crate::clock::behaviour();
        let frame = Duration::from_nanos(6_944_444);
        let mut log = DrawerLog::default();
        let mut lines = Vec::new();
        for index in 0..60_000_u32 {
            let drawer = match index {
                0..10 => Drawer::Daemon,
                // Resized while away: still the same reason.
                10..30_000 => surface((i32::try_from(index).unwrap(), 10), 7),
                30_000..50_000 => broker(BrokerFrameReason::Magnified),
                _ => Drawer::Daemon,
            };
            lines.extend(log.note(drawer, start + frame * index));
        }
        let drawn: Vec<_> = lines
            .iter()
            .map(|line| match &line.drawer {
                Drawer::Daemon => "daemon",
                Drawer::Broker(draw) => draw.reason.key(),
            })
            .collect();
        assert_eq!(drawn, ["daemon", "buffer_layout", "magnified", "daemon"]);
        assert!(lines.iter().all(|line| line.unlogged == 0));
        assert_eq!(
            lines
                .iter()
                .map(|line| line.daemon_before)
                .collect::<Vec<_>>(),
            [false, true, false, false]
        );
    }

    #[test]
    fn a_flapping_display_is_bounded_and_its_last_state_is_still_written() {
        let start = crate::clock::behaviour();
        let mut log = DrawerLog::default();
        let mut lines = 0;
        for index in 0..1_000_u32 {
            let drawer = if index % 2 == 0 {
                Drawer::Daemon
            } else {
                broker(BrokerFrameReason::CursorSize)
            };
            lines += u32::from(
                log.note(drawer, start + Duration::from_millis(u64::from(index)))
                    .is_some(),
            );
        }
        assert_eq!(lines, MAX_LINES);
        let late = broker(BrokerFrameReason::Magnified);
        assert!(log
            .note(late.clone(), start + Duration::from_secs(2))
            .is_none());
        let line = log
            .note(late.clone(), start + LINE_WINDOW)
            .expect("the standing change is written");
        assert_eq!(line.drawer, late);
        assert_eq!(line.unlogged, 1_000 - u64::from(MAX_LINES));
        assert!(log.note(late, start + LINE_WINDOW * 2).is_none());
    }

    #[test]
    fn a_surface_of_another_kind_is_a_change_and_its_size_is_not() {
        let start = crate::clock::behaviour();
        let mut log = DrawerLog::default();
        assert!(log.note(surface((10, 10), 1), start).is_some());
        assert!(log.note(surface((20, 10), 1), start).is_none());
        assert!(log.note(surface((20, 10), 2), start).is_some());
    }
}
