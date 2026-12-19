//! X11 transport for the same application shell used on Wayland.

use std::{
    cell::RefCell,
    collections::HashMap,
    error::Error,
    sync::Arc,
    time::{Duration, Instant},
};

use calloop::{generic::Generic, Interest, Mode, PostAction};
use seeddesk_app_ui::{
    stall::FrameMonitor,
    x11::{
        self,
        x11rb::{
            connection::{Connection, RequestConnection},
            protocol::present::ConnectionExt as _,
            protocol::xinput::ConnectionExt as _,
            protocol::{present, xinput, xproto::*, Event},
        },
        Atoms, XCBConnection,
    },
};
use seeddesk_ui::appearance;

use super::{
    Application, Clipboard, Clock, CursorShape, Desk, EventLoop, Input, Kept, PointerEvent,
    PointerEventKind, SeedDeskComponent, Shell, Shown, Window, WindowId,
};

/// Never fall back from an explicit Wayland session on connection failure.
pub(super) fn selected() -> bool {
    select(
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var_os("DISPLAY").is_some(),
        std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var_os("WAYLAND_SOCKET").is_some(),
    )
}
fn select(session: Option<&str>, display: bool, wayland: bool) -> bool {
    match session {
        Some("x11") => true,
        Some("wayland") => false,
        _ => display && !wayland,
    }
}

/// What a window needs from a Wayland desktop beyond the basics every one
/// offers: a frame, which an app asks the desktop to draw because it draws
/// none of its own, and a pointer it can shape. SeedDesk offers both.
const WAYLAND_WINDOW_NEEDS: [&str; 2] =
    ["zxdg_decoration_manager_v1", "wp_cursor_shape_manager_v1"];

/// Use X11 on Wayland compositors lacking server-side decorations (e.g. GNOME) or cursor-shape
/// protocol.
pub(super) fn instead_of_wayland(
    globals: &smithay_client_toolkit::reexports::client::globals::GlobalList,
) -> bool {
    let display = std::env::var_os("DISPLAY").is_some();
    globals
        .contents()
        .with_list(|list| falls_back(list.iter().map(|global| global.interface.as_str()), display))
}
fn falls_back<'a>(interfaces: impl Iterator<Item = &'a str>, display: bool) -> bool {
    let offered: Vec<&str> = interfaces.collect();
    display
        && WAYLAND_WINDOW_NEEDS
            .iter()
            .any(|needed| !offered.contains(needed))
}

pub(super) struct Surface {
    pub window: Arc<x11::Window>,
    pub kept: Kept,
    pub pixels: (i32, i32),
    pub monitor: FrameMonitor,
    event: Option<u32>,
    serial: u32,
    msc: u64,
    pub ready_at: Option<Instant>,
    notified: bool,
}

impl Surface {
    pub fn request_frame(&mut self, now: Instant) -> Result<(), Box<dyn Error>> {
        if self.notified {
            return Ok(());
        }
        self.notified = true;
        if self.event.is_some() {
            self.serial = self.serial.wrapping_add(1);
            self.window.connection.present_notify_msc(
                self.window.id,
                self.serial,
                self.msc.saturating_add(1),
                0,
                0,
            )?;
            self.window.connection.flush()?;
        } else {
            // Fallback 60 Hz pacing when the X server lacks Present so animations don't spin.
            self.ready_at = Some(now + Duration::from_nanos(1_000_000_000 / 60));
        }
        Ok(())
    }
}

/// XI translation is per update; the shared view accumulates those steps.
fn pinch_step(dx: i32, dy: i32, gesture_scale: i32, window_scale: f64) -> super::Pinch {
    super::Pinch::Moved {
        scale: f64::from(gesture_scale) / 65536.0,
        moved: (
            f64::from(dx) / 65536.0 / window_scale,
            f64::from(dy) / 65536.0 / window_scale,
        ),
    }
}

pub(super) struct Wire {
    pub connection: Arc<XCBConnection>,
    pub screen: usize,
    pub atoms: Atoms,
    pub keyboard: super::x11_keyboard::Keyboard,
    pub selections: x11::Selections,
    cursors: [u32; 8],
    applied_cursor: RefCell<HashMap<u32, CursorShape>>,
    present: bool,
    saver: bool,
    idle: super::x11_idle::Idle,
    pub failure: Option<String>,
    pub pending: bool,
    pub held: Option<(WindowId, u32)>,
    pub scale: i32,
    scrolling: super::x11_input::Scrolling,
    xi_version: (u16, u16),
    pinch: Option<WindowId>,
    pub drag: super::x11_carry::Carry,
}

