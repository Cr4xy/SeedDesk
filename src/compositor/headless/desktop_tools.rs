//! Third-party desktop tools, spoken by real Wayland clients: the window
//! lists taskbars and time trackers read, the layer-shell panels bars,
//! launchers and `slurp` draw, and the screen copies `grim` and
//! `wf-recorder` make.
//!
//! None is offered to a connection no launch accounts for. A launch the
//! desktop started with `desktop_tools` uses them at once; any other is asked
//! about on the desktop's protected consent route and waits, its list empty,
//! its panel unconfigured and its copy unanswered, until the answer.
use super::probe::*;
use super::*;
use crate::desktop_protocol::{DesktopTool, ScenePlane};
use ::wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_shm};
use smithay_client_toolkit::reexports::protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use smithay_client_toolkit::reexports::protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use smithay_client_toolkit::reexports::protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use smithay_client_toolkit::reexports::protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use smithay_client_toolkit::reexports::protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};
use smithay_client_toolkit::reexports::protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};
use std::io::{Read, Seek};

const TOOL_GLOBALS: [&str; 6] = [
    "ext_foreign_toplevel_list_v1",
    "zwlr_foreign_toplevel_manager_v1",
    "zwlr_layer_shell_v1",
    "ext_output_image_capture_source_manager_v1",
    "ext_image_copy_capture_manager_v1",
    "zwlr_screencopy_manager_v1",
];

#[derive(Clone, Debug, Default)]
pub(super) struct ListedWindow {
    pub(super) title: String,
    pub(super) app_id: String,
    pub(super) identifier: String,
    pub(super) wlr_states: Vec<u32>,
    pub(super) done: bool,
    pub(super) closed: bool,
}

#[derive(Default)]
pub(super) struct ProbeDesktopTools {
    pub(super) ext_windows: Vec<(ExtForeignToplevelHandleV1, ListedWindow)>,
    pub(super) wlr_windows: Vec<(ZwlrForeignToplevelHandleV1, ListedWindow)>,
    pub(super) lists_finished: usize,
    pub(super) layer_configures: Vec<(u32, u32, u32)>,
    pub(super) layer_closed: bool,
    /// The buffer a screen copy asked for: format, width, height, stride.
    pub(super) copy_buffer: Option<(u32, u32, u32, u32)>,
    pub(super) copy_buffer_done: bool,
    pub(super) copies_ready: usize,
    pub(super) copies_failed: usize,
    pub(super) session_size: Option<(u32, u32)>,
    pub(super) session_formats: Vec<u32>,
    pub(super) session_done: bool,
    pub(super) session_stopped: bool,
}

fn listed_ext<'a>(
    state: &'a mut ProbeState,
    handle: &ExtForeignToplevelHandleV1,
) -> &'a mut ListedWindow {
    let windows = &mut state.desktop_tools.ext_windows;
    let index = match windows.iter().position(|(known, _)| known == handle) {
        Some(index) => index,
        None => {
            windows.push((handle.clone(), ListedWindow::default()));
            windows.len() - 1
        }
    };
    &mut windows[index].1
}

fn listed_wlr<'a>(
    state: &'a mut ProbeState,
    handle: &ZwlrForeignToplevelHandleV1,
) -> &'a mut ListedWindow {
    let windows = &mut state.desktop_tools.wlr_windows;
    let index = match windows.iter().position(|(known, _)| known == handle) {
        Some(index) => index,
        None => {
            windows.push((handle.clone(), ListedWindow::default()));
            windows.len() - 1
        }
    };
    &mut windows[index].1
}

