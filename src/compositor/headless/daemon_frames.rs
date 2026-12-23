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
use crate::compositor::hardware_outputs::{
    daemon_frame_has_uncarried_shell_art, daemon_precheck_carries_window_chrome,
    drawn_only_by_broker, window_drawn_only_by_broker_for_daemon,
};
use crate::compositor::rendering::daemon_host::{
    tests::{mock_daemon_importing, mock_daemon_importing_minor},
    RenderDaemonHost,
};
use crate::performance::BrokerFrameReason;
use seeddesk_core::renderer_protocol::{
    CompositedSurfacePlacement, DrmFormatModifier, SurfaceDeformLattice, SurfaceWindowEffectShader,
    RENDERER_COMBINED_SURFACE_EFFECTS_MINOR, RENDERER_SURFACE_EFFECTS_MINOR,
};
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use std::sync::atomic::Ordering;

#[path = "../hardware/hardware_profile_session_tests.rs"]
mod hardware_profile_session_tests;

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

    fn daemon_frame_with_lattices(
        &mut self,
        daemon: &mut RenderDaemonHost,
    ) -> std::result::Result<(Vec<CompositedSurfacePlacement>, Vec<SurfaceDeformLattice>), BrokerDraw>
    {
        let output = self.layout()[0];
        self.runtime
            .plan_headless_daemon_frame_with_lattices(daemon, output)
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

/// A window carrying a pleated deformation lattice routes directly through the
/// daemon frame plan with `CompositedSurfacePlacement::deform` referencing the
/// client surface rather than bouncing to `BrokerFrameReason::WindowDeform`,
/// while still falling back cleanly on an older daemon minor.
#[test]
fn a_pleated_deformed_window_routes_to_daemon_and_falls_back_on_older_daemon() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{Deformation, DeformationFrame, GpuScene, WindowVisualTransform};
    use crate::generation_primitives::builders;

    let mut session = HeadlessSession::start_single("Virtual-1", 1280, 800);
    let (mut client, window) = session.open_window("Pleated client", (400, 300));
    let root = client.window_surface(window);
    let child = client.create_surface();
    let role = client.subsurface(&child, &root);
    role.set_desync();
    let tint: [u8; 4] = [40, 120, 200, 255]; // theme-ratchet: content
    client.paint_whole_surface(&child, (80, 60), &tint.repeat(80 * 60));
    session.roundtrip(&mut client);
    session.settle();

    let id = session.window_id("Pleated client");
    let content = session.client_rectangle(id);
    let unit = SCENE_UNITS_PER_PIXEL;
    let row_offsets = [
        [0, -10 * unit],
        [0, 12 * unit],
        [0, -10 * unit],
        [0, 12 * unit],
        [0, -10 * unit],
    ];
    let row_shade = [450_i16, -450, 450, -450, 450];
    let deform = Deformation {
        lattice: [5, 2],
        frame: [content.x, content.y, content.width, content.height].map(|v| v * unit),
        smooth: false,
        keeps_input: false,
        step_micros: 40_000,
        frames: vec![DeformationFrame {
            offsets: row_offsets.repeat(2),
            shade: row_shade.repeat(2),
        }],
    };
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                deform: Some(deform),
                ..builders::window_transform(id)
            }],
            ..GpuScene::default()
        })
        .expect("adopt pleated deformation scene");

    let (mut daemon, _) = mock_daemon_importing(vec![layout(TILED)]);
    let (placements, lattices) = session
        .daemon_frame_with_lattices(&mut daemon)
        .expect("deformed window routes directly through daemon");
    assert_eq!(
        lattices.len(),
        1,
        "window and subsurface must share one deduplicated per-frame SurfaceDeformLattice"
    );
    let bent_count = placements.iter().filter(|p| p.deform.is_some()).count();
    assert_eq!(
        bent_count, 2,
        "both root and subsurface carry SurfaceDeform"
    );
    let placed = session
        .placement_of(id, &placements)
        .expect("deformed client surface present in daemon frame");
    assert!(placed.effect.is_none());
    let wire_deform = placed
        .deform
        .as_ref()
        .expect("placement carries SurfaceDeform");
    assert_eq!(wire_deform.lattice_index, 0);
    let lattice = &lattices[usize::from(wire_deform.lattice_index)];
    assert_eq!(lattice.lattice, [5, 2]);
    assert!(!lattice.smooth);
    assert_eq!(lattice.offsets.len(), 10);
    assert_eq!(lattice.shade.len(), 10);
    assert!((lattice.offsets[0][1] + 10.0).abs() < 1e-3);
    assert!((lattice.offsets[1][1] - 12.0).abs() < 1e-3);
    assert!((lattice.shade[0] - 0.45).abs() < 1e-3);
    assert!((lattice.shade[1] + 0.45).abs() < 1e-3);
    drop(role);
    daemon.shutdown();

    let (mut older, _) =
        mock_daemon_importing_minor(vec![layout(TILED)], RENDERER_SURFACE_EFFECTS_MINOR - 1);
    let refused = session
        .daemon_frame(&mut older)
        .expect_err("older daemon without surface effects falls back to broker");
    assert_eq!(refused.reason, BrokerFrameReason::WindowDeform);
    older.shutdown();
}