impl Wire {
    fn new() -> Result<Self, Box<dyn Error>> {
        let (connection, screen) = XCBConnection::connect(None)?;
        let connection = Arc::new(connection);
        let atoms = Atoms::new(&*connection)?.reply()?;
        let keyboard = super::x11_keyboard::Keyboard::new(&connection)?;
        let selections = x11::Selections::new(connection.clone(), screen, atoms)?;
        let drag =
            super::x11_carry::Carry::new(connection.clone(), screen, atoms, selections.clone());
        let database = x11::x11rb::resource_manager::new_from_default(&*connection)?;
        let scale = dpi_scale(
            database
                .get_value::<f64>("Xft.dpi", "Xft.Dpi")
                .ok()
                .flatten(),
        );
        let loader = x11::x11rb::cursor::Handle::new(&*connection, screen, &database)?.reply()?;
        let mut cursors = [0; 8];
        for (cursor, name) in cursors.iter_mut().take(6).zip([
            "default",
            "pointer",
            "col-resize",
            "row-resize",
            "grab",
            "grabbing",
        ]) {
            *cursor = loader.load_cursor(&*connection, name)?;
        }
        cursors[7] = loader.load_cursor(&*connection, "text")?;
        // A one-bit empty source makes an actually invisible cursor.
        let pixmap = connection.generate_id()?;
        let gc = connection.generate_id()?;
        connection.create_pixmap(1, pixmap, connection.setup().roots[screen].root, 1, 1)?;
        connection.create_gc(gc, pixmap, &CreateGCAux::new().foreground(0))?;
        connection.poly_fill_rectangle(
            pixmap,
            gc,
            &[Rectangle {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }],
        )?;
        cursors[6] = connection.generate_id()?;
        connection.create_cursor(cursors[6], pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0)?;
        connection.free_gc(gc)?;
        connection.free_pixmap(pixmap)?;
        let saver = connection
            .extension_information(x11::x11rb::protocol::screensaver::X11_EXTENSION_NAME)?
            .is_some();
        if saver {
            use x11::x11rb::protocol::screensaver::ConnectionExt as _;
            connection.screensaver_query_version(1, 1)?.reply()?;
        }
        let present = connection
            .extension_information(present::X11_EXTENSION_NAME)?
            .is_some();
        let xi_version = if connection
            .extension_information(xinput::X11_EXTENSION_NAME)?
            .is_some()
        {
            let version = connection.xinput_xi_query_version(2, 4)?.reply()?;
            (version.major_version, version.minor_version)
        } else {
            (0, 0)
        };
        let mut scrolling = super::x11_input::Scrolling::default();
        if xi_version >= (2, 1) {
            scrolling.devices(&connection.xinput_xi_query_device(0u16)?.reply()?.infos);
            connection
                .xinput_xi_select_events(
                    connection.setup().roots[screen].root,
                    &[xinput::EventMask {
                        deviceid: 0,
                        mask: vec![
                            xinput::XIEventMask::DEVICE_CHANGED | xinput::XIEventMask::HIERARCHY,
                        ],
                    }],
                )?
                .check()?;
        }
        connection
            .change_window_attributes(
                connection.setup().roots[screen].root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        connection.flush()?;
        Ok(Self {
            connection,
            screen,
            atoms,
            keyboard,
            selections,
            drag,
            cursors,
            applied_cursor: RefCell::new(HashMap::new()),
            present,
            saver,
            idle: super::x11_idle::Idle::new(),
            failure: None,
            pending: false,
            held: None,
            scale,
            scrolling,
            xi_version,
            pinch: None,
        })
    }

    pub fn surface_for(
        &self,
        spec: &Window,
        component: SeedDeskComponent,
    ) -> Result<Surface, Box<dyn Error>> {
        let physical = (
            spec.size.0.saturating_mul(self.scale),
            spec.size.1.saturating_mul(self.scale),
        );
        let minimum = spec.minimum.map(|(w, h)| {
            (
                w.saturating_mul(self.scale as u32),
                h.saturating_mul(self.scale as u32),
            )
        });
        let window = if spec.maximized {
            x11::Window::new_maximized(
                self.connection.clone(),
                self.screen,
                &self.atoms,
                component.id(),
                &spec.title,
                physical,
                minimum,
            )?
        } else {
            x11::Window::new(
                self.connection.clone(),
                self.screen,
                &self.atoms,
                component.id(),
                &spec.title,
                physical,
                minimum,
            )?
        };
        if self.xi_version >= (2, 1) {
            self.connection
                .change_window_attributes(
                    window.id,
                    &ChangeWindowAttributesAux::new().event_mask(
                        EventMask::EXPOSURE
                            | EventMask::STRUCTURE_NOTIFY
                            | EventMask::KEY_PRESS
                            | EventMask::KEY_RELEASE
                            | EventMask::FOCUS_CHANGE
                            | EventMask::ENTER_WINDOW
                            | EventMask::LEAVE_WINDOW
                            | EventMask::PROPERTY_CHANGE,
                    ),
                )?
                .check()?;
            let mut mask = xinput::XIEventMask::MOTION
                | xinput::XIEventMask::BUTTON_PRESS
                | xinput::XIEventMask::BUTTON_RELEASE;
            if self.xi_version >= (2, 4) {
                // XI 2.4 gesture event numbers; the pinned protocol crate
                // parses these events but does not name their mask bits.
                mask |= xinput::XIEventMask::from((1u32 << 27) | (1 << 28) | (1 << 29));
            }
            self.connection
                .xinput_xi_select_events(
                    window.id,
                    &[xinput::EventMask {
                        deviceid: 1,
                        mask: vec![mask],
                    }],
                )?
                .check()?;
        }
        let event = if self.present {
            let event = self.connection.generate_id()?;
            self.connection
                .present_select_input(event, window.id, present::EventMask::COMPLETE_NOTIFY)?
                .check()?;
            Some(event)
        } else {
            None
        };
        Ok(Surface {
            window,
            kept: Kept::new(),
            pixels: (
                spec.size.0.saturating_mul(self.scale).clamp(1, 32767),
                spec.size.1.saturating_mul(self.scale).clamp(1, 32767),
            ),
            monitor: FrameMonitor::new(component, crate::widget::build_id()),
            event,
            serial: 0,
            msc: 0,
            ready_at: None,
            notified: false,
        })
    }

    pub fn window_closed(&mut self, window: WindowId, native: u32) {
        self.applied_cursor.get_mut().remove(&native);
        if self.pinch == Some(window) {
            self.pinch = None;
        }
        self.inhibit_idle(window, false);
    }

    pub fn inhibit_idle(&mut self, window: WindowId, inhibit: bool) {
        let desired = self.idle.set(window, inhibit);
        if self.saver {
            use x11::x11rb::protocol::screensaver::ConnectionExt as _;
            let _ = self.connection.screensaver_suspend(u32::from(desired));
            let _ = self.connection.flush();
        }
    }

    pub fn cursor(&self, window: u32, shape: CursorShape) {
        if self
            .applied_cursor
            .borrow()
            .get(&window)
            .is_some_and(|applied| *applied == shape)
        {
            return;
        }
        self.applied_cursor.borrow_mut().insert(window, shape);
        let index = match shape {
            CursorShape::Default => 0,
            CursorShape::Hand => 1,
            CursorShape::ColumnResize => 2,
            CursorShape::RowResize => 3,
            CursorShape::Grab => 4,
            CursorShape::Grabbing => 5,
            CursorShape::Hidden => 6,
            CursorShape::Text => 7,
        };
        let _ = self
            .connection
            .change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().cursor(self.cursors[index]),
            )
            .ok()
            .and_then(|cookie| cookie.check().ok());
        let _ = self.connection.flush();
    }