impl Dispatch<ExtForeignToplevelListV1, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
                listed_ext(state, &toplevel);
            }
            ext_foreign_toplevel_list_v1::Event::Finished => {
                state.desktop_tools.lists_finished += 1;
            }
            _ => {}
        }
    }

    ::wayland_client::event_created_child!(ProbeState, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

probe_dispatch!(ExtForeignToplevelHandleV1, () => |state, handle, event, _| {
    let listed = listed_ext(state, handle);
    match event {
        ext_foreign_toplevel_handle_v1::Event::Title { title } => listed.title = title,
        ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => listed.app_id = app_id,
        ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
            listed.identifier = identifier;
        }
        ext_foreign_toplevel_handle_v1::Event::Done => listed.done = true,
        ext_foreign_toplevel_handle_v1::Event::Closed => listed.closed = true,
        _ => {}
    }
});

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
                listed_wlr(state, &toplevel);
            }
            zwlr_foreign_toplevel_manager_v1::Event::Finished => {
                state.desktop_tools.lists_finished += 1;
            }
            _ => {}
        }
    }

    ::wayland_client::event_created_child!(ProbeState, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

probe_dispatch!(ZwlrForeignToplevelHandleV1, () => |state, handle, event, _| {
    let listed = listed_wlr(state, handle);
    match event {
        zwlr_foreign_toplevel_handle_v1::Event::Title { title } => listed.title = title,
        zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => listed.app_id = app_id,
        zwlr_foreign_toplevel_handle_v1::Event::State { state } => {
            listed.wlr_states = state
                .as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| u32::from_ne_bytes(*bytes))
                .collect();
        }
        zwlr_foreign_toplevel_handle_v1::Event::Done => listed.done = true,
        zwlr_foreign_toplevel_handle_v1::Event::Closed => listed.closed = true,
        _ => {}
    }
});

::wayland_client::delegate_noop!(ProbeState: ignore ZwlrLayerShellV1);
::wayland_client::delegate_noop!(ProbeState: ignore ZwlrScreencopyManagerV1);

probe_dispatch!(ZwlrLayerSurfaceV1, () => |state, _, event, _| {
    match event {
        zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } => state
            .desktop_tools
            .layer_configures
            .push((serial, width, height)),
        zwlr_layer_surface_v1::Event::Closed => state.desktop_tools.layer_closed = true,
        _ => {}
    }
});

probe_dispatch!(ZwlrScreencopyFrameV1, () => |state, _, event, _| {
    let tools = &mut state.desktop_tools;
    match event {
        zwlr_screencopy_frame_v1::Event::Buffer {
            format,
            width,
            height,
            stride,
        } => {
            let format = match format {
                WEnum::Value(format) => format as u32,
                WEnum::Unknown(format) => format,
            };
            tools.copy_buffer = Some((format, width, height, stride));
        }
        zwlr_screencopy_frame_v1::Event::BufferDone => tools.copy_buffer_done = true,
        zwlr_screencopy_frame_v1::Event::Ready { .. } => tools.copies_ready += 1,
        zwlr_screencopy_frame_v1::Event::Failed => tools.copies_failed += 1,
        _ => {}
    }
});

::wayland_client::delegate_noop!(ProbeState: ignore ExtOutputImageCaptureSourceManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore ExtImageCaptureSourceV1);
::wayland_client::delegate_noop!(ProbeState: ignore ExtImageCopyCaptureManagerV1);

probe_dispatch!(ExtImageCopyCaptureSessionV1, () => |state, _, event, _| {
    let tools = &mut state.desktop_tools;
    match event {
        ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
            tools.session_size = Some((width, height));
        }
        ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
            tools.session_formats.push(match format {
                WEnum::Value(format) => format as u32,
                WEnum::Unknown(format) => format,
            });
        }
        ext_image_copy_capture_session_v1::Event::Done => tools.session_done = true,
        ext_image_copy_capture_session_v1::Event::Stopped => tools.session_stopped = true,
        _ => {}
    }
});

probe_dispatch!(ExtImageCopyCaptureFrameV1, () => |state, _, event, _| {
    match event {
        ext_image_copy_capture_frame_v1::Event::Ready => state.desktop_tools.copies_ready += 1,
        ext_image_copy_capture_frame_v1::Event::Failed { .. } => {
            state.desktop_tools.copies_failed += 1;
        }
        _ => {}
    }
});

fn asking(launch: u64) -> ProbeIdentity {
    ProbeIdentity {
        desktop_tools: false,
        ..ProbeIdentity::new("desktop-entry", launch)
    }
}

fn chosen(launch: u64) -> ProbeIdentity {
    ProbeIdentity {
        desktop_tools: true,
        ..ProbeIdentity::new("desktop-entry", launch)
    }
}

