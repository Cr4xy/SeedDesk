//! VM cursor-shape and submenu-placement probe: uses marker files to test cursor changes under a
//! stationary pointer, and requests a submenu wider than the widest display against its parent
//! menu's right edge so flip/slide leaves one placement. Desktop launches have a private /tmp, so
//! markers are read from the probe's namespace.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use smithay_client_toolkit::{
    compositor::CompositorState,
    output::OutputState,
    reexports::{
        protocols::wp::pointer_gestures::zv1::client::{
            zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
            zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
            zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        },
        protocols::xdg::shell::client::xdg_positioner::{Anchor, ConstraintAdjustment, Gravity},
    },
    registry::RegistryState,
    seat::{
        keyboard::{KeyEvent, Keysym},
        pointer::{
            cursor_shape::CursorShapeManager, PointerEvent, PointerEventKind, PointerHandler,
            ThemeSpec, ThemedPointer,
        },
        touch::TouchHandler,
        Capability, SeatState,
    },
    shell::{
        xdg::{
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgPositioner, XdgShell, XdgSurface,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm},
};
use wayland_client::{
    protocol::{wl_keyboard::WlKeyboard, wl_seat::WlSeat, wl_surface, wl_touch::WlTouch},
    Connection, Dispatch, QueueHandle,
};

use crate::fixture_probe::{self, probe_support};

const WINDOW_WIDTH: i32 = 360;
const WINDOW_HEIGHT: i32 = 260;
/// wl_shm ARGB8888 is little-endian BGRA in memory. Nothing else on the
/// desktop wears this, so a frame can say whether the window is up.
const WINDOW_PIXEL: [u8; 4] = [154, 96, 44, 255];
const POPUP_WIDTH: i32 = 220;
const POPUP_HEIGHT: i32 = 140;
const POPUP_PIXEL: [u8; 4] = [42, 174, 211, 255];
/// The submenu is shallow and wears its own colour, so a frame says where the
/// desktop put the submenu rather than where the menu holding it is.
const SUBMENU_HEIGHT: i32 = 60;
const SUBMENU_PIXEL: [u8; 4] = [152, 63, 196, 255];
const TIMEOUT: Duration = Duration::from_secs(180);
/// The safety net for a harness that never tells the cursor probe to exit.
const CURSOR_LIFETIME: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.cursor_lifetime");
const MARKER_INTERVAL: Duration = Duration::from_millis(50);

const NAME_MARKER: &str = "name-the-cursor";
const NAMED_MARKER: &str = "named";

const SUBMENU_MARKER: &str = "submenu";

fn marker(directory: &Path, name: &str, contents: impl AsRef<[u8]>) -> Result<()> {
    probe_support::write_marker(directory, name, contents, "cursor probe")
}

fn cursor_icon(name: &str) -> Result<CursorIcon> {
    Ok(match name {
        "default" => CursorIcon::Default,
        "text" => CursorIcon::Text,
        "pointer" => CursorIcon::Pointer,
        "wait" => CursorIcon::Wait,
        "ew-resize" => CursorIcon::EwResize,
        "grabbing" => CursorIcon::Grabbing,
        other => bail!("unknown cursor name {other:?}"),
    })
}

use smithay_client_toolkit::reexports::csd_frame::CursorIcon;

/// The actual input state, published on configure as well as real input. A
/// configure establishes surface size; it never invents an input or ordinal.
#[derive(Default, serde::Serialize)]
struct InputObservation {
    events: Vec<String>,
    input_sequence: u64,
    active_touch_contacts: Vec<i32>,
    last_touch_position: Option<(f64, f64)>,
    last_touch_down: Option<serde_json::Value>,
    last_touch_up: Option<serde_json::Value>,
    #[serde(rename = "surface_size")]
    configured_size: Option<(i32, i32)>,
}

impl InputObservation {
    fn configure(&mut self, directory: &Path, configure: &WindowConfigure) -> Result<()> {
        self.configured_size = Some(probe_support::configured_size(
            configure,
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
        ));
        self.publish(directory)
    }

    fn note_input(&mut self, directory: &Path, event: &str) -> Result<()> {
        self.input_sequence = self
            .input_sequence
            .checked_add(1)
            .expect("input sequence exhausted");
        self.events.push(event.to_owned());
        if self.events.len() > 64 {
            self.events.remove(0);
        }
        self.publish(directory)
    }