/// A window drawn through a theme WGSL shader or native morph crop routes directly through the
/// daemon frame plan, while subsurfaces, popups, and older daemons fall back cleanly to
/// `BrokerFrameReason::WindowEffect`.
#[test]
fn a_theme_window_effect_routes_to_daemon_while_unsupported_effects_fall_back() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{
        GpuScene, WindowEffect, WindowEffectMaterial, WindowMorphCrop, WindowVisualTransform,
    };
    use crate::generation_primitives::builders;

    let mut session = HeadlessSession::start_single("Virtual-1", 1280, 800);
    let (mut client, window) = session.open_window("Effected client", (400, 300));
    let id = session.window_id("Effected client");
    let content = session.client_rectangle(id);
    let unit = SCENE_UNITS_PER_PIXEL;
    let effect_frame = [content.x, content.y, content.width, content.height].map(|v| v * unit);
    let material = WindowEffectMaterial {
        shader: 0x5eb5_0000_0000_0042,
        uniforms: [1024; 16],
        margin: Some([0, 24 * unit, 0, 0]),
        reads_backdrop: false,
        quality_cost: 3,
    };
    let effect = WindowEffect {
        progress: 500,
        frame: effect_frame,
        time_ms: 120,
        material: Some(material.clone()),
        morph: None,
    };
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(effect.clone()),
                ..builders::window_transform(id)
            }],
            ..GpuScene::default()
        })
        .expect("adopt theme window effect scene");

    let (mut daemon, _) = mock_daemon_importing(vec![layout(TILED)]);
    let placements = session
        .daemon_frame(&mut daemon)
        .expect("theme window effect routes directly through daemon");
    let placed = session
        .placement_of(id, &placements)
        .expect("effected client surface present in daemon frame");
    assert!(placed.deform.is_none());
    let wire_effect = placed
        .effect
        .as_ref()
        .expect("placement carries SurfaceWindowEffect");
    assert_eq!(
        wire_effect.shader,
        SurfaceWindowEffectShader::Custom(0x5eb5_0000_0000_0042)
    );
    assert_eq!(wire_effect.uniforms, [1.0; 16]);
    assert_eq!(wire_effect.margin, [0.0, 24.0, 0.0, 0.0]);
    assert!((wire_effect.progress - 0.5).abs() < 1e-4);
    assert_eq!(wire_effect.time_ms, Some(120));
    assert_eq!(wire_effect.unscaled_size, None);

    // When the window scales alongside its effect (e.g. open/close animations),
    // the daemon placement must scale `bounds` while carrying unscaled logical dimensions
    // in `unscaled_size` so `window_size()` stays locked to the unscaled frame.
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                scale: [700, 700],
                pivot: [
                    (content.x + content.width / 2) * 1024,
                    (content.y + content.height / 2) * 1024,
                ],
                effect: Some(effect.clone()),
                ..builders::window_transform(id)
            }],
            ..GpuScene::default()
        })
        .expect("adopt scaled window effect scene");
    let scaled_placements = session
        .daemon_frame(&mut daemon)
        .expect("scaled window effect routes through daemon");
    let scaled_placed = session
        .placement_of(id, &scaled_placements)
        .expect("scaled effected surface present");
    assert!(
        (scaled_placed.bounds[2] - content.width as f32 * 0.7).abs() < 1.0
            && (scaled_placed.bounds[3] - content.height as f32 * 0.7).abs() < 1.0,
        "scaled placement bounds should be 0.7x content size, got {:?}",
        scaled_placed.bounds
    );
    let scaled_effect = scaled_placed
        .effect
        .as_ref()
        .expect("scaled placement carries effect");
    assert_eq!(
        scaled_effect.unscaled_size,
        Some([content.width as f32, content.height as f32]),
        "scaled WindowEffect must carry unscaled logical frame dimensions"
    );

    // Native morph-only effect routes directly to the daemon with zero shader pass, setting
    // `placement.clip` and `chrome.{clip, opacity}` (when the retained scene groups the window's
    // chrome).
    let grouped_retained = |chrome_windows: Vec<u64>| {
        Some(crate::desktop_protocol::RetainedScenePayload {
            scene_id: 1,
            revision: 1,
            is_full_reset: true,
            has_active_animations: false,
            delta_bytes: std::sync::Arc::from([1u8]),
            chrome_windows,
        })
    };
    let crop = WindowMorphCrop {
        reach: [512, 512],
        stagger: [0, 0],
    };
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(WindowEffect {
                    progress: 250, // holding
                    frame: effect_frame,
                    time_ms: 0,
                    material: None,
                    morph: Some(crop),
                }),
                ..builders::window_transform(id)
            }],
            retained_scene: grouped_retained(vec![id]),
            ..GpuScene::default()
        })
        .expect("adopt morph-only scene");
    let morph_placements = session
        .daemon_frame(&mut daemon)
        .expect("morph-only routes directly to daemon");
    let morph_placed = session
        .placement_of(id, &morph_placements)
        .expect("morph surface present");
    assert!(morph_placed.effect.is_none());
    assert_eq!(
        morph_placed.clip,
        Some([
            content.x as f32,
            content.y as f32,
            content.width as f32 * 0.5,
            content.height as f32 * 0.5,
        ])
    );
    let morph_chrome = morph_placed
        .chrome
        .expect("minor >= 22 daemon attaches morph chrome");
    assert_eq!(morph_chrome.clip, morph_placed.clip);
    assert_eq!(morph_chrome.opacity, Some(0.0));

    // Native morph + material routes BOTH clip/reach AND shader (with decoded `shown` progress
    // and differing outer/pre-redraw frame) to the daemon:
    // 1. Pre-redraw wider frame where morph_clip already covers `content` (e.g. 400px client inside
    //    600px frame at cur_reach.x = 0.75 -> 450px morph_clip) omits redundant `placement.clip`
    //    AND clears `morph_reach` to `None` so shaders keep 100% of the client surface visible.
    let wider_frame = [
        content.x * unit,
        (content.y - 32) * unit,
        (content.width + 200) * unit,
        (content.height + 132) * unit,
    ];
    let zero_margin_material = WindowEffectMaterial {
        margin: None,
        ..material.clone()
    };
    let containing_crop = WindowMorphCrop {
        reach: [512, 1024],
        stagger: [0, 0],
    };
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(WindowEffect {
                    progress: 750, // travelling, decoded shown = 0.5 -> cur_reach = [0.75, 1.0]
                    frame: wider_frame,
                    time_ms: 80,
                    material: Some(material.clone()),
                    morph: Some(containing_crop),
                }),
                ..builders::window_transform(id)
            }],
            retained_scene: grouped_retained(vec![id]),
            ..GpuScene::default()
        })
        .expect("adopt pre-redraw morph+material scene");
    let wide_placements = session
        .daemon_frame(&mut daemon)
        .expect("morph+material routes cleanly even when effect.frame != placed size");
    let wide_placed = session
        .placement_of(id, &wide_placements)
        .expect("morph+material surface present");
    assert_eq!(
        wide_placed.clip, None,
        "containing morph_clip must be omitted so effect margins are not cut off"
    );
    let wide_eff = wide_placed.effect.as_ref().expect("material present");
    assert!((wide_eff.progress - 0.5).abs() < 1e-4);
    assert_eq!(
        wide_eff.morph_reach, None,
        "morph_clip covering full client bounds must not crop client surface in shader"
    );
    let wide_chrome = wide_placed.chrome.expect("morph+material chrome present");
    assert!(wide_chrome.clip.is_some());
    assert_eq!(wide_chrome.opacity, None);

    // 2. Active morph crop with zero-margin material keeps `placement.clip` strictly cropped.
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(WindowEffect {
                    progress: 500, // travelling start, shown = 0.0 -> cur_reach = [0.5, 0.5]
                    frame: effect_frame,
                    time_ms: 80,
                    material: Some(zero_margin_material),
                    morph: Some(crop),
                }),
                ..builders::window_transform(id)
            }],
            ..GpuScene::default()
        })
        .expect("adopt zero-margin morph+material scene");
    let strict_placements = session
        .daemon_frame(&mut daemon)
        .expect("zero-margin morph+material routes cleanly");
    let strict_placed = session
        .placement_of(id, &strict_placements)
        .expect("zero-margin morph surface present");
    let strict_clip = [
        content.x as f32,
        content.y as f32,
        content.width as f32 * 0.5,
        content.height as f32 * 0.5,
    ];
    assert_eq!(strict_placed.clip, Some(strict_clip));
    assert_eq!(
        strict_placed.effect.as_ref().unwrap().morph_reach,
        Some([0.5, 0.5])
    );

    // 3. Active morph crop with non-zero margin expands `placement.clip` outward by the scaled
    //    pass margin so morph overlays (cushion/brackets/clasps) are not sliced off.
    let margined_material = WindowEffectMaterial {
        margin: Some([12 * unit, 24 * unit, 16 * unit, 8 * unit]),
        ..material
    };
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(WindowEffect {
                    progress: 500, // shown = 0.0 -> cur_reach = [0.5, 0.5]
                    frame: effect_frame,
                    time_ms: 80,
                    material: Some(margined_material.clone()),
                    morph: Some(crop),
                }),
                ..builders::window_transform(id)
            }],
            retained_scene: grouped_retained(vec![id]),
            ..GpuScene::default()
        })
        .expect("adopt margined morph+material scene");
    let margined_placements = session
        .daemon_frame(&mut daemon)
        .expect("margined morph+material routes cleanly");
    let margined_placed = session
        .placement_of(id, &margined_placements)
        .expect("margined morph surface present");
    assert_eq!(
        margined_placed.clip,
        Some([
            strict_clip[0] - 12.0,
            strict_clip[1] - 24.0,
            strict_clip[2] + 28.0,
            strict_clip[3] + 32.0,
        ])
    );
    assert_eq!(
        margined_placed.effect.as_ref().unwrap().morph_reach,
        Some([0.5, 0.5])
    );
    let margined_chrome = margined_placed
        .chrome
        .expect("margined morph chrome present");
    assert_eq!(margined_chrome.clip, Some(strict_clip));

    // 4. SSD window with a 32px titlebar projects `morph_reach.y` into client-surface coordinates
    //    `((h + 32) * cur_reach_y - 32) / h` so the shader crop line matches `chrome.clip` to the
    //    subpixel, and clamps `morph_reach.y` to `0.0` while `morph_clip` stays inside the titlebar.
    let ssd_frame = [
        content.x * unit,
        (content.y - 32) * unit,
        content.width * unit,
        (content.height + 32) * unit,
    ];
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(WindowEffect {
                    progress: 500, // shown = 0.0 -> cur_reach = [0.5, 0.5]
                    frame: ssd_frame,
                    time_ms: 80,
                    material: Some(margined_material.clone()),
                    morph: Some(crop),
                }),
                ..builders::window_transform(id)
            }],
            retained_scene: grouped_retained(vec![id]),
            ..GpuScene::default()
        })
        .expect("adopt SSD partial morph+material scene");
    let ssd_placements = session
        .daemon_frame(&mut daemon)
        .expect("SSD partial morph+material routes cleanly");
    let ssd_placed = session
        .placement_of(id, &ssd_placements)
        .expect("SSD partial morph surface present");
    let [ssd_rx, ssd_ry] = ssd_placed
        .effect
        .as_ref()
        .and_then(|eff| eff.morph_reach)
        .expect("SSD partial morph_reach present");
    let expected_ssd_ry = ((content.height as f32 + 32.0) * 0.5 - 32.0) / content.height as f32;
    assert!((ssd_rx - 0.5).abs() < 1e-5);
    assert!(
        (ssd_ry - expected_ssd_ry).abs() < 1e-5,
        "SSD morph_reach.y must subtract the 32px titlebar: expected {expected_ssd_ry}, got {ssd_ry}"
    );
    let ssd_chrome_clip = ssd_placed
        .chrome
        .and_then(|c| c.clip)
        .expect("SSD morph chrome clip present");
    assert!(
        ((ssd_placed.bounds[1] + ssd_placed.bounds[3] * ssd_ry)
            - (ssd_chrome_clip[1] + ssd_chrome_clip[3]))
            .abs()
            < 1e-4,
        "surface_reach.y must agree with chrome.clip bottom to subpixel precision"
    );

    let titlebar_reach_y = ((16 * unit) / (content.height + 32)).clamp(1, unit);
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(WindowEffect {
                    progress: 250, // holding inside titlebar (height <= 16px < 32px)
                    frame: ssd_frame,
                    time_ms: 80,
                    material: Some(margined_material),
                    morph: Some(WindowMorphCrop {
                        reach: [unit, titlebar_reach_y],
                        stagger: [0, 0],
                    }),
                }),
                ..builders::window_transform(id)
            }],
            retained_scene: grouped_retained(vec![id]),
            ..GpuScene::default()
        })
        .expect("adopt titlebar-only SSD morph+material scene");
    let tb_placements = session
        .daemon_frame(&mut daemon)
        .expect("titlebar-only SSD morph+material routes cleanly");
    let tb_placed = session
        .placement_of(id, &tb_placements)
        .expect("titlebar-only SSD morph surface present");
    assert_eq!(
        tb_placed.effect.as_ref().unwrap().morph_reach,
        Some([1.0, 0.0]),
        "morph_clip ending above client bounds.y must clamp morph_reach.y to 0.0"
    );

    // Restore unscaled effect scene for the remaining checks.
    session
        .adopt_gpu_scene(GpuScene {
            windows: vec![WindowVisualTransform {
                effect: Some(effect),
                ..builders::window_transform(id)
            }],
            ..GpuScene::default()
        })
        .expect("restore unscaled window effect scene");

    // A same-sized subsurface matching the window's effect frame must fall back to
    // BrokerFrameReason::WindowEffect rather than duplicating the overlay on both surfaces (M4).
    let root = client.window_surface(window);
    let same_sized_child = client.create_surface();
    let role = client.subsurface(&same_sized_child, &root);
    role.set_desync();
    let fill: [u8; 4] = [30, 180, 90, 255]; // theme-ratchet: content
    client.paint_whole_surface(
        &same_sized_child,
        (content.width, content.height),
        &fill.repeat((content.width * content.height) as usize),
    );
    session.roundtrip(&mut client);
    session.settle();
    let refused_dup = session
        .daemon_frame(&mut daemon)
        .expect_err("same-sized subsurface must fall back instead of duplicating window effect");
    assert_eq!(refused_dup.reason, BrokerFrameReason::WindowEffect);
    same_sized_child.attach(None, 0, 0);
    same_sized_child.commit();
    session.roundtrip(&mut client);
    session.settle();
    drop(role);

    // Older daemon minor falls back to WindowEffect for shader materials.
    let (mut older, _) =
        mock_daemon_importing_minor(vec![layout(TILED)], RENDERER_SURFACE_EFFECTS_MINOR - 1);
    let refused_old = session
        .daemon_frame(&mut older)
        .expect_err("older daemon falls back for window effects");
    assert_eq!(refused_old.reason, BrokerFrameReason::WindowEffect);
    older.shutdown();
    daemon.shutdown();
}