pub(super) fn ask_for_the_window_list(session: &mut HeadlessSession, launch: u64) -> (Probe, u64) {
    let mut tracker = session.connect_as(asking(launch));
    let _list: ExtForeignToplevelListV1 = tracker.bind_global("ext_foreign_toplevel_list_v1", 1);
    let question = only_question(session, &mut tracker, DesktopTool::WindowList);
    (tracker, question)
}

fn only_question(session: &mut HeadlessSession, probe: &mut Probe, tool: DesktopTool) -> u64 {
    session.roundtrip(probe);
    let requests = session.runtime.wayland.desktop_tools.state().requests;
    match requests.as_slice() {
        [request] if request.tool == tool => request.id,
        other => panic!("expected one {tool:?} question, found {other:?}"),
    }
}

#[test]
fn desktop_tools_are_offered_only_to_programs_the_desktop_started() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let stranger = session.connect();
    for global in TOOL_GLOBALS {
        assert!(
            !stranger.advertises(global),
            "{global} was offered to a connection no launch accounts for"
        );
    }
    let launched = session.connect_as(asking(2));
    for global in TOOL_GLOBALS {
        assert!(
            launched.advertises(global),
            "{global} was not offered to a launch"
        );
    }
}

/// A list bound by a launch that was not started with the tools stays empty
/// while the desktop asks — the question stands on the protected consent
/// route — and names every window once the answer allows it.
#[test]
fn a_window_list_waits_for_the_question_and_then_names_every_window() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (_notepad, _) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
    let mut tracker = session.connect_as(asking(2));
    let _list: ExtForeignToplevelListV1 = tracker.bind_global("ext_foreign_toplevel_list_v1", 1);
    let question = only_question(&mut session, &mut tracker, DesktopTool::WindowList);
    assert!(tracker.state.desktop_tools.ext_windows.is_empty());
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive,
        "the desktop did not put the question on its protected route"
    );
    session.runtime.wayland.answer_desktop_tool(question, true);
    session.roundtrip(&mut tracker);
    let windows = &tracker.state.desktop_tools.ext_windows;
    assert_eq!(windows.len(), 1, "{windows:?}");
    let listed = &windows[0].1;
    assert_eq!(listed.title, "Notepad");
    assert!(listed.done && !listed.closed && !listed.identifier.is_empty());
    assert!(session
        .runtime
        .wayland
        .desktop_tools
        .state()
        .requests
        .is_empty());
}

#[test]
fn a_refused_window_list_is_finished_and_not_asked_again() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let mut tracker = session.connect_as(asking(2));
    let _list: ExtForeignToplevelListV1 = tracker.bind_global("ext_foreign_toplevel_list_v1", 1);
    let question = only_question(&mut session, &mut tracker, DesktopTool::WindowList);
    session.runtime.wayland.answer_desktop_tool(question, false);
    session.roundtrip(&mut tracker);
    assert_eq!(tracker.state.desktop_tools.lists_finished, 1);
    let _again: ZwlrForeignToplevelManagerV1 =
        tracker.bind_global("zwlr_foreign_toplevel_manager_v1", 3);
    session.roundtrip(&mut tracker);
    assert_eq!(tracker.state.desktop_tools.lists_finished, 2);
    assert!(session
        .runtime
        .wayland
        .desktop_tools
        .state()
        .requests
        .is_empty());
}

#[test]
fn a_taskbar_sees_the_focused_window_and_asks_a_window_to_close() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let mut notepad = session.connect_as(ProbeIdentity::new("notepad", 1));
    let window = notepad.create_window(&mut session, "Notepad", (500, 400), None);
    let mut taskbar = session.connect_as(chosen(2));
    let _manager: ZwlrForeignToplevelManagerV1 =
        taskbar.bind_global("zwlr_foreign_toplevel_manager_v1", 3);
    session.roundtrip(&mut taskbar);
    assert!(session
        .runtime
        .wayland
        .desktop_tools
        .state()
        .requests
        .is_empty());
    let (handle, listed) = taskbar
        .state
        .desktop_tools
        .wlr_windows
        .first()
        .cloned()
        .expect("the taskbar was told about the window");
    assert_eq!(listed.title, "Notepad");
    assert!(
        listed
            .wlr_states
            .contains(&(zwlr_foreign_toplevel_handle_v1::State::Activated as u32)),
        "the focused window was not listed as activated: {listed:?}"
    );
    handle.close();
    session.roundtrip(&mut taskbar);
    session.roundtrip(&mut notepad);
    assert_eq!(notepad.state.windows[window].close_requests, 1);
}

