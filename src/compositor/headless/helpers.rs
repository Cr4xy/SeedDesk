//! Shared ergonomic helpers for headless session scenarios.
//!
//! Every helper that asserts or unwraps carries `#[track_caller]` so failures
//! point directly at the calling test rather than inside this module.

use super::launches::StartedLaunch;
use super::probe::{middle, Probe, ProbeIdentity};
use super::*;

pub(super) fn point(x: f64, y: f64) -> crate::model::Point {
    crate::model::Point { x, y }
}

#[track_caller]
pub(super) fn logical(node: &WidgetInventoryNode) -> Rect {
    let span = node
        .region
        .spans
        .iter()
        .find(|span| span.coverage > 0)
        .unwrap_or_else(|| panic!("{} is not shown", node.label));
    let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
    Rect {
        x: span.rectangle.x / unit,
        y: span.rectangle.y / unit,
        width: span.rectangle.width / unit,
        height: span.rectangle.height / unit,
    }
}

/// An in-flight generation-control request whose reply will be awaited once
/// any broker-side barrier is released.
pub(super) struct PendingControlExchange {
    client: UnixStream,
    worker: thread::JoinHandle<Result<()>>,
}

impl PendingControlExchange {
    pub(super) fn end_client(&self) {
        crate::socket_end::end_socket(&self.client);
    }

    #[track_caller]
    pub(super) fn discard(self, session: &mut HeadlessSession) {
        drop(self.client);
        session.settle();
        let _ = self.worker.join().unwrap();
    }
}

impl HeadlessStart {
    pub(super) fn default_display() -> Self {
        Self::single("Virtual-1", 1280, 800)
    }

    pub(super) fn single(name: &'static str, width: u16, height: u16) -> Self {
        Self::new(&[VirtualDisplay::new(name, width, height)])
    }
}

impl HeadlessSession {
    #[track_caller]
    pub(super) fn start_default() -> Self {
        Self::start_with(HeadlessStart::default_display())
    }

    #[track_caller]
    pub(super) fn start_single(name: &'static str, width: u16, height: u16) -> Self {
        Self::start_with(HeadlessStart::single(name, width, height))
    }

    #[track_caller]
    pub(super) fn start_software(name: &'static str, width: u16, height: u16) -> Self {
        let mut session = Self::start_single(name, width, height);
        session.enable_software_rendering();
        session
    }

    #[track_caller]
    pub(super) fn open_window(&mut self, title: &str, size: (i32, i32)) -> (Probe, usize) {
        let mut probe = self.connect();
        let window = probe.create_window(self, title, size, None);
        (probe, window)
    }

    #[track_caller]
    pub(super) fn open_window_as(
        &mut self,
        identity: ProbeIdentity,
        title: &str,
        size: (i32, i32),
    ) -> (Probe, usize) {
        let mut probe = self.connect_as(identity);
        let window = probe.create_window(self, title, size, None);
        (probe, window)
    }

    #[track_caller]
    pub(super) fn window_center(&self, window: u64) -> crate::model::Point {
        middle(self.client_rectangle(window))
    }

    #[track_caller]
    pub(super) fn window_center_titled(&self, title: &str) -> crate::model::Point {
        self.window_center(self.window_id(title))
    }

    #[track_caller]
    pub(super) fn click_window(&mut self, window: u64) {
        self.click(self.window_center(window));
    }

    #[track_caller]
    pub(super) fn click_window_titled(&mut self, title: &str) -> u64 {
        let id = self.window_id(title);
        self.click_window(id);
        id
    }

    #[track_caller]
    pub(super) fn raise_and_click(&mut self, probe: &mut Probe, title: &str) {
        self.raise(title);
        self.click_window_titled(title);
        self.roundtrip(probe);
    }

    #[track_caller]
    pub(super) fn focus_window(&mut self, probe: &mut Probe, title: &str) -> u32 {
        self.raise_and_click(probe, title);
        probe.last_press().expect("the press reached the window")
    }

    #[track_caller]
    pub(super) fn wait_for_clipboard_backup(&mut self, owner: &mut Probe, what: &str) {
        self.wait_for(what, |session| {
            session.roundtrip(owner);
            session.runtime.wayland.clipboard_backup_ready()
        });
    }

    #[track_caller]
    pub(super) fn inventory(&mut self) -> Inventory {
        Inventory {
            inventory: self.ui_inventory(),
        }
    }

    pub(super) fn locked(&self) -> bool {
        self.runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
    }

    #[track_caller]
    pub(super) fn unlock(&mut self) {
        self.type_text(HEADLESS_PASSPHRASE);
        self.tap(keys::ENTER);
        self.wait_for("the lock screen to accept its passphrase", |session| {
            !session.locked()
        });
    }

    #[track_caller]
    pub(super) fn call_desktop_service_json(
        &mut self,
        launch: &StartedLaunch,
        request: &impl serde::Serialize,
    ) -> ServiceCall {
        let body = serde_json::to_vec(request).expect("encode desktop service request");
        self.call_desktop_service_as(launch, &body)
    }

    #[track_caller]
    pub(super) fn answer_json<T: serde::de::DeserializeOwned>(&mut self, call: &ServiceCall) -> T {
        serde_json::from_slice(&self.answer(call)).expect("decode desktop service JSON answer")
    }