    pub fn hold(&mut self, window: WindowId, native: u32) -> bool {
        if self.held.is_some() {
            return self.held.is_some_and(|(held, _)| held == window);
        }
        if self.xi_version < (2, 0) {
            return false;
        }
        let root = self.connection.setup().roots[self.screen].root;
        let grabbed = (|| {
            self.connection
                .xinput_xi_select_events(
                    root,
                    &[xinput::EventMask {
                        deviceid: 1,
                        mask: vec![xinput::XIEventMask::RAW_MOTION],
                    }],
                )?
                .check()?;
            let reply = self
                .connection
                .grab_pointer(
                    false,
                    native,
                    EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    native,
                    self.cursors[6],
                    0u32,
                )?
                .reply()?;
            Ok::<_, Box<dyn Error>>(reply.status == GrabStatus::SUCCESS)
        })()
        .unwrap_or(false);
        if grabbed {
            self.held = Some((window, native));
        } else {
            let _ = self.connection.xinput_xi_select_events(
                root,
                &[xinput::EventMask {
                    deviceid: 1,
                    mask: vec![],
                }],
            );
        }
        let _ = self.connection.flush();
        grabbed
    }

    pub fn release(&mut self) {
        if self.held.take().is_some() {
            let _ = self.connection.ungrab_pointer(0u32);
            let root = self.connection.setup().roots[self.screen].root;
            let _ = self.connection.xinput_xi_select_events(
                root,
                &[xinput::EventMask {
                    deviceid: 1,
                    mask: vec![],
                }],
            );
            let _ = self.connection.flush();
        }
    }
}