/// A window bent and drawn through its theme's shader at once goes to a daemon that draws both on
/// one surface, with both fields, and stays with the broker for one that would refuse them.
/// What one placement cannot say stays with the broker as well: a subsurface or a popup, and a
/// bend that exceeds daemon limits.
#[test]
fn a_bent_window_with_a_theme_effect_routes_both_to_a_daemon_that_combines_them() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{
        Deformation, DeformationFrame, GpuScene, WindowEffect, WindowEffectMaterial,
        WindowVisualTransform,
    };
    use crate::generation_primitives::builders;

    let mut session = HeadlessSession::start_single("Virtual-1", 1280, 800);
    let (mut client, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Combined", (400, 300));
    let id = session.window_id("Combined");
    let content = session.client_rectangle(id);
    let unit = SCENE_UNITS_PER_PIXEL;
    let frame = [content.x, content.y, content.width, content.height].map(|v| v * unit);
    let combined = WindowVisualTransform {
        effect: Some(WindowEffect {
            progress: 500,
            frame,
            time_ms: 120,
            material: Some(WindowEffectMaterial {
                shader: 0x5eb5_0000_0000_0042,
                uniforms: [1024; 16],
                margin: Some([0, 24 * unit, 0, 0]),
                reads_backdrop: false,
                quality_cost: 3,
            }),
            morph: None,
        }),
        deform: Some(Deformation {
            lattice: [2, 2],
            frame,
            smooth: false,
            keeps_input: false,
            step_micros: 40_000,
            frames: vec![DeformationFrame {
                offsets: vec![[0, 0], [0, 0], [30 * unit, 0], [30 * unit, 0]],
                shade: Vec::new(),
            }],
        }),
        ..builders::window_transform(id)
    };
    let show = |session: &mut HeadlessSession, visual: &WindowVisualTransform| {
        session
            .adopt_gpu_scene(GpuScene {
                windows: vec![visual.clone()],
                ..GpuScene::default()
            })
            .expect("adopt a bent and effected window");
    };
    // What the broker decides of the window before it plans the frame, for a daemon of each kind.
    let decided = |session: &HeadlessSession, combines: bool| {
        let output = session.layout()[0];
        session
            .runtime
            .wayland
            .window_snapshots()
            .iter()
            .find_map(|window| {
                window_drawn_only_by_broker_for_daemon(window, output, true, combines)
            })
    };
    let (mut daemon, _) = mock_daemon_importing(vec![layout(TILED)]);
    let (mut older, _) = mock_daemon_importing_minor(
        vec![layout(TILED)],
        RENDERER_COMBINED_SURFACE_EFFECTS_MINOR - 1,
    );

    show(&mut session, &combined);
    assert_eq!(decided(&session, true), None);
    let (placements, lattices) = session
        .daemon_frame_with_lattices(&mut daemon)
        .expect("a bent window with an effect routes to the daemon");
    let placed = session.placement_of(id, &placements).expect("its surface");
    let bend = placed.deform.as_ref().expect("the bend");
    let effect = placed.effect.as_ref().expect("the effect");
    assert_eq!(lattices.len(), 1);
    assert_eq!(
        lattices[usize::from(bend.lattice_index)].offsets[2],
        [30.0, 0.0]
    );
    assert_eq!(
        effect.shader,
        SurfaceWindowEffectShader::Custom(0x5eb5_0000_0000_0042)
    );
    assert_eq!(effect.margin, [0.0, 24.0, 0.0, 0.0]);
    assert_eq!(effect.unscaled_size, None);
    assert_eq!(bend.unbent_bounds, placed.bounds);
    // The plan is a message the daemon reads.
    seeddesk_core::renderer_protocol::RendererMessage::SetFrameSurfaces {
        output_id: 1,
        plane: seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
        shell_above_clients: false,
        surfaces: placements,
        deform_lattices: lattices,
    }
    .validate()
    .expect("both fields on one placement are valid");

    assert_eq!(
        decided(&session, false),
        Some(BrokerFrameReason::WindowEffect)
    );
    let refused = session
        .daemon_frame(&mut older)
        .expect_err("an older daemon would refuse the pair");
    assert_eq!(refused.reason, BrokerFrameReason::WindowEffect);

    // Scaled on its way, the effect is still measured in the unscaled window, and the bend is
    // told the unscaled surface and the scale that follows it.
    show(
        &mut session,
        &WindowVisualTransform {
            scale: [500, 500],
            pivot: [content.x * unit, content.y * unit],
            ..combined.clone()
        },
    );
    let placements = session
        .daemon_frame(&mut daemon)
        .expect("scaled, bent and effected at once");
    let placed = session.placement_of(id, &placements).expect("its surface");
    let bend = placed.deform.as_ref().expect("the bend");
    let size = [content.width as f32, content.height as f32];
    assert_eq!(placed.bounds[2..], size.map(|side| side * 0.5));
    assert_eq!(placed.effect.as_ref().unwrap().unscaled_size, Some(size));
    assert_eq!(bend.unbent_bounds[2..], size);
    assert_eq!(bend.scale, [0.5, 0.5]);

    // An out-of-range bend still falls back cleanly to WindowDeform.
    let mut unbendable = combined.clone();
    unbendable.deform.as_mut().unwrap().frames[0].offsets[2] = [9000 * unit, 0];
    show(&mut session, &unbendable);
    let refused = session.daemon_frame(&mut daemon).expect_err("not whole");
    assert_eq!(refused.reason, BrokerFrameReason::WindowDeform);

    // A visible subsurface prevents a single-surface daemon WindowEffect, so the frame falls back.
    show(&mut session, &combined);
    let child = client.create_surface();
    let role = client.subsurface(&child, &client.window_surface(window));
    role.set_desync();
    let ink: [u8; 4] = [40, 120, 200, 255]; // theme-ratchet: content
    client.paint_whole_surface(&child, (80, 60), &ink.repeat(80 * 60));
    session.roundtrip(&mut client);
    let refused = session
        .daemon_frame(&mut daemon)
        .expect_err("a subsurface takes the effect as well");
    assert_eq!(refused.reason, BrokerFrameReason::WindowEffect);
    child.attach(None, 0, 0);
    child.commit();
    session.roundtrip(&mut client);
    assert!(session.daemon_frame(&mut daemon).is_ok());

    // And over a popup, whether the window is bent or not. A bend alone reaches both.
    let anchor = Rect {
        x: 20,
        y: 20,
        width: 60,
        height: 20,
    };
    let popup = client.create_popup(&mut session, window, anchor, (80, 60));
    client.draw_popup_rgba(&mut session, popup, &ink.repeat(80 * 60));
    for deform in [combined.deform.clone(), None] {
        show(
            &mut session,
            &WindowVisualTransform {
                deform,
                ..combined.clone()
            },
        );
        let refused = session
            .daemon_frame(&mut daemon)
            .expect_err("a popup takes the effect as well");
        assert_eq!(refused.reason, BrokerFrameReason::WindowEffect);
    }
    show(
        &mut session,
        &WindowVisualTransform {
            effect: None,
            ..combined.clone()
        },
    );
    let placements = session
        .daemon_frame(&mut daemon)
        .expect("a bent window and its popup");
    assert_eq!(placements.iter().filter(|p| p.deform.is_some()).count(), 2);
    client.close_popup(&mut session, popup);

    // A window showing something the person decides is drawn plain, neither bent nor effected.
    let card = client.host_card(window);
    card.set_shown(1);
    client.draw(&mut session, window);
    show(&mut session, &combined);
    let (placements, lattices) = session
        .daemon_frame_with_lattices(&mut daemon)
        .expect("a card's window routes plain");
    let placed = session.placement_of(id, &placements).expect("its surface");
    assert!(placed.shows_host_card);
    assert!(placed.deform.is_none() && placed.effect.is_none() && lattices.is_empty());
    drop(role);
    older.shutdown();
    daemon.shutdown();
}

