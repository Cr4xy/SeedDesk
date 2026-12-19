//! What a display's render daemon is handed of the windows standing on it,
//! and what keeps a display from its daemon, end to end on a headless session.
//!
//! A virtual display has no DRM device, so nothing is scanned out here: the
//! broker's own plan of a daemon frame (`plan_daemon_frame`) is made against a
//! mock daemon, which takes the windows' buffers over the real protocol.

use super::launches::StandIn;
use super::probe::*;
use super::x_probe::*;
use super::*;
use crate::compositor::hardware_broker_frames::{log_drawer_change, BrokerDraw, Drawer, DrawerLog};
use crate::compositor::rendering::daemon_host::{tests::mock_daemon_importing, RenderDaemonHost};
use crate::performance::BrokerFrameReason;
use seeddesk_core::renderer_protocol::{CompositedSurfacePlacement, DrmFormatModifier};
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use std::sync::atomic::Ordering;

/// Block-linear, which the mock daemon imports, and the compressed layout an
/// NVIDIA driver prefers, which it does not.
const TILED: u64 = 0x0300_0000_0060_6014;
const COMPRESSED: u64 = 0x0300_0000_00e0_8014;

fn layout(modifier: u64) -> DrmFormatModifier {
    DrmFormatModifier {
        fourcc: Fourcc::Xrgb8888 as u32,
        modifier,
        plane_count: 1,
        renderable: true,
        sampleable: Some(true),
    }
}

impl HeadlessSession {
    /// What `daemon` would be handed for the first display's frame.
    fn daemon_frame(
        &mut self,
        daemon: &mut RenderDaemonHost,
    ) -> std::result::Result<Vec<CompositedSurfacePlacement>, BrokerDraw> {
        let output = self.layout()[0];
        self.runtime.plan_headless_daemon_frame(daemon, output)
    }

    fn placement_of(
        &mut self,
        window: u64,
        placements: &[CompositedSurfacePlacement],
    ) -> Option<CompositedSurfacePlacement> {
        let surface = self
            .runtime
            .wayland
            .windows
            .iter()
            .find(|candidate| candidate.id == window)?
            .shell
            .surface()?;
        let id = self.runtime.wayland.renderer_surface_id(&surface);
        placements
            .iter()
            .find(|placement| placement.surface_id == id)
            .cloned()
    }
}

/// One 3840 by 2160 display at 144 Hz, arranged at 200 %, where an X server is
/// measured in two device pixels per desktop pixel.
fn fine_display() -> HeadlessStart {
    let store = serde_json::json!({
        "schema": 2,
        "displays": [{
            "name": "Virtual-1",
            "enabled": true,
            "x": 0,
            "y": 0,
            "mode": { "width": 3840, "height": 2160, "refresh_mhz": 144_000 },
            "scale_percent": 200,
            "primary": true,
        }],
        "generation": { "hidden_bars": [] },
    });
    HeadlessStart::new(&[VirtualDisplay::with_modes(
        "Virtual-1",
        &[(3840, 2160, 144)],
    )])
    .store(serde_json::to_vec(&store).expect("a store document"))
    .x_servers()
    .application(StandIn::seedterm())
}

/// An X11 window on a scaled 144 Hz display is drawn by the render daemon:
/// its buffer is registered and placed whole, device pixel for device pixel,
/// where the window stands.
#[test]
fn an_x_window_on_a_scaled_144_hz_display_is_drawn_by_the_render_daemon() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(fine_display());
    let shown = session.displays()[0].clone();
    assert_eq!(shown.scale_percent, 200);
    let (_launch, _terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    let window = program.create_window(&mut session, "Game", (320, 320), InputModel::Passive);
    program.fill(&mut session, window, 0x00_20_40_60);
    let id = session.window_id("Game");
    session.wait_for("the X window's pixels", |session| {
        // The server draws its next buffer once a refresh told it the one
        // before was shown.
        session.advance_a_frame();
        session.window_colour(id) == Some(0x00_20_40_60)
    });
    let (mut daemon, registered) = mock_daemon_importing(vec![layout(TILED)]);
    let placements = session
        .daemon_frame(&mut daemon)
        .expect("the daemon draws a display showing an X window");
    let placed = session
        .placement_of(id, &placements)
        .expect("the X window is in the daemon's frame");
    let client = session.client_rectangle(id);
    let (width, height) = (client.width as f32, client.height as f32);
    assert_eq!(
        placed.bounds,
        [client.x as f32, client.y as f32, width, height]
    );
    assert_eq!(placed.source_rect, [0.0, 0.0, width * 2.0, height * 2.0]);
    assert!(daemon.client_buffer_ids().contains(&placed.buffer_id));
    assert!(registered.load(Ordering::SeqCst) >= 1);
    daemon.shutdown();
}