    fn publish(&self, directory: &Path) -> Result<()> {
        let mut report = serde_json::to_vec(self).context("encode input observation")?;
        report.push(b'\n');
        let pending = directory.join(".input-events.json.next");
        seeddesk_atomic_file::write(&pending, report)
            .context("write complete input observation")?;
        fs::rename(pending, directory.join("input-events.json"))
            .context("publish complete input observation")
    }
}

struct CursorProbe {
    state_directory: PathBuf,
    icon: CursorIcon,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    compositor: CompositorState,
    shell: XdgShell,
    window: Window,
    pointer_seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<ThemedPointer>,
    touch: Option<WlTouch>,
    pointer_gestures: ZwpPointerGesturesV1,
    _swipe: Option<ZwpPointerGestureSwipeV1>,
    _pinch: Option<ZwpPointerGesturePinchV1>,
    input: InputObservation,
    needs_draw: bool,
    mapped: bool,
    /// Whether the pointer has entered this window at least once, which is
    /// what makes an enter serial available to name a cursor against.
    entered: bool,
    named: bool,
    popup_mode: bool,
    /// Drop order matters: submenu must drop before popup or the compositor kills the client.
    submenu: Option<Popup>,
    popup: Option<Popup>,
    popup_focused: bool,
    /// Where the desktop put each menu, in its own parent surface's window
    /// geometry, exactly as the configure stated it.
    menu_placement: Option<(i32, i32, i32, i32)>,
    submenu_placement: Option<(i32, i32, i32, i32)>,
    exit: bool,
    failure: Option<String>,
}

impl CursorProbe {
    fn fail(&mut self, error: impl std::fmt::Display) {
        if self.failure.is_none() {
            self.failure = Some(error.to_string());
        }
        self.exit = true;
    }

    fn note_input(&mut self, event: &str) {
        if let Err(error) = self.input.note_input(&self.state_directory, event) {
            self.fail(format!("write input observation report: {error:#}"));
        }
    }

    fn draw(&mut self) {
        if !self.needs_draw {
            return;
        }
        let Some(size) = self.input.configured_size else {
            return;
        };
        if let Err(error) = probe_support::draw_solid_window(
            &mut self.pool,
            &self.window,
            size,
            None,
            WINDOW_PIXEL,
            "cursor probe",
        ) {
            self.fail(format!("{error:#}"));
            return;
        }
        self.needs_draw = false;
        if !self.mapped {
            self.mapped = true;
            if let Err(error) = marker(&self.state_directory, "mapped", "cursor\n") {
                self.fail(error);
            }
        }
    }

    fn name_the_cursor(&mut self, connection: &Connection) {
        if self.named || !self.entered {
            return;
        }
        if !self.state_directory.join(NAME_MARKER).exists() {
            return;
        }
        let Some(pointer) = self.pointer.as_ref() else {
            return;
        };
        if let Err(error) = pointer.set_cursor(connection, self.icon) {
            self.fail(format!("name the cursor {:?}: {error}", self.icon));
            return;
        }
        self.named = true;
        if let Err(error) = marker(
            &self.state_directory,
            NAMED_MARKER,
            format!("{:?}\n", self.icon),
        ) {
            self.fail(error);
        }
    }

    fn open_popup(
        &mut self,
        queue: &QueueHandle<Self>,
        serial: u32,
        position: (f64, f64),
    ) -> Result<()> {
        if self.popup.is_some() {
            return Ok(());
        }
        let seat = self
            .pointer_seat
            .as_ref()
            .context("the popup probe has no pointer seat")?;
        let positioner =
            XdgPositioner::new(&self.shell).context("create the popup probe positioner")?;
        positioner.set_size(POPUP_WIDTH, POPUP_HEIGHT);
        positioner.set_anchor_rect(position.0 as i32, position.1 as i32, 1, 1);
        let surface = self.compositor.create_surface(queue);
        let popup = Popup::from_surface(
            Some(self.window.xdg_surface()),
            &positioner,
            queue,
            surface,
            &self.shell,
        )
        .context("create the popup probe surface")?;
        popup.xdg_popup().grab(seat, serial);
        popup.wl_surface().commit();
        self.popup = Some(popup);
        Ok(())
    }