/// A non-world daemon (`!runs_world()`, protocol minor >= `RENDERER_WINDOW_CHROME_MINOR`) carries
/// an SSD window's moving title bar alongside its `effect_material` shader instead of kicking the
/// frame to the broker with `BrokerFrameReason::ShellArtPresented`.
#[test]
fn a_non_world_daemon_carries_ssd_chrome_and_renders_window_effect_material() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{
        GpuScene, PresentationSample, PresentationTrack, ScenePresentation, WindowEffect,
        WindowEffectMaterial, WindowFrame, WindowVisualTransform,
    };
    use crate::generation_primitives::builders;

    let mut session = HeadlessSession::start_single("Virtual-1", 1280, 800);
    let (_client, _window) = session.open_window_as(
        ProbeIdentity::new("settings", 1),
        "NonWorldSsdEffect",
        (400, 300),
    );
    let id = session.window_id("NonWorldSsdEffect");
    let index = session
        .runtime
        .wayland
        .windows
        .iter()
        .position(|window| window.id == id)
        .expect("window tracked");
    let outer = session.runtime.wayland.windows[index].rectangle;
    let unit = SCENE_UNITS_PER_PIXEL;
    let effect_frame = [outer.x, outer.y, outer.width, outer.height].map(|v| v * unit);
    let shader_id = 0x5eb5_0000_0000_0077;
    let sample = PresentationSample {
        opacity: 600,
        scale: [950, 950],
        translation: [0, 12 * unit],
        progress: 400,
    };
    let track = PresentationTrack {
        id: 77,
        step_micros: 20_000,
        samples: vec![sample, sample],
    };
    let chrome_run = ScenePresentation {
        solid_elements: [0, 1],
        opacity: 600,
        scale: [950, 950],
        pivot: [outer.x * unit, outer.y * unit],
        translation: [0, 12 * unit],
        effect: None,
        track: Some(track.clone()),
        deform: None,
    };
    let window_visual = WindowVisualTransform {
        opacity: 600,
        scale: [950, 950],
        pivot: [outer.x * unit, outer.y * unit],
        translation: [0, 12 * unit],
        effect: Some(WindowEffect {
            progress: 400,
            frame: effect_frame,
            time_ms: 80,
            material: Some(WindowEffectMaterial {
                shader: shader_id,
                uniforms: [512; 16],
                margin: Some([12 * unit, 24 * unit, 12 * unit, 0]),
                reads_backdrop: false,
                quality_cost: 4,
            }),
            morph: None,
        }),
        track: Some(track),
        ..builders::window_transform(id)
    };
    let retained = |chrome_windows: Vec<u64>| crate::desktop_protocol::RetainedScenePayload {
        scene_id: 1,
        revision: 1,
        is_full_reset: true,
        has_active_animations: false,
        delta_bytes: std::sync::Arc::from([1u8]),
        chrome_windows,
    };

    // 1. Non-world theme whose retained scene groups this SSD window (`chrome_windows = [id]`):
    //    both `drawn_only_by_broker` and `daemon_frame_has_uncarried_shell_art` accept the frame,
    //    carrying chrome on the daemon and rendering `SurfaceWindowEffect`.
    session
        .adopt_gpu_scene(GpuScene {
            scene_presentations: vec![chrome_run.clone()],
            windows: vec![window_visual.clone()],
            retained_scene: Some(retained(vec![id])),
            ..GpuScene::default()
        })
        .expect("adopt grouped non-world SSD window with chrome run and effect_material");
    session.runtime.wayland.windows[index].presentation.frame = WindowFrame::top(32);

    let (mut daemon, _) = mock_daemon_importing(vec![layout(TILED)]);
    assert!(
        !daemon.runs_world(),
        "test requires a non-world daemon (e.g. Afterglow/Cyanotype/pure-WGSL theme)"
    );
    assert!(
        daemon.moves_window_chrome(),
        "non-world daemon at minor >= 19 must still carry moving window chrome"
    );

    let now = crate::clock::behaviour();
    let precheck = |session: &HeadlessSession, daemon: &RenderDaemonHost| {
        let gpu_scene = &session.runtime.wayland.desktop_appearance.gpu_scene;
        let retained_scene = gpu_scene.retained_scene.as_ref();
        drawn_only_by_broker(
            &[],
            &[],
            true,
            gpu_scene,
            &session.runtime.wayland.presentation_tracks,
            now,
            None,
            &|window, morph| {
                daemon_precheck_carries_window_chrome(
                    retained_scene,
                    daemon.moves_window_chrome(),
                    daemon.clips_window_chrome(),
                    window,
                    morph,
                )
            },
        )
    };
    assert_eq!(
        precheck(&session, &daemon),
        None,
        "grouped SSD window on a non-world daemon must not trigger ShellArtPresented in pre-check"
    );

    let placements = session
        .daemon_frame(&mut daemon)
        .expect("non-world SSD window with effect_material routes to daemon");
    let placed = session
        .placement_of(id, &placements)
        .expect("window placed");
    let chrome = placed
        .chrome
        .expect("non-world daemon receives SSD chrome placement when grouped");
    assert_eq!(chrome.window, id);
    assert_eq!(
        chrome.frame,
        [outer.x, outer.y, outer.width, outer.height].map(|v| v as f32)
    );
    assert_eq!(chrome.scale, [0.95, 0.95]);
    assert_eq!(chrome.translation, [0.0, 12.0]);
    let effect = placed
        .effect
        .as_ref()
        .expect("non-world SSD window preserves SurfaceWindowEffect");
    assert_eq!(effect.shader, SurfaceWindowEffectShader::Custom(shader_id));
    // The title bar is the window's as much as its surface is: the effect is measured over the
    // whole window where it is shown, the chrome's frame, and the daemon composites the two.
    let shown = chrome.shown(chrome.frame);
    let frame = effect
        .frame
        .expect("an effect on a window with a SeedDesk title bar is measured over it");
    assert!(
        frame
            .iter()
            .zip(shown)
            .all(|(frame, shown)| (frame - shown).abs() < 1e-3),
        "the effect's frame {frame:?} is the chrome's {shown:?}"
    );
    assert!(
        frame[1] < placed.bounds[1],
        "the frame reaches over the title bar above the surface"
    );
    assert_eq!(
        effect.unscaled_size,
        Some([outer.width as f32, outer.height as f32]),
        "the shader measures the whole window unscaled"
    );
    // A daemon from before whole-window effects is told the surface alone, as before.
    let (mut older, _) = mock_daemon_importing_minor(
        vec![layout(TILED)],
        seeddesk_core::renderer_protocol::RENDERER_WHOLE_WINDOW_EFFECT_MINOR - 1,
    );
    assert!(!older.effects_whole_windows());
    let older_placements = session
        .daemon_frame(&mut older)
        .expect("an older daemon still draws the window and its effect");
    let older_placed = session
        .placement_of(id, &older_placements)
        .expect("window placed");
    assert!(older_placed.chrome.is_some());
    let older_effect = older_placed.effect.as_ref().expect("its effect");
    assert_eq!(older_effect.frame, None);
    assert_ne!(
        older_effect.unscaled_size,
        Some([outer.width as f32, outer.height as f32]),
        "an older daemon measures the surface"
    );
    older.shutdown();
    assert!(
        !daemon_frame_has_uncarried_shell_art(
            &session.runtime.wayland.presentation_tracks,
            &session.runtime.wayland.desktop_appearance.gpu_scene,
            now,
            None,
            &placements,
            daemon.moves_window_chrome(),
            daemon.clips_window_chrome(),
        ),
        "carried SSD chrome on a non-world daemon must not trigger ShellArtPresented"
    );

    // 2. Ungrouped retained scene (e.g. Original + thrown window, or a motion theme while
    //    `has_credentials` omits `window_chrome_group`): `chrome_windows` is empty, so BOTH the
    //    pre-check and post-plan decision reject with `ShellArtPresented` and `placement.chrome`
    //    is omitted — preventing a detached title bar on the daemon.
    session
        .adopt_gpu_scene(GpuScene {
            scene_presentations: vec![chrome_run],
            windows: vec![WindowVisualTransform {
                effect: None,
                ..window_visual
            }],
            retained_scene: Some(retained(Vec::new())),
            ..GpuScene::default()
        })
        .expect("adopt ungrouped SSD window scene");
    session.runtime.wayland.windows[index].presentation.frame = WindowFrame::top(32);
    assert_eq!(
        precheck(&session, &daemon),
        Some(BrokerFrameReason::ShellArtPresented),
        "ungrouped scene must fall back to ShellArtPresented in pre-check"
    );
    let ungrouped_placements = session
        .daemon_frame(&mut daemon)
        .expect("plan succeeds without chrome");
    let ungrouped_placed = session
        .placement_of(id, &ungrouped_placements)
        .expect("window placed");
    assert_eq!(
        ungrouped_placed.chrome, None,
        "ungrouped window must not attach placement.chrome"
    );
    assert!(
        daemon_frame_has_uncarried_shell_art(
            &session.runtime.wayland.presentation_tracks,
            &session.runtime.wayland.desktop_appearance.gpu_scene,
            now,
            None,
            &ungrouped_placements,
            daemon.moves_window_chrome(),
            daemon.clips_window_chrome(),
        ),
        "ungrouped moving title bar must trigger ShellArtPresented in post-plan check"
    );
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