pub(super) fn run<A: Application>(
    component: SeedDeskComponent,
    first: Window,
    make: impl FnOnce(&mut Desk<A>, WindowId) -> Result<A, Box<dyn Error>>,
    appearance: appearance::Client,
    appearance_changed: calloop::ping::PingSource,
) -> Result<(), Box<dyn Error>> {
    let event_loop: EventLoop<'static, Shell<A>> = EventLoop::try_new()?;
    let wire = Wire::new()?;
    let connection = wire.connection.clone();
    let clipboard = Clipboard::for_x11(wire.selections.clone());
    let mut desk = Desk::new(
        None,
        event_loop.handle(),
        component,
        Clock::Machine,
        appearance,
        Input::new(clipboard),
        super::carry::Carry::new(None),
    );
    desk.x11 = Some(Box::new(wire));
    let window = desk.open(first)?;
    let mut app = make(&mut desk, window)?;
    let keymap = desk
        .x11
        .as_ref()
        .expect("X11 desk")
        .keyboard
        .keymap
        .get_as_string(xkbcommon::xkb::KEYMAP_FORMAT_TEXT_V1);
    app.keymap_changed(&mut desk, &keymap);
    desk.handle
        .insert_source(
            Generic::new(connection, Interest::READ, Mode::Level),
            |_, _, shell| {
                if let Err(error) = shell.dispatch_x11() {
                    if let Some(wire) = shell.desk.x11.as_mut() {
                        wire.failure = Some(error.to_string());
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| error.error)?;
    super::finish_loop(component, desk, app, event_loop, appearance_changed)
}

impl<A: Application> Shell<A> {
    pub(super) fn x_window(&self, id: u32) -> Option<WindowId> {
        self.desk
            .windows
            .iter()
            .find(|state| matches!(&state.shown, Shown::X11(surface) if surface.window.id == id))
            .map(|state| state.id)
    }

    pub(super) fn x11_wait(&self, now: Instant) -> Option<Duration> {
        let wire = self.desk.x11.as_ref()?;
        if wire.pending {
            return Some(Duration::ZERO);
        }
        self.desk
            .windows
            .iter()
            .filter_map(|state| match &state.shown {
                Shown::X11(surface) => surface
                    .ready_at
                    .map(|ready| ready.saturating_duration_since(now)),
                _ => None,
            })
            .chain(wire.selections.wait(now))
            .chain(wire.drag.wait(now))
            .min()
    }

    pub(super) fn dispatch_x11(&mut self) -> Result<(), Box<dyn Error>> {
        if self.desk.x11.is_none() {
            return Ok(());
        }
        let now = self.desk.now();
        self.desk.x11.as_mut().expect("X11 desk").drag.poll(now);
        self.desk
            .x11
            .as_ref()
            .expect("X11 desk")
            .selections
            .poll(now);
        self.x11_carry_out();
        let ready = self
            .desk
            .windows
            .iter_mut()
            .filter_map(|state| match &mut state.shown {
                Shown::X11(surface) if surface.ready_at.is_some_and(|ready| ready <= now) => {
                    surface.ready_at = None;
                    surface.notified = false;
                    state.frame_pending = false;
                    Some(state.id)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for window in ready {
            self.app.frame_done(&mut self.desk, window, 0);
        }
        if let Some(failure) = self.desk.x11.as_mut().and_then(|wire| wire.failure.take()) {
            return Err(failure.into());
        }
        for _ in 0..512 {
            let wire = self.desk.x11.as_mut().expect("X11 desk");
            let Some(event) = wire.connection.poll_for_event()? else {
                wire.pending = false;
                return Ok(());
            };
            self.x11_event(event)?;
        }
        self.desk.x11.as_mut().expect("X11 desk").pending = true;
        Ok(())
    }

    fn x11_event(&mut self, event: Event) -> Result<(), Box<dyn Error>> {
        let now = self.desk.now();
        if self
            .desk
            .x11
            .as_ref()
            .expect("X11 desk")
            .selections
            .event_at(&event, now)?
        {
            return Ok(());
        }
        if self.x11_drag_event(&event)? {
            return Ok(());
        }
        match event {
            Event::Error(error) => return Err(format!("X11 request failed: {error:?}").into()),
            Event::MapNotify(event) => {
                if let Some(window) = self.x_window(event.window) {
                    // Mapped again after being minimized, the window keeps
                    // the size it was last told.
                    let state = self.desk.state_mut(window).expect("mapped window");
                    let size = state.size;
                    if state.configured_at(size) {
                        self.app.resized(&mut self.desk, window, size.0, size.1);
                    }
                    self.desk.redraw(window);
                }
            }
            Event::ConfigureNotify(event) => {
                if let Some(window) = self.x_window(event.window) {
                    let now = self.desk.now();
                    let state = self.desk.state_mut(window).expect("configured window");
                    state.retry_drawing(now);
                    let scale = state.scale;
                    let size = (
                        (i32::from(event.width) / scale).max(1),
                        (i32::from(event.height) / scale).max(1),
                    );
                    let pixels = (
                        i32::from(event.width).max(1),
                        i32::from(event.height).max(1),
                    );
                    let physical_changed = state.pixels() != pixels;
                    if let Shown::X11(surface) = &mut state.shown {
                        surface.pixels = pixels;
                    }
                    if !state.configured || state.size != size || physical_changed {
                        state.size = size;
                        state.configured = true;
                        self.app.resized(&mut self.desk, window, size.0, size.1);
                        self.desk.redraw(window);
                    }
                }
            }
            Event::Expose(event) => {
                if let Some(window) = self.x_window(event.window) {
                    self.desk.redraw(window);
                }
            }
            Event::DestroyNotify(event) => {
                if let Some(window) = self.x_window(event.window) {
                    window_destroyed(&mut self.desk, window);
                }
            }
            Event::ClientMessage(event) => {
                let atoms = &self.desk.x11.as_ref().expect("X11 desk").atoms;
                let data = event.data.as_data32();
                if event.type_ == atoms.WM_PROTOCOLS && event.format == 32 {
                    if data[0] == atoms.WM_DELETE_WINDOW {
                        if let Some(window) = self.x_window(event.window) {
                            self.close_request(window);
                        }
                    } else if data[0] == atoms.WM_TAKE_FOCUS
                        && self.x_window(event.window).is_some()
                    {
                        // Ignore SetInputFocus BadMatch when WM minimizes/moves the window
                        // mid-focus; real closure sends DestroyNotify.
                        let _ = self
                            .desk
                            .x11
                            .as_ref()
                            .expect("X11 desk")
                            .connection
                            .set_input_focus(InputFocus::PARENT, event.window, data[1])?
                            .check();
                    }
                }
            }
            Event::FocusIn(event) => {
                if let Some(window) = self.x_window(event.event) {
                    self.keyboard_entered(window, true);
                }
            }
            Event::FocusOut(event) => {
                self.desk.release_pointer();
                self.desk
                    .x11
                    .as_mut()
                    .expect("X11 desk")
                    .keyboard
                    .focus_lost();
                self.desk.modifiers = super::Modifiers::default();
                if let Some(window) = self.x_window(event.event) {
                    self.keyboard_entered(window, false);
                }
            }
            Event::KeyPress(event) => self.x11_key(event, true),
            Event::KeyRelease(event) => self.x11_key(event, false),
            Event::XkbStateNotify(event) => {
                self.desk
                    .x11
                    .as_mut()
                    .expect("X11 desk")
                    .keyboard
                    .state
                    .update_mask(
                        u32::from(u16::from(event.base_mods)),
                        u32::from(u16::from(event.latched_mods)),
                        u32::from(u16::from(event.locked_mods)),
                        event.base_group as u32,
                        event.latched_group as u32,
                        u32::from(u8::from(event.locked_group)),
                    );
                self.x11_modifiers();
            }
            Event::XkbMapNotify(_) | Event::XkbNewKeyboardNotify(_) => {
                let wire = self.desk.x11.as_mut().expect("X11 desk");
                wire.keyboard = super::x11_keyboard::Keyboard::new(&wire.connection)?;
                let keymap = wire
                    .keyboard
                    .keymap
                    .get_as_string(xkbcommon::xkb::KEYMAP_FORMAT_TEXT_V1);
                if self.app.keymap_changed(&mut self.desk, &keymap) {
                    self.desk.redraw_all();
                }
            }
            Event::EnterNotify(event) => {
                let wire = self.desk.x11.as_mut().expect("X11 desk");
                if wire.xi_version >= (2, 1) {
                    wire.scrolling
                        .devices(&wire.connection.xinput_xi_query_device(0u16)?.reply()?.infos);
                }
                self.x11_pointer(
                    event.event,
                    event.event_x,
                    event.event_y,
                    PointerEventKind::Enter { serial: event.time },
                );
            }
            Event::LeaveNotify(event) => self.x11_pointer(
                event.event,
                event.event_x,
                event.event_y,
                PointerEventKind::Leave { serial: event.time },
            ),
            Event::MotionNotify(event) => self.x11_pointer(
                event.event,
                event.event_x,
                event.event_y,
                PointerEventKind::Motion { time: event.time },
            ),
            Event::ButtonPress(event) => self.x11_button(event, true),
            Event::ButtonRelease(event) => self.x11_button(event, false),
            Event::PresentCompleteNotify(event) => {
                if let Some(window) = self.x_window(event.window) {
                    let state = self.desk.state_mut(window).expect("presented window");
                    if let Shown::X11(surface) = &mut state.shown {
                        if surface.event == Some(event.event) && surface.serial == event.serial {
                            surface.msc = event.msc;
                            surface.notified = false;
                            state.frame_pending = false;
                            self.app
                                .frame_done(&mut self.desk, window, (event.ust / 1000) as u32);
                        }
                    }
                }
            }
            Event::PropertyNotify(event) if event.atom == u32::from(AtomEnum::RESOURCE_MANAGER) => {
                let now = self.desk.now();
                let wire = self.desk.x11.as_mut().expect("X11 desk");
                if event.window == wire.connection.setup().roots[wire.screen].root {
                    let database =
                        x11::x11rb::resource_manager::new_from_default(&*wire.connection)?;
                    let scale = dpi_scale(
                        database
                            .get_value::<f64>("Xft.dpi", "Xft.Dpi")
                            .ok()
                            .flatten(),
                    );
                    if wire.scale != scale {
                        wire.scale = scale;
                        let windows = self.desk.windows().collect::<Vec<_>>();
                        for window in windows {
                            let state = self.desk.state_mut(window).expect("scaled window");
                            let physical = state.pixels();
                            state.scale = scale;
                            state.retry_drawing(now);
                            state.size = ((physical.0 / scale).max(1), (physical.1 / scale).max(1));
                            if let (Shown::X11(surface), Some((w, h))) =
                                (&state.shown, state.minimum)
                            {
                                surface.window.set_minimum((
                                    w.saturating_mul(scale as u32),
                                    h.saturating_mul(scale as u32),
                                ))?;
                            }
                            let size = state.size;
                            self.app.scale_changed(&mut self.desk, window, scale);
                            self.app.resized(&mut self.desk, window, size.0, size.1);
                            self.desk.redraw(window);
                        }
                    }
                }
            }
            Event::PropertyNotify(event) => {
                let state_atom = self
                    .desk
                    .x11
                    .as_ref()
                    .expect("X11 desk")
                    .atoms
                    ._NET_WM_STATE;
                if event.atom == state_atom {
                    if let Some(window) = self.x_window(event.window) {
                        if let Some(state) = self.desk.state_mut(window) {
                            if let Shown::X11(surface) = &state.shown {
                                if let Ok(maximized) = surface.window.is_maximized() {
                                    state.maximized = maximized;
                                }
                            }
                        }
                    }
                }
            }
            Event::XinputDeviceChanged(_) | Event::XinputHierarchy(_) => {
                let wire = self.desk.x11.as_mut().expect("X11 desk");
                wire.scrolling
                    .devices(&wire.connection.xinput_xi_query_device(0u16)?.reply()?.infos);
            }
            Event::XinputMotion(event) => self.x11_motion(event),
            Event::XinputButtonPress(event) => self.x11_xi_button(event, true),
            Event::XinputButtonRelease(event) => self.x11_xi_button(event, false),
            Event::XinputRawMotion(event) => {
                if let Some((window, _)) = self.desk.x11.as_ref().and_then(|wire| wire.held) {
                    let raw =
                        super::x11_input::relative(&event.valuator_mask, &event.axisvalues_raw);
                    let accelerated =
                        super::x11_input::relative(&event.valuator_mask, &event.axisvalues);
                    let turn = super::Turn {
                        dx: accelerated[0],
                        dy: accelerated[1],
                        dx_unaccelerated: raw[0],
                        dy_unaccelerated: raw[1],
                    };
                    if self.app.pointer_turned(&mut self.desk, window, turn) {
                        self.desk.redraw(window);
                    }
                }
            }
            Event::XinputGesturePinchBegin(event) => {
                if let Some(window) = self.x_window(event.event) {
                    self.desk.x11.as_mut().expect("X11 desk").pinch = Some(window);
                    let scale = f64::from(self.desk.scale(window));
                    let pinch = super::Pinch::Began {
                        at: (
                            f64::from(event.event_x) / 65536.0 / scale,
                            f64::from(event.event_y) / 65536.0 / scale,
                        ),
                    };
                    if self.app.pinch(&mut self.desk, window, &pinch) {
                        self.desk.redraw(window);
                    }
                }
            }
            Event::XinputGesturePinchUpdate(event) => {
                let pinching = self.desk.x11.as_ref().expect("X11 desk").pinch;
                if let Some(window) = pinching {
                    let pinch = pinch_step(
                        event.delta_x,
                        event.delta_y,
                        event.scale,
                        f64::from(self.desk.scale(window)),
                    );
                    if self.app.pinch(&mut self.desk, window, &pinch) {
                        self.desk.redraw(window);
                    }
                }
            }
            Event::XinputGesturePinchEnd(event) => {
                if let Some(window) = self.desk.x11.as_mut().expect("X11 desk").pinch.take() {
                    let cancelled = event
                        .flags
                        .contains(xinput::GesturePinchEventFlags::GESTURE_PINCH_CANCELLED);
                    if self
                        .app
                        .pinch(&mut self.desk, window, &super::Pinch::Ended { cancelled })
                    {
                        self.desk.redraw(window);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn x11_key(&mut self, event: KeyPressEvent, down: bool) {
        if self.x_window(event.event) != self.desk.focus {
            return;
        }
        let (key, repeated) = self.desk.x11.as_mut().expect("X11 desk").keyboard.key(
            event.detail,
            event.time,
            event.state.into(),
            down,
        );
        self.desk.serial = event.time;
        self.desk.pressed = event.time;
        self.desk.input.clipboard.serial(event.time);
        self.x11_modifiers();
        if down
            && key.keysym == xkbcommon::xkb::Keysym::new(xkbcommon::xkb::keysyms::KEY_Escape)
            && self
                .desk
                .x11
                .as_ref()
                .is_some_and(|wire| wire.drag.carrying())
        {
            self.desk.x11.as_mut().expect("X11 desk").drag.cancel();
        } else if down {
            self.key_pressed(&key, repeated);
        } else {
            self.key_released(&key);
        }
    }

    fn x11_modifiers(&mut self) {
        let (modifiers, layout) = self
            .desk
            .x11
            .as_ref()
            .expect("X11 desk")
            .keyboard
            .modifiers();
        self.desk.modifiers = modifiers;
        let mask = u16::from(modifiers.shift) | u16::from(modifiers.ctrl) << 2;
        self.desk
            .x11
            .as_mut()
            .expect("X11 desk")
            .drag
            .modifiers(mask);
        if self
            .app
            .modifiers_changed(&mut self.desk, modifiers, layout)
        {
            self.desk.redraw_all();
        }
    }

    fn x11_pointer(&mut self, id: u32, x: i16, y: i16, kind: PointerEventKind) {
        if let Some(window) = self.x_window(id) {
            let scale = f64::from(self.desk.scale(window));
            let held = self.desk.pointer_is_held();
            if !held || !matches!(kind, PointerEventKind::Motion { .. }) {
                self.pointer_arrived(
                    window,
                    &PointerEvent {
                        position: (f64::from(x) / scale, f64::from(y) / scale),
                        kind,
                    },
                );
            }
        }
    }

    fn x11_button(&mut self, event: ButtonPressEvent, down: bool) {
        if let Some(kind) = super::x11_input::button(u32::from(event.detail), event.time, down) {
            self.x11_pointer(event.event, event.event_x, event.event_y, kind);
        }
    }

    fn x11_motion(&mut self, event: xinput::MotionEvent) {
        let Some(window) = self.x_window(event.event) else {
            return;
        };
        if self.desk.pointer_is_held() || self.desk.carrying() {
            return;
        }
        let scale = f64::from(self.desk.scale(window));
        let at = (
            f64::from(event.event_x) / 65536.0 / scale,
            f64::from(event.event_y) / 65536.0 / scale,
        );
        self.pointer_arrived(
            window,
            &PointerEvent {
                position: at,
                kind: PointerEventKind::Motion { time: event.time },
            },
        );
        let scroll = self.desk.x11.as_mut().expect("X11 desk").scrolling.motion(
            event.sourceid,
            &event.valuator_mask,
            &event.axisvalues,
            event.time,
        );
        if let Some(kind) = scroll {
            self.pointer_arrived(window, &PointerEvent { position: at, kind });
        }
    }

    fn x11_xi_button(&mut self, event: xinput::ButtonPressEvent, down: bool) {
        if self.desk.pointer_is_held() || self.desk.carrying() {
            return;
        }
        let wire = self.desk.x11.as_ref().expect("X11 desk");
        if event
            .flags
            .contains(xinput::PointerEventFlags::POINTER_EMULATED)
            && wire.scrolling.emulated(event.sourceid, event.detail)
        {
            return;
        }
        if let (Some(window), Some(kind)) = (
            self.x_window(event.event),
            super::x11_input::button(event.detail, event.time, down),
        ) {
            let scale = f64::from(self.desk.scale(window));
            self.pointer_arrived(
                window,
                &PointerEvent {
                    position: (
                        f64::from(event.event_x) / 65536.0 / scale,
                        f64::from(event.event_y) / 65536.0 / scale,
                    ),
                    kind,
                },
            );
        }
    }
}

/// A destroyed window must be cleaned up without asking the app to close it.
fn window_destroyed<A: Application>(desk: &mut Desk<A>, window: WindowId) {
    if let Some(state) = desk.state(window) {
        if let Shown::X11(surface) = &state.shown {
            surface.window.destroyed();
        }
    }
    desk.close(window);
}

fn dpi_scale(dpi: Option<f64>) -> i32 {
    dpi.filter(|dpi| dpi.is_finite() && *dpi > 0.0)
        .map_or(1, |dpi| (dpi / 96.0).round() as i32)
        .clamp(1, super::MAXIMUM_SCALE)
}

#[cfg(test)]
#[path = "x11_tests.rs"]
mod tests;

#[cfg(test)]
mod close_tests {
    use super::super::{test::TestWindow, Frame, NoFields};
    use super::*;
    use crate::test_harness::{open_app, open_with, TestApp};

    struct Immediate;
    impl Application for Immediate {
        type Fields<'a> = NoFields;
        fn fields(&mut self, _: WindowId) -> NoFields {
            NoFields
        }
        fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
    }

    #[derive(Default)]
    struct Confirmation {
        requests: usize,
        closed: usize,
        allow: bool,
    }

    fn open_confirmation() -> TestWindow<TestApp<Confirmation>> {
        open_with(
            "x11-close-probe",
            Window::new("Probe", 40, 40),
            |desk, _| {
                // Keep the process alive so closing Probe removes its surface
                // and calls window_closed instead of taking the exit path.
                desk.open(Window::new("Kept", 40, 40)).unwrap();
                TestApp::new(Confirmation::default())
                    .on_close_requested(|s, desk, window| {
                        s.requests += 1;
                        if s.allow {
                            desk.close(window);
                        }
                    })
                    .on_window_closed(|s, _, _| s.closed += 1)
            },
        )
    }

    #[test]
    fn a_close_request_keeps_the_default_immediate_close() {
        let mut test = open_app("x11-close-probe", Window::new("Probe", 40, 40), Immediate);
        let window = test.window();
        test.ask_to_close();
        // The last window keeps its surface until the process exits. Closing
        // is the signal to exit, rather than removal from the desk's list.
        assert!(test.desk().state(window).unwrap().closing);
    }

    #[test]
    fn a_close_request_can_be_refused_then_confirmed() {
        let mut test = open_confirmation();
        let window = test.window();
        test.ask_to_close();
        assert!(test.is_open(window));
        assert_eq!(test.app().requests, 1);
        assert_eq!(test.app().closed, 0);
        test.app_mut().allow = true;
        test.ask_to_close();
        assert!(!test.is_open(window));
        assert_eq!(test.app().requests, 2);
        assert_eq!(test.app().closed, 1);
    }

    #[test]
    fn destruction_cleans_up_even_when_the_app_would_refuse_a_request() {
        let mut test = open_confirmation();
        let window = test.window();
        test.with(|_, desk| window_destroyed(desk, window));
        assert!(!test.is_open(window));
        assert_eq!(test.app().requests, 0);
        assert_eq!(test.app().closed, 1);
    }
}