    #[track_caller]
    pub(super) fn ask_desktop_service<T: serde::de::DeserializeOwned>(
        &mut self,
        launch: &StartedLaunch,
        request: &impl serde::Serialize,
    ) -> T {
        let call = self.call_desktop_service_json(launch, request);
        self.answer_json(&call)
    }

    #[track_caller]
    pub(super) fn attach_generation_control(&mut self) -> HeadlessGenerationControl {
        headless_generation_control_dispatcher(
            &mut self.event_loop,
            &self.runtime.application_session,
            &self.runtime.generation_catalog.directory,
        )
        .expect("the headless session serves the real control protocol")
    }

    #[track_caller]
    pub(super) fn begin_control_exchange(
        &self,
        control: &HeadlessGenerationControl,
        request: &serde_json::Value,
        descriptors: &[std::os::fd::BorrowedFd<'_>],
        uid: u32,
    ) -> Result<PendingControlExchange> {
        let (mut client, server) = UnixStream::pair()?;
        let encoded = serde_json::to_vec(request)?;
        let sent = if descriptors.is_empty() {
            0
        } else {
            crate::unix_socket::send_with_descriptors(&client, &encoded, descriptors)?
        };
        io::Write::write_all(&mut client, &encoded[sent..])?;
        client.shutdown(std::net::Shutdown::Write)?;
        client.set_nonblocking(true)?;
        let sender = control.clone();
        let worker =
            thread::spawn(move || headless_generation_control_connection(server, uid, &sender));
        Ok(PendingControlExchange { client, worker })
    }

    #[track_caller]
    pub(super) fn finish_control_exchange(
        &mut self,
        mut pending: PendingControlExchange,
    ) -> Result<serde_json::Value> {
        let mut bytes = Vec::new();
        let mut result = None;
        self.wait_for("the broker's generation-control reply", |_| {
            match pending.client.read_to_end(&mut bytes) {
                Ok(_) => result = Some(Ok(())),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return false,
                Err(error) => result = Some(Err(error)),
            }
            true
        });
        pending
            .worker
            .join()
            .expect("the control connection thread panicked")?;
        result.expect("the connection completed")?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    #[track_caller]
    pub(super) fn control_exchange(
        &mut self,
        control: &HeadlessGenerationControl,
        request: &serde_json::Value,
        uid: u32,
    ) -> Result<serde_json::Value> {
        self.control_exchange_with_descriptors(control, request, &[], uid)
    }

    #[track_caller]
    pub(super) fn control_exchange_with_descriptors(
        &mut self,
        control: &HeadlessGenerationControl,
        request: &serde_json::Value,
        descriptors: &[std::os::fd::BorrowedFd<'_>],
        uid: u32,
    ) -> Result<serde_json::Value> {
        let pending = self.begin_control_exchange(control, request, descriptors, uid)?;
        self.finish_control_exchange(pending)
    }

    #[track_caller]
    pub(super) fn window_record(&self, window: u64) -> &WindowRecord {
        self.runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window)
            .unwrap_or_else(|| panic!("no canonical window {window}"))
    }

    #[track_caller]
    pub(super) fn window_surface(
        &self,
        title: &str,
    ) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
        self.window_record(self.window_id(title))
            .surface()
            .unwrap_or_else(|| panic!("window {title:?} has no surface"))
    }

    pub(super) fn display_configurations(
        &self,
    ) -> Vec<crate::desktop_protocol::DisplayConfiguration> {
        self.displays()
            .into_iter()
            .zip(self.layout())
            .map(
                |(display, rectangle)| crate::desktop_protocol::DisplayConfiguration {
                    adaptive_sync: Default::default(),
                    enabled: true,
                    name: display.name,
                    x: rectangle.x,
                    y: rectangle.y,
                    mode: display.mode,
                    scale_percent: display.scale_percent,
                    primary: display.primary,
                    orientation: display.orientation,
                    mirror_of: display.mirror_of,
                },
            )
            .collect()
    }

    #[track_caller]
    pub(super) fn reload_canonical_generation(
        &mut self,
        desktop: &'static str,
        applications: &'static str,
    ) -> String {
        let candidate = self.stage_generation(super::generations::Bundle {
            desktop,
            applications,
        });
        self.select_canonical(&candidate);
        self.press_reload();
        candidate
    }

    #[track_caller]
    pub(super) fn adopt_gpu_scene(
        &mut self,
        scene: crate::desktop_protocol::GpuScene,
    ) -> Result<()> {
        let before = self.runtime.wayland.desktop_snapshot();
        let mut after = before.clone();
        after.appearance.gpu_scene = scene;
        let after = self.runtime.prepare_gpu_migration(&before, after)?;
        self.runtime.apply_desktop_state(&after);
        Ok(())
    }

    #[track_caller]
    pub(super) fn adopt_gpu_scene_with_background(
        &mut self,
        scene: crate::desktop_protocol::GpuScene,
        background_rgba: [u8; 4],
    ) -> Result<()> {
        let before = self.runtime.wayland.desktop_snapshot();
        let mut after = before.clone();
        after.appearance.gpu_scene = scene;
        after.appearance.background_rgba = background_rgba;
        let after = self.runtime.prepare_gpu_migration(&before, after)?;
        self.runtime.apply_desktop_state(&after);
        Ok(())
    }
}