#[test]
fn a_panel_waits_for_the_question_and_stands_where_the_desktop_puts_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let mut bar = session.connect_as(asking(2));
    let shell: ZwlrLayerShellV1 = bar.bind_global("zwlr_layer_shell_v1", 4);
    let surface = bar.create_surface();
    let layer = shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Top,
        "bar".into(),
        &bar.handle(),
        (),
    );
    layer.set_anchor(
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
    );
    layer.set_size(0, 30);
    layer.set_exclusive_zone(30);
    surface.commit();
    let question = only_question(&mut session, &mut bar, DesktopTool::Overlay);
    assert!(bar.state.desktop_tools.layer_configures.is_empty());
    session.runtime.wayland.answer_desktop_tool(question, true);
    session.roundtrip(&mut bar);
    let &(serial, width, height) = bar
        .state
        .desktop_tools
        .layer_configures
        .last()
        .expect("an allowed panel is configured");
    assert_eq!((width, height), (1280, 30));
    layer.ack_configure(serial);
    bar.attach_whole_surface(&surface, (1280, 30), &[40, 40, 200, 255].repeat(1280 * 30));
    surface.commit();
    session.roundtrip(&mut bar);
    let snapshot = session.runtime.wayland.desktop_snapshot();
    let panel = snapshot
        .layer_surfaces
        .first()
        .expect("the desktop is told about the panel");
    assert!(panel.mapped);
    assert_eq!(
        panel.placement,
        Some(Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 30,
        })
    );
    let mut notepad = session.connect_as(ProbeIdentity::new("notepad", 1));
    notepad.create_window(&mut session, "Notepad", (1280, 800), None);
    let id = session.window_id("Notepad");
    assert!(session.client_rectangle(id).y >= 30);
}

#[test]
fn a_refused_panel_is_closed() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let mut picker = session.connect_as(asking(2));
    let shell: ZwlrLayerShellV1 = picker.bind_global("zwlr_layer_shell_v1", 4);
    let surface = picker.create_surface();
    let layer = shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Overlay,
        "selection".into(),
        &picker.handle(),
        (),
    );
    layer.set_anchor(
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Bottom
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
    );
    layer.set_exclusive_zone(-1);
    surface.commit();
    let question = only_question(&mut session, &mut picker, DesktopTool::Overlay);
    session.runtime.wayland.answer_desktop_tool(question, false);
    session.roundtrip(&mut picker);
    assert!(picker.state.desktop_tools.layer_closed);
    assert!(picker.state.desktop_tools.layer_configures.is_empty());
}

/// Reads one pixel of a copied XRGB buffer as `[red, green, blue]`.
fn copied_pixel(file: &mut std::fs::File, width: u32, x: u32, y: u32) -> [u8; 3] {
    let mut pixel = [0u8; 4];
    file.seek(std::io::SeekFrom::Start(u64::from((y * width + x) * 4)))
        .expect("seek the copied buffer");
    file.read_exact(&mut pixel).expect("read the copied buffer");
    [pixel[2], pixel[1], pixel[0]]
}