    /// The widest display this desktop is showing, in the logical units a
    /// positioner is stated in.
    fn widest_display(&self) -> Option<i32> {
        self.output_state
            .outputs()
            .filter_map(|output| self.output_state.info(&output))
            .filter_map(|info| info.logical_size)
            .map(|(width, _)| width)
            .max()
    }

    /// Opens a submenu without its own grab (reusing the parent menu's grab so Escape still works),
    /// sized wider than the widest display so flipping fails on both sides and sliding pins its
    /// left edge to the display's left edge.
    fn open_the_submenu(&mut self, queue: &QueueHandle<Self>) {
        if self.submenu.is_some() {
            return;
        }
        let Some(display) = self.widest_display() else {
            self.fail("no display stated a logical size to ask a submenu against".to_owned());
            return;
        };
        let width = display.saturating_add(POPUP_WIDTH);
        let Some(menu) = self.popup.as_ref().map(|popup| popup.xdg_surface().clone()) else {
            self.fail("asked for a submenu with no menu open".to_owned());
            return;
        };
        let positioner = match XdgPositioner::new(&self.shell) {
            Ok(positioner) => positioner,
            Err(error) => {
                self.fail(format!("create the submenu positioner: {error}"));
                return;
            }
        };
        positioner.set_size(width, SUBMENU_HEIGHT);
        positioner.set_anchor_rect(0, 0, POPUP_WIDTH, POPUP_HEIGHT);
        positioner.set_anchor(Anchor::Right);
        positioner.set_gravity(Gravity::Right);
        positioner
            .set_constraint_adjustment(ConstraintAdjustment::FlipX | ConstraintAdjustment::SlideX);
        let surface = self.compositor.create_surface(queue);
        let submenu =
            match Popup::from_surface(Some(&menu), &positioner, queue, surface, &self.shell) {
                Ok(submenu) => submenu,
                Err(error) => {
                    self.fail(format!("create the submenu surface: {error}"));
                    return;
                }
            };
        submenu.wl_surface().commit();
        self.submenu = Some(submenu);
    }

    /// Reports menu and submenu placement in parent-relative window geometry, so the submenu's
    /// coordinates are relative to its parent menu rather than the toplevel window.
    fn report_the_menu_chain(&mut self) {
        let (Some(menu), Some(submenu)) = (self.menu_placement, self.submenu_placement) else {
            return;
        };
        let report = format!(
            "menu {} {} {} {}\nsubmenu {} {} {} {}\n",
            menu.0, menu.1, menu.2, menu.3, submenu.0, submenu.1, submenu.2, submenu.3
        );
        if let Err(error) = marker(&self.state_directory, SUBMENU_MARKER, report) {
            self.fail(error);
        }
    }
}

impl WindowHandler for CursorProbe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        if let Err(error) = self.input.configure(&self.state_directory, &configure) {
            self.fail(format!(
                "write configured input observation report: {error:#}"
            ));
            return;
        }
        self.needs_draw = true;
    }
}

impl PopupHandler for CursorProbe {
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        popup: &Popup,
        configure: PopupConfigure,
    ) {
        let width = configure.width.max(1);
        let height = configure.height.max(1);
        let placement = Some((configure.position.0, configure.position.1, width, height));
        let submenu = self.submenu.as_ref() == Some(popup);
        if submenu {
            self.submenu_placement = placement;
        } else if self.popup.as_ref() == Some(popup) {
            self.menu_placement = placement;
        }
        let fill = if submenu { SUBMENU_PIXEL } else { POPUP_PIXEL };
        if let Err(error) = probe_support::attach_solid_shm(
            &mut self.pool,
            popup.wl_surface(),
            (width, height),
            None,
            fill,
            "popup probe",
        ) {
            self.fail(format!("{error:#}"));
            return;
        }
        popup.wl_surface().commit();
        if submenu {
            self.report_the_menu_chain();
        }
    }

    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        // A menu takes its submenu with it, and the submenu goes first.
        if self.submenu.as_ref() == Some(popup) {
            self.submenu = None;
        } else if self.popup.as_ref() == Some(popup) {
            self.submenu = None;
            self.popup = None;
            self.popup_focused = false;
        }
    }
}