/// Unlisted GPU buffer layouts withhold the display from the daemon and log once across frames
/// (with reason and surface kind); switching to an importable layout restores the display and logs
/// once.
#[test]
fn an_unimportable_layout_is_written_once_and_an_importable_one_returns_the_display() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::with_modes("Virtual-1", &[(1280, 800, 144)])])
            .capture_logs(),
    );
    session.offer_dmabuf_layouts(&[TILED, COMPRESSED]);
    let mut program = session.connect_as(ProbeIdentity::new("desktop-entry", 1));
    program.create_window(&mut session, "Secret title", (400, 300), None);
    let id = session.window_id("Secret title");
    let (mut daemon, registered) = mock_daemon_importing(vec![layout(TILED)]);
    let mut log = DrawerLog::default();
    let frame = Duration::from_nanos(6_944_444);
    let start = crate::clock::behaviour();
    let mut frames = 0;
    let mut draw = |session: &mut HeadlessSession, daemon: &mut RenderDaemonHost| {
        let planned = session.daemon_frame(daemon);
        let drawer = match &planned {
            Ok(_) => Drawer::Daemon,
            Err(draw) => Drawer::Broker(draw.clone()),
        };
        if let Some(change) = log.note(drawer, start + frame * frames) {
            log_drawer_change("card", "63", "DP-5", &change);
        }
        frames += 1;
        planned
    };
    draw(&mut session, &mut daemon).expect("a shared-memory window is the daemon's");

    program.draw_dmabuf(&mut session, 0, COMPRESSED);
    let taken = registered.load(Ordering::SeqCst);
    for _ in 0..300 {
        let refused = draw(&mut session, &mut daemon).expect_err("the layout is not importable");
        assert_eq!(refused.reason, BrokerFrameReason::BufferLayout);
        let facts = refused.surface.expect("what kind of surface it is");
        assert_eq!(facts.window_system, "wayland");
        assert_eq!(facts.application_id.as_deref(), Some("desktop-entry"));
        assert_eq!(facts.buffer, "dmabuf");
        assert_eq!(facts.modifier, Some(COMPRESSED));
        assert_eq!(facts.planes, 1);
        assert_eq!(
            facts.refusal.as_deref(),
            Some("the daemon did not list this layout")
        );
    }
    assert_eq!(
        registered.load(Ordering::SeqCst),
        taken,
        "the daemon is not asked about a layout it never listed"
    );

    program.draw_dmabuf(&mut session, 0, TILED);
    for _ in 0..300 {
        let placements = draw(&mut session, &mut daemon).expect("the daemon imports the layout");
        assert!(session.placement_of(id, &placements).is_some());
    }
    assert!(registered.load(Ordering::SeqCst) > taken);

    let logged = session.captured_logs();
    let lines = |event: &str| {
        logged
            .lines()
            .filter(|line| line.contains(event))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let left = lines("render_daemon_kms_scanout_left");
    assert_eq!(left.len(), 1, "{left:?}");
    for part in [
        "buffer_layout",
        "DP-5",
        "wayland",
        "desktop-entry",
        "dmabuf",
        "0x0300000000e08014",
        "the daemon did not list this layout",
    ] {
        assert!(left[0].contains(part), "{part} is missing from {}", left[0]);
    }
    assert!(!left[0].contains("Secret title"));
    // The first frame, and the return.
    let active = lines("render_daemon_kms_scanout_active");
    assert_eq!(active.len(), 2, "{active:?}");
    assert!(active.iter().all(|line| line.contains("DP-5")));
    daemon.shutdown();
}