#[test]
fn a_screen_copy_waits_for_the_question_and_writes_the_screen_into_the_program_s_buffer() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software("Virtual-1", 800, 600);
    let (mut painter, window) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Painted", (320, 240));
    painter.draw_solid(
        &mut session,
        window,
        [230, 20, 20, 255], // theme-ratchet: content
    );
    let painted = session.client_rectangle(session.window_id("Painted"));

    let mut grim = session.connect_as(asking(2));
    let manager: ZwlrScreencopyManagerV1 = grim.bind_global("zwlr_screencopy_manager_v1", 3);
    let output: wl_output::WlOutput = grim.bind_global("wl_output", 4);
    let frame = manager.capture_output(0, &output, &grim.handle(), ());
    let question = only_question(&mut session, &mut grim, DesktopTool::ScreenCopy);
    assert_eq!(grim.state.desktop_tools.copy_buffer, None);
    session.runtime.wayland.answer_desktop_tool(question, true);
    session.roundtrip(&mut grim);
    let (format, copy_width, copy_height, stride) = grim
        .state
        .desktop_tools
        .copy_buffer
        .expect("an allowed copy is told the buffer it needs");
    assert!(grim.state.desktop_tools.copy_buffer_done);
    assert_eq!(format, wl_shm::Format::Xrgb8888 as u32);
    assert_eq!((copy_width, copy_height, stride), (800, 600, 3200));
    let (buffer, mut file) = grim.blank_buffer((800, 600), wl_shm::Format::Xrgb8888);
    frame.copy(&buffer);
    session.roundtrip(&mut grim);
    assert_eq!(
        grim.state.desktop_tools.copies_ready, 0,
        "copied before a refresh"
    );
    session.render_output("Virtual-1");
    session.roundtrip(&mut grim);
    assert_eq!(grim.state.desktop_tools.copies_ready, 1);
    let centre = |rect: Rect| {
        (
            (rect.x + rect.width / 2) as u32,
            (rect.y + rect.height / 2) as u32,
        )
    };
    let (x, y) = centre(painted);
    assert_eq!(copied_pixel(&mut file, 800, x, y), [230, 20, 20]);

    let copiers = session.runtime.wayland.desktop_tools.state().copiers;
    let [copier] = copiers.as_slice() else {
        panic!("the program is not shown copying: {copiers:?}");
    };
    session.runtime.wayland.stop_screen_copy(copier.id);
    let again = manager.capture_output(0, &output, &grim.handle(), ());
    let asked_again = only_question(&mut session, &mut grim, DesktopTool::ScreenCopy);
    assert_ne!(
        asked_again, question,
        "Stop left the earlier answer standing"
    );
    assert_eq!(grim.state.desktop_tools.copies_failed, 0);
    session
        .runtime
        .wayland
        .answer_desktop_tool(asked_again, false);
    session.roundtrip(&mut grim);
    assert_eq!(grim.state.desktop_tools.copies_failed, 1);
    drop(again);
}

/// Stop revokes copying for the whole launch correlation (all connections, not just the stopped
/// one) until re-allowed, after which the existing connection may copy again.
#[test]
fn stopping_a_copier_stops_its_program_until_the_person_allows_it_again() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software("Virtual-1", 800, 600);
    let program = ProbeIdentity {
        launch_context: 41,
        ..chosen(2)
    };
    let mut first = session.connect_as(program.clone());
    let mut second = session.connect_as(program);
    let copy = |session: &mut HeadlessSession, probe: &mut Probe| {
        let manager: ZwlrScreencopyManagerV1 = probe.bind_global("zwlr_screencopy_manager_v1", 3);
        let output: wl_output::WlOutput = probe.bind_global("wl_output", 4);
        let frame = manager.capture_output(0, &output, &probe.handle(), ());
        session.roundtrip(probe);
        if probe.state.desktop_tools.copy_buffer.is_some() {
            let (buffer, _file) = probe.blank_buffer((800, 600), wl_shm::Format::Xrgb8888);
            frame.copy(&buffer);
            session.roundtrip(probe);
            session.render_output("Virtual-1");
            session.roundtrip(probe);
        }
        (manager, output, frame)
    };
    let _first_copy = copy(&mut session, &mut first);
    let _second_copy = copy(&mut session, &mut second);
    assert_eq!(first.state.desktop_tools.copies_ready, 1);
    assert_eq!(second.state.desktop_tools.copies_ready, 1);
    let copiers = session.runtime.wayland.desktop_tools.state().copiers;
    assert_eq!(copiers.len(), 2, "both connections are shown copying");
    assert!(copiers
        .iter()
        .all(|copier| copier.owner.launch_context == 41));

    session.runtime.wayland.stop_screen_copy(copiers[0].id);
    assert!(
        session
            .runtime
            .wayland
            .desktop_tools
            .state()
            .copiers
            .is_empty(),
        "Stop left another connection of the same program copying"
    );
    first.state.desktop_tools.copy_buffer = None;
    let (_, _, again) = copy(&mut session, &mut first);
    let question = only_question(&mut session, &mut first, DesktopTool::ScreenCopy);
    assert_eq!(
        first.state.desktop_tools.copy_buffer, None,
        "a stopped program copied again before the person allowed it"
    );
    session.runtime.wayland.answer_desktop_tool(question, true);
    session.roundtrip(&mut first);
    assert!(
        first.state.desktop_tools.copy_buffer.is_some(),
        "allowing the program again did not resume the copy it was waiting on"
    );
    drop(again);
}