impl probe_support::ProbeSeat for CursorProbe {
    fn on_new_capability(
        &mut self,
        queue: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Keyboard if self.popup_mode && self.keyboard.is_none() => {
                match self.seat_state.get_keyboard(queue, &seat, None) {
                    Ok(keyboard) => self.keyboard = Some(keyboard),
                    Err(error) => self.fail(format!("bind popup probe keyboard: {error}")),
                }
            }
            Capability::Pointer if self.pointer.is_none() => {
                self.pointer_seat = Some(seat.clone());
                let surface = self.compositor.create_surface(queue);
                match self.seat_state.get_pointer_with_theme::<Self, ()>(
                    queue,
                    &seat,
                    self.shm.wl_shm(),
                    surface,
                    ThemeSpec::default(),
                ) {
                    Ok(pointer) => {
                        self._swipe = Some(self.pointer_gestures.get_swipe_gesture(
                            pointer.pointer(),
                            queue,
                            (),
                        ));
                        self._pinch = Some(self.pointer_gestures.get_pinch_gesture(
                            pointer.pointer(),
                            queue,
                            (),
                        ));
                        self.pointer = Some(pointer);
                    }
                    Err(error) => self.fail(format!("bind cursor probe pointer: {error}")),
                }
            }
            Capability::Touch if self.touch.is_none() => {
                match self.seat_state.get_touch(queue, &seat) {
                    Ok(touch) => self.touch = Some(touch),
                    Err(error) => self.fail(format!("bind cursor probe touch: {error}")),
                }
            }
            _ => {}
        }
    }

    fn on_remove_capability(&mut self, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
            self.popup_focused = false;
        } else if capability == Capability::Pointer {
            self.pointer_seat = None;
            self.pointer = None;
            self._swipe = None;
            self._pinch = None;
        } else if capability == Capability::Touch {
            self.touch = None;
            self.input.active_touch_contacts.clear();
        }
    }
}

impl probe_support::ProbeKeyboard for CursorProbe {
    fn on_key_enter(&mut self, _: &Connection, surface: &wl_surface::WlSurface, _: &[u32]) {
        // Either menu of the chain: the grab belongs to the chain rather than
        // to one surface of it, and which member of it holds the keyboard
        // while a submenu is open is the desktop's decision, not a client's.
        self.popup_focused = [self.popup.as_ref(), self.submenu.as_ref()]
            .into_iter()
            .flatten()
            .any(|popup| popup.wl_surface() == surface);
    }

    fn on_key_leave(&mut self, _: &wl_surface::WlSurface) {
        self.popup_focused = false;
    }

    fn on_press_key(&mut self, _: &Connection, queue: &QueueHandle<Self>, _: u32, event: KeyEvent) {
        if self.popup_focused && event.keysym == Keysym::Right {
            self.open_the_submenu(queue);
            return;
        }
        // A toolkit closes its own grabbing menu on Escape. Require the
        // popup's actual wl_keyboard focus here so the VM still proves the
        // compositor moved the grab away from the toplevel underneath it.
        if self.popup_focused && event.keysym == Keysym::Escape {
            self.popup_focused = false;
            // Deepest first: a menu still holding a submenu may not be
            // destroyed, and a toolkit closes the chain from its far end.
            self.submenu = None;
            self.popup = None;
        }
    }
}

impl TouchHandler for CursorProbe {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: u32,
        _: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        if &surface == self.window.wl_surface() {
            self.input.active_touch_contacts.push(id);
            self.input.last_touch_position = Some(position);
            self.input.last_touch_down = Some(serde_json::json!({
                "sequence": self.input.input_sequence + 1, "id": id, "position": position,
            }));
            self.note_input("touch_down");
        }
    }

    fn up(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: u32, _: u32, id: i32) {
        self.input
            .active_touch_contacts
            .retain(|active| *active != id);
        self.input.last_touch_up = Some(serde_json::json!({
            "sequence": self.input.input_sequence + 1, "id": id,
        }));
        self.note_input("touch_up");
    }

    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: u32,
        id: i32,
        _: (f64, f64),
    ) {
        if self.input.active_touch_contacts.contains(&id) {
            self.note_input("touch_motion");
        }
    }

    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
    }

    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: i32, _: f64) {}

    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch) {
        self.input.active_touch_contacts.clear();
        self.note_input("touch_cancel");
    }
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for CursorProbe {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureSwipeV1,
        event: zwp_pointer_gesture_swipe_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_swipe_v1::Event::Begin { .. } => state.note_input("swipe_begin"),
            zwp_pointer_gesture_swipe_v1::Event::Update { .. } => state.note_input("swipe_update"),
            zwp_pointer_gesture_swipe_v1::Event::End { .. } => state.note_input("swipe_end"),
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for CursorProbe {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { .. } => state.note_input("pinch_begin"),
            zwp_pointer_gesture_pinch_v1::Event::Update { .. } => state.note_input("pinch_update"),
            zwp_pointer_gesture_pinch_v1::Event::End { .. } => state.note_input("pinch_end"),
            _ => {}
        }
    }
}