/// A subsurface's shared-memory upload pool is dropped on the next daemon frame
/// once it removes its picture, while its parent window's pool stays; painting
/// the subsurface again allocates a fresh pool and registers its buffer.
#[test]
fn removing_a_subsurfaces_picture_drops_its_shm_upload_pool_and_repainting_restores_it() {
    seeddesk_test_seal::seal_test!();
    use ::wayland_client::Proxy;
    use smithay::reexports::wayland_server::Resource as _;

    let mut session = HeadlessSession::start_single("Virtual-1", 1280, 800);
    let (mut program, window) = session.open_window("Window with subsurface", (400, 300));
    let root = program.window_surface(window);
    let child = program.create_surface();
    let role = program.subsurface(&child, &root);
    role.set_desync();
    let blue: [u8; 4] = [41, 79, 211, 255]; // theme-ratchet: content
    let green: [u8; 4] = [23, 179, 61, 255]; // theme-ratchet: content
    program.paint_whole_surface(&child, (80, 60), &blue.repeat(80 * 60));
    session.roundtrip(&mut program);
    session.settle();

    let server_root = session.window_surface("Window with subsurface");
    let server_child = compositor::get_children(&server_root)
        .into_iter()
        .find(|surface| surface.id().protocol_id() == child.id().protocol_id())
        .expect("server subsurface exists");
    let root_surface_id = session.runtime.wayland.renderer_surface_id(&server_root);
    let child_surface_id = session.runtime.wayland.renderer_surface_id(&server_child);

    let (mut daemon, _registered) = mock_daemon_importing(vec![layout(TILED)]);
    let placements = session
        .daemon_frame(&mut daemon)
        .expect("daemon draws window and subsurface");
    assert!(
        placements
            .iter()
            .any(|placement| placement.surface_id == child_surface_id),
        "subsurface is placed in the daemon frame"
    );
    assert!(
        daemon.client_shm_upload_pool(root_surface_id).is_some(),
        "window has an upload pool after daemon_frame"
    );
    assert!(
        daemon.client_shm_upload_pool(child_surface_id).is_some(),
        "subsurface has an upload pool after daemon_frame"
    );

    child.attach(None, 0, 0);
    child.commit();
    session.roundtrip(&mut program);
    session.settle();
    let placements = session
        .daemon_frame(&mut daemon)
        .expect("daemon draws window after subsurface removes its picture");
    assert!(
        daemon.client_shm_upload_pool(child_surface_id).is_none(),
        "subsurface upload pool is dropped when its picture is removed"
    );
    assert!(
        daemon.client_shm_upload_pool(root_surface_id).is_some(),
        "window upload pool stays while its picture stays"
    );
    assert!(
        placements
            .iter()
            .all(|placement| placement.surface_id != child_surface_id),
        "subsurface without a picture has no placement"
    );

    program.paint_whole_surface(&child, (80, 60), &green.repeat(80 * 60));
    session.roundtrip(&mut program);
    session.settle();
    let placements = session
        .daemon_frame(&mut daemon)
        .expect("daemon draws repainted subsurface");
    assert!(
        daemon.client_shm_upload_pool(child_surface_id).is_some(),
        "repainted subsurface gets a fresh upload pool"
    );
    let placed = placements
        .iter()
        .find(|placement| placement.surface_id == child_surface_id)
        .expect("repainted subsurface is placed in the daemon frame");
    assert!(
        daemon.client_buffer_ids().contains(&placed.buffer_id),
        "repainted subsurface's buffer is registered with the daemon"
    );
    drop(role);
    daemon.shutdown();
}