#[test]
fn a_chosen_program_copies_a_display_through_the_newer_protocol_at_once() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software("Virtual-1", 800, 600);
    let (mut painter, window) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Painted", (320, 240));
    painter.draw_solid(
        &mut session,
        window,
        [20, 20, 230, 255], // theme-ratchet: content
    );
    let painted = session.client_rectangle(session.window_id("Painted"));

    let mut recorder = session.connect_as(chosen(2));
    let sources: ExtOutputImageCaptureSourceManagerV1 =
        recorder.bind_global("ext_output_image_capture_source_manager_v1", 1);
    let manager: ExtImageCopyCaptureManagerV1 =
        recorder.bind_global("ext_image_copy_capture_manager_v1", 1);
    let output: wl_output::WlOutput = recorder.bind_global("wl_output", 4);
    let source = sources.create_source(&output, &recorder.handle(), ());
    let copy = manager.create_session(
        &source,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &recorder.handle(),
        (),
    );
    session.roundtrip(&mut recorder);
    assert!(session
        .runtime
        .wayland
        .desktop_tools
        .state()
        .requests
        .is_empty());
    let tools = &recorder.state.desktop_tools;
    assert!(tools.session_done && !tools.session_stopped);
    assert_eq!(tools.session_size, Some((800, 600)));
    assert!(tools
        .session_formats
        .contains(&(wl_shm::Format::Xrgb8888 as u32)));
    let (buffer, mut file) = recorder.blank_buffer((800, 600), wl_shm::Format::Xrgb8888);
    let frame = copy.create_frame(&recorder.handle(), ());
    frame.attach_buffer(&buffer);
    frame.capture();
    session.roundtrip(&mut recorder);
    session.render_output("Virtual-1");
    session.roundtrip(&mut recorder);
    assert_eq!(recorder.state.desktop_tools.copies_ready, 1);
    let x = (painted.x + painted.width / 2) as u32;
    let y = (painted.y + painted.height / 2) as u32;
    assert_eq!(copied_pixel(&mut file, 800, x, y), [20, 20, 230]);
}

#[test]
fn a_launcher_panel_asking_for_the_keyboard_is_typed_into() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut notepad, _) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
    let mut launcher = session.connect_as(chosen(2));
    let shell: ZwlrLayerShellV1 = launcher.bind_global("zwlr_layer_shell_v1", 4);
    let surface = launcher.create_surface();
    let layer = shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Overlay,
        "launcher".into(),
        &launcher.handle(),
        (),
    );
    layer.set_size(300, 200);
    layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
    surface.commit();
    session.roundtrip(&mut launcher);
    let &(serial, width, height) = launcher
        .state
        .desktop_tools
        .layer_configures
        .last()
        .expect("a chosen program's panel is configured at once");
    assert_eq!((width, height), (300, 200));
    layer.ack_configure(serial);
    launcher.attach_whole_surface(&surface, (300, 200), &[30, 30, 30, 255].repeat(300 * 200));
    surface.commit();
    session.roundtrip(&mut launcher);
    session.roundtrip(&mut launcher);
    assert!(session.runtime.wayland.focused_layer_surface.is_some());
    session.key(30, true);
    session.key(30, false);
    session.roundtrip(&mut launcher);
    session.roundtrip(&mut notepad);
    assert!(
        launcher
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::Key { pressed: true, .. })),
        "the launcher was not typed into"
    );
    assert!(
        !notepad
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::Key { .. })),
        "the window behind the launcher was typed into"
    );
}