impl PointerHandler for CursorProbe {
    fn pointer_frame(
        &mut self,
        _connection: &Connection,
        queue: &QueueHandle<Self>,
        _pointer: &wayland_client::protocol::wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface != self.window.wl_surface() {
                continue;
            }
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.entered = true;
                }
                PointerEventKind::Leave { .. } => self.entered = false,
                PointerEventKind::Press { serial, .. } if self.popup_mode => {
                    if let Err(error) = self.open_popup(queue, serial, event.position) {
                        self.fail(error);
                    }
                }
                PointerEventKind::Axis { .. } => self.note_input("scroll_axis"),
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(CursorProbe: ZwpPointerGesturesV1);
fixture_probe::impl_noop_compositor_handler!(CursorProbe);
fixture_probe::impl_seat_handler!(CursorProbe);
fixture_probe::impl_keyboard_handler!(CursorProbe);
fixture_probe::impl_probe_registry!(CursorProbe; shm; OutputState, SeatState);

fn arguments() -> Result<(CursorIcon, PathBuf, bool)> {
    let mut name = None;
    let mut state_directory = None;
    let mut popup_mode = false;
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--cursor-shape") => {
                ensure!(name.is_none(), "duplicate --cursor-shape");
                let value = arguments.next().context("missing --cursor-shape value")?;
                name = Some(
                    value
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("--cursor-shape is not valid UTF-8"))?,
                );
            }
            Some("--state-directory") => {
                ensure!(state_directory.is_none(), "duplicate --state-directory");
                state_directory = Some(PathBuf::from(
                    arguments
                        .next()
                        .context("missing --state-directory value")?,
                ));
            }
            Some("--popup-probe") => {
                ensure!(!popup_mode, "duplicate --popup-probe");
                popup_mode = true;
            }
            other => bail!("unexpected cursor probe argument {other:?}"),
        }
    }
    ensure!(
        popup_mode || name.is_some(),
        "missing --cursor-shape or --popup-probe"
    );
    let name = name.unwrap_or_else(|| "default".to_owned());
    let state_directory = state_directory.context("missing --state-directory")?;
    probe_support::ensure_state_directory(&state_directory, "cursor probe")?;
    Ok((cursor_icon(&name)?, state_directory, popup_mode))
}