/// A dragged icon stays behind the foreground microphone copy on the Chrome
/// plane (while still covering the rest of the bar) and moves beneath
/// SeedDesk's art on the Modal plane on both the broker and render daemon
/// paths.
#[test]
fn a_drag_icon_stays_behind_the_microphone_copy_and_modal_plates_on_both_paths() {
    seeddesk_test_seal::seal_test!();
    use super::sound_server::SoundServer;
    use seeddesk_core::renderer_protocol::CompositedSurfaceLayer;

    const OUTPUT: &str = "Virtual-1";
    let server = SoundServer::start("Headless output", 40);
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let (mut client, window) = session.open_window("Drag icon probe", (420, 300));
    let _recording = server.start_recording();
    let mic_button = session.wait_for_recording_notice();
    let (mut daemon, _) = mock_daemon_importing(vec![layout(TILED)]);

    // 1. Chrome plane: drag icon reaches over the bar and microphone copy.
    session.move_pointer(point(40.0, 40.0));
    let baseline_chrome = session.render_output(OUTPUT);
    let content = session.client_rectangle(session.window_id("Drag icon probe"));
    session.move_pointer(super::probe::middle(content));
    session.button(true);
    session.roundtrip(&mut client);
    let press = client.last_press().expect("press serial for drag");
    let icon_color: [u8; 4] = [29, 199, 83, 255]; // theme-ratchet: content
    client.start_drag_with_icon_rgba(
        &mut session,
        window,
        press,
        b"drag",
        (260, 120),
        &icon_color.repeat(260 * 120),
    );
    // Position pointer so the 260x120 icon covers both the bar to the left of
    // the microphone copy and the microphone copy itself (while keeping the
    // pointer arrow itself outside mic_button).
    let chrome_drag_at = point(
        f64::from((mic_button.x - 100).max(20)),
        f64::from((mic_button.y - 40).max(20)),
    );
    session.move_pointer(chrome_drag_at);
    session.roundtrip(&mut client);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Chrome
    );
    let with_drag_chrome = session.render_output(OUTPUT);
    for y in mic_button.y..mic_button.bottom() {
        for x in mic_button.x..mic_button.right() {
            assert_eq!(
                with_drag_chrome.pixel(x as u32, y as u32),
                baseline_chrome.pixel(x as u32, y as u32),
                "Chrome microphone copy pixel ({x}, {y}) changed under drag icon"
            );
        }
    }
    // Over the rest of the bar beside the copy, the drag icon draws as today.
    assert_eq!(
        with_drag_chrome.pixel((mic_button.x - 20) as u32, (mic_button.y + 10) as u32),
        icon_color,
        "drag icon still draws over the rest of the bar on Chrome"
    );
    let placements_chrome = session
        .daemon_frame(&mut daemon)
        .expect("daemon plans Chrome frame with drag icon");
    let drag_chrome = placements_chrome
        .iter()
        .find(|p| p.layer == CompositedSurfaceLayer::DragIcon)
        .expect("drag icon placement present on Chrome");
    assert!(
        drag_chrome.above_shell,
        "drag icon placement must have above_shell=true on Chrome"
    );
    session.button(false);
    session.roundtrip(&mut client);

    // 2. Modal plane: fullscreen window + recording raises the "Microphone in
    // use" plate on Modal. The drag icon stays beneath the plate on the broker
    // path (still visible beside it) and has above_shell=false in daemon plans.
    client.set_fullscreen(&mut session, window);
    client.draw(&mut session, window);
    session.wait_for("Modal microphone plate to appear", |session| {
        session.advance(Duration::from_millis(50));
        session.runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Modal
            && session
                .runtime
                .wayland
                .desktop_scene
                .iter()
                .any(|el| el.pointer_opaque)
    });
    let plate_rect = {
        let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
        let scene_rect = session
            .runtime
            .wayland
            .desktop_scene
            .iter()
            .filter(|el| el.pointer_opaque)
            .map(|el| el.rectangle)
            .max_by_key(|r| i64::from(r.width) * i64::from(r.height))
            .expect("Modal microphone plate has a pointer-opaque ground");
        Rect {
            x: scene_rect.x / unit,
            y: scene_rect.y / unit,
            width: scene_rect.width / unit,
            height: scene_rect.height / unit,
        }
    };
    let drag_start = point(
        f64::from((plate_rect.x - 100).max(20)),
        f64::from((plate_rect.y - 80).max(20)),
    );
    session.move_pointer(drag_start);
    session.roundtrip(&mut client);
    let baseline_modal = session.render_output(OUTPUT);

    session.button(true);
    session.roundtrip(&mut client);
    let modal_press = client.last_press().expect("press serial for Modal drag");
    client.start_drag_with_icon_rgba(
        &mut session,
        window,
        modal_press,
        b"modal-drag",
        (300, 220),
        &icon_color.repeat(300 * 220),
    );
    let modal_drag_at = point(
        f64::from((plate_rect.x - 60).max(10)),
        f64::from((plate_rect.y - 40).max(10)),
    );
    session.move_pointer(modal_drag_at);
    session.roundtrip(&mut client);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Modal
    );
    let with_drag_modal = session.render_output(OUTPUT);
    for y in plate_rect.y..plate_rect.bottom() {
        for x in plate_rect.x..plate_rect.right() {
            assert_eq!(
                with_drag_modal.pixel(x as u32, y as u32),
                baseline_modal.pixel(x as u32, y as u32),
                "Modal microphone plate pixel ({x}, {y}) changed under drag icon"
            );
        }
    }
    // Beside the plate, the drag icon's own color is drawn.
    let beside_x = (plate_rect.x - 20).max(10) as u32;
    let beside_y = (plate_rect.y + 10).min(580) as u32;
    assert_eq!(
        with_drag_modal.pixel(beside_x, beside_y),
        icon_color,
        "drag icon must still draw beside the Modal plate"
    );
    let placements_modal = session
        .daemon_frame(&mut daemon)
        .expect("daemon plans Modal frame with drag icon");
    let drag_modal = placements_modal
        .iter()
        .find(|p| p.layer == CompositedSurfaceLayer::DragIcon)
        .expect("drag icon placement present on Modal");
    assert!(
        !drag_modal.above_shell,
        "drag icon placement must have above_shell=false on Modal"
    );
    session.button(false);
    session.roundtrip(&mut client);
    daemon.shutdown();
}