pub fn run() -> Result<()> {
    let (icon, state_directory, popup_mode) = arguments()?;
    let mut wl = probe_support::WaylandLoop::<CursorProbe>::connect("cursor probe")?;
    let (compositor, shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "the cursor probe")?;
    let pointer_gestures = wl
        .globals
        .bind::<ZwpPointerGesturesV1, _, _>(&wl.queue, 1..=3, ())
        .context("SeedDesk omitted zwp_pointer_gestures_v1")?;
    // Fails explicitly if wp_cursor_shape_manager_v1 is missing instead of letting the toolkit
    // silently fall back to client-drawn cursor surfaces; the themed pointer binds its own handle
    // to the global.
    CursorShapeManager::bind(&wl.globals, &wl.queue)
        .context("SeedDesk omitted wp_cursor_shape_manager_v1")?;
    let window = probe_support::create_probe_window(
        &compositor,
        &shell,
        &wl.queue,
        WindowDecorations::None,
        if popup_mode {
            "SeedDesk popup probe"
        } else {
            "SeedDesk cursor probe"
        },
        Some(if popup_mode {
            "org.seeddesk.PopupProbe"
        } else {
            "org.seeddesk.CursorProbe"
        }),
        (WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    let pool = SlotPool::new(
        ((WINDOW_WIDTH * WINDOW_HEIGHT + POPUP_WIDTH * POPUP_HEIGHT) * 4) as usize,
        &shm,
    )
    .context("create cursor probe shared-memory pool")?;

    let mut probe = CursorProbe {
        state_directory,
        icon,
        registry_state: RegistryState::new(&wl.globals),
        seat_state: SeatState::new(&wl.globals, &wl.queue),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        shm,
        pool,
        compositor,
        shell,
        window,
        pointer_seat: None,
        keyboard: None,
        pointer: None,
        touch: None,
        pointer_gestures,
        _swipe: None,
        _pinch: None,
        input: InputObservation::default(),
        needs_draw: false,
        mapped: false,
        entered: false,
        named: false,
        popup_mode,
        submenu: None,
        popup: None,
        popup_focused: false,
        menu_placement: None,
        submenu_placement: None,
        exit: false,
        failure: None,
    };
    let deadline = CURSOR_LIFETIME.deadline(TIMEOUT);
    while !probe.exit && !CURSOR_LIFETIME.expired(deadline) {
        wl.event_loop
            .dispatch(MARKER_INTERVAL, &mut probe)
            .context("dispatch cursor probe Wayland events")?;
        probe.draw();
        probe.name_the_cursor(&wl.connection);
        wl.connection
            .flush()
            .context("flush the cursor probe's requests")?;
    }
    if let Some(failure) = probe.failure {
        bail!(failure);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_input(directory: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(directory.join("input-events.json")).unwrap()).unwrap()
    }

    #[test]
    fn a_configured_probe_publishes_idle_input_before_any_event() {
        let directory = tempfile::tempdir().unwrap();
        let mut input = InputObservation::default();
        assert!(!directory.path().join("input-events.json").exists());
        let mut configure = WindowConfigure::default();
        configure.new_size = (
            std::num::NonZeroU32::new(260),
            std::num::NonZeroU32::new(360),
        );
        input.configure(directory.path(), &configure).unwrap();
        let idle = read_input(directory.path());
        assert_eq!(
            idle,
            serde_json::json!({
                "events": [], "input_sequence": 0, "surface_size": [260, 360],
                "active_touch_contacts": [], "last_touch_position": null,
                "last_touch_down": null, "last_touch_up": null,
            })
        );

        let retained_idle = fs::File::open(directory.path().join("input-events.json")).unwrap();
        input.note_input(directory.path(), "scroll").unwrap();
        let received = read_input(directory.path());
        assert_eq!(received["input_sequence"], 1);
        assert_eq!(received["events"], serde_json::json!(["scroll"]));
        assert_eq!(
            serde_json::from_reader::<_, serde_json::Value>(retained_idle).unwrap(),
            idle,
            "publication replaces a complete report instead of truncating an open reader"
        );

        input
            .configure(directory.path(), &WindowConfigure::default())
            .unwrap();
        let resized = read_input(directory.path());
        assert_eq!(
            resized["surface_size"],
            serde_json::json!([WINDOW_WIDTH, WINDOW_HEIGHT])
        );
        assert_eq!(resized["input_sequence"], received["input_sequence"]);
        assert_eq!(resized["events"], received["events"]);
        assert_eq!(
            resized["active_touch_contacts"],
            received["active_touch_contacts"]
        );
        assert_eq!(resized["last_touch_down"], received["last_touch_down"]);
        assert!(!directory.path().join(".input-events.json.next").exists());
    }

    #[test]
    fn failed_configure_publication_refuses_without_damaging_the_prior_report() {
        let directory = tempfile::tempdir().unwrap();
        let mut input = InputObservation::default();
        input
            .configure(directory.path(), &WindowConfigure::default())
            .unwrap();
        let prior = fs::read(directory.path().join("input-events.json")).unwrap();
        fs::create_dir(directory.path().join(".input-events.json.next")).unwrap();
        let mut configure = WindowConfigure::default();
        configure.new_size = (
            std::num::NonZeroU32::new(800),
            std::num::NonZeroU32::new(600),
        );
        assert!(input.configure(directory.path(), &configure).is_err());
        assert_eq!(
            fs::read(directory.path().join("input-events.json")).unwrap(),
            prior
        );
        assert_eq!(input.input_sequence, 0);
        assert!(input.events.is_empty());
    }
}