impl HeadlessSession {
    /// Offers programs `XRGB8888` GPU buffers in `layouts`, and tells them
    /// every one they make was imported: nothing here reads their pixels.
    fn offer_dmabuf_layouts(&mut self, layouts: &[u64]) {
        let formats: Vec<_> = layouts
            .iter()
            .map(|&modifier| Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::from(modifier),
            })
            .collect();
        let offer = DmabufOffer::new(libc::makedev(226, 128), formats.iter().copied())
            .expect("an offer of some layout");
        self.runtime.wayland.imports_every_dmabuf = true;
        self.runtime.reconcile_dmabuf_offer(
            Some((libc::makedev(226, 0), offer, formats)),
            |_, _, _| {},
            |_| {},
        );
    }
}

impl Probe {
    /// Shows a GPU buffer of `window`'s size in `layout`: plain memory stands
    /// in for the GPU's.
    fn draw_dmabuf(&mut self, session: &mut HeadlessSession, window: usize, layout: u64) {
        if !self.advertises("zwp_linux_dmabuf_v1") {
            self.refresh_globals_without_the_generation(session);
        }
        let (width, height) = self.buffer_size(window);
        let dmabuf: zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
            self.bind_global("zwp_linux_dmabuf_v1", 4);
        let handle = self.handle();
        let memory = tempfile::tempfile().expect("a buffer's memory");
        let stride = u32::try_from(width * 4).expect("a stride");
        memory
            .set_len(u64::from(stride) * u64::try_from(height).expect("a height"))
            .expect("size a buffer's memory");
        let params = dmabuf.create_params(&handle, ());
        params.add(
            memory.as_fd(),
            0,
            0,
            stride,
            (layout >> 32) as u32,
            layout as u32,
        );
        let buffer = params.create_immed(
            width,
            height,
            Fourcc::Xrgb8888 as u32,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &handle,
            (),
        );
        let surface = self.window_surface(window);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        session.roundtrip(self);
        session.settle();
    }
}
