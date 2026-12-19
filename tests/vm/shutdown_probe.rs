//! Ordinary Wayland client for the polite-shutdown VM check.
//!
//! The harness launches this executable through an installed desktop entry,
//! not through a broker test hook. It therefore receives an application's
//! normal private session bus. On that bus it holds a standard portal logout
//! inhibitor and registers a GNOME end-session participant. A compositor close
//! request turns the window into an observable unsaved-work prompt; pressing S
//! releases the inhibitor, approves the query and end phases, and closes only
//! after the session manager has sent EndSession.

#[allow(dead_code, unused_imports, unused_macros)]
mod fixture_probe;

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::dbus::{Connection as BusConnection, Message, MessageKind, Value};
use smithay_client_toolkit::{
    output::OutputState,
    registry::RegistryState,
    seat::{keyboard::KeyEvent, Capability, SeatState},
    shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
    shm::{slot::SlotPool, Shm},
};
use wayland_client::{
    protocol::{wl_keyboard, wl_seat, wl_surface},
    Connection, QueueHandle,
};

use crate::fixture_probe::probe_support;

const WIDTH: i32 = 520;
const HEIGHT: i32 = 300;
const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INHIBIT: &str = "org.freedesktop.portal.Inhibit";
const PORTAL_REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION_NAME: &str = "org.gnome.SessionManager";
const SESSION_PATH: &str = "/org/gnome/SessionManager";
const SESSION_INTERFACE: &str = "org.gnome.SessionManager";
const CLIENT_INTERFACE: &str = "org.gnome.SessionManager.ClientPrivate";
const DBUS_TIMEOUT: Duration = Duration::from_secs(20);
const BUS_REPLY: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.shutdown_bus_reply");
const LOOP_STEP: Duration = Duration::from_millis(10);
const NORMAL_COLOR: [u8; 4] = [42, 78, 126, 255];
const PROMPT_COLOR: [u8; 4] = [198, 84, 36, 255];

struct Probe {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    state_directory: PathBuf,
    approved: Arc<AtomicBool>,
    configured_size: (i32, i32),
    scale: i32,
    configured: bool,
    prompt: bool,
    dirty: bool,
}

impl Probe {
    fn draw(&mut self) -> Result<()> {
        let color = if self.prompt {
            PROMPT_COLOR
        } else {
            NORMAL_COLOR
        };
        probe_support::draw_solid_window(
            &mut self.pool,
            &self.window,
            self.configured_size,
            Some(self.scale),
            probe_support::rgba_to_bgra(color),
            "shutdown-probe frame",
        )?;
        self.dirty = false;
        Ok(())
    }
}

impl probe_support::ProbeCompositor for Probe {
    fn on_scale_factor(&mut self, _: &wl_surface::WlSurface, factor: i32) {
        let factor = factor.clamp(1, 8);
        if factor != self.scale {
            self.scale = factor;
            self.dirty = true;
        }
    }
}

impl WindowHandler for Probe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        if !self.prompt {
            self.prompt = true;
            self.dirty = true;
            self.window
                .set_title("Unsaved work — press S to save and close");
            let _ = write_marker(&self.state_directory, "close-requested", "unsaved\n");
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        self.configured_size = probe_support::configured_size(&configure, WIDTH, HEIGHT);
        self.configured = true;
        self.dirty = true;
    }
}

impl probe_support::ProbeSeat for Probe {
    fn on_new_capability(
        &mut self,
        queue: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(queue, &seat, None).ok();
        }
    }

    fn on_remove_capability(&mut self, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
        }
    }
}

impl probe_support::ProbeKeyboard for Probe {
    fn on_press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: u32, event: KeyEvent) {
        if self.prompt
            && event
                .keysym
                .key_char()
                .is_some_and(|character| character.eq_ignore_ascii_case(&'s'))
        {
            self.approved.store(true, Ordering::Release);
            let _ = write_marker(&self.state_directory, "save-chosen", "save\n");
        }
    }
}

fixture_probe::impl_compositor_handler!(Probe);
fixture_probe::impl_seat_handler!(Probe);
fixture_probe::impl_keyboard_handler!(Probe);
fixture_probe::impl_probe_registry!(Probe; shm; OutputState, SeatState);

fn write_marker(directory: &Path, name: &str, contents: &str) -> Result<()> {
    probe_support::write_marker(directory, name, contents, "shutdown-probe")
}

fn bus_socket() -> Result<PathBuf> {
    probe_support::session_bus_socket("the shutdown probe")
}

fn call_reply(connection: &mut BusConnection, call: Message) -> Result<Message> {
    let serial = connection.send(call)?;
    let deadline = BUS_REPLY.deadline(DBUS_TIMEOUT);
    while !BUS_REPLY.expired(deadline) {
        connection.flush()?;
        for message in connection.receive()? {
            if message.reply_serial == Some(serial) {
                ensure!(
                    message.kind != MessageKind::Error,
                    "private bus call failed as {:?}",
                    message.error_name
                );
                return Ok(message);
            }
        }
        connection.wait(Some(LOOP_STEP));
    }
    bail!("private bus call timed out")
}

fn send_response(connection: &mut BusConnection, client_path: &str, approved: bool) -> Result<()> {
    connection.send(
        Message::call(
            SESSION_NAME,
            client_path,
            CLIENT_INTERFACE,
            "EndSessionResponse",
        )
        .with_body(vec![Value::Bool(approved), Value::Str(String::new())]),
    )?;
    connection.flush()
}

fn run_bus_actor(
    directory: PathBuf,
    approved: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    // SAFETY: getuid always succeeds and reads no caller-provided memory.
    let uid = unsafe { libc::getuid() };
    let mut connection = BusConnection::open(&bus_socket()?, uid)?;
    let options = Value::Array {
        element: "{sv}".to_owned(),
        items: vec![
            Value::DictEntry(
                Box::new(Value::Str("handle_token".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str(
                    "shutdown_probe".to_owned(),
                )))),
            ),
            Value::DictEntry(
                Box::new(Value::Str("reason".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str(
                    "Unsaved work".to_owned(),
                )))),
            ),
        ],
    };
    let inhibitor = call_reply(
        &mut connection,
        Message::call(PORTAL_NAME, PORTAL_PATH, PORTAL_INHIBIT, "Inhibit").with_body(vec![
            Value::Str(String::new()),
            Value::Uint32(1),
            options,
        ]),
    )?;
    let request_path = inhibitor
        .body
        .first()
        .and_then(Value::as_str)
        .context("portal Inhibit returned no request handle")?
        .to_owned();
    let registration = call_reply(
        &mut connection,
        Message::call(
            SESSION_NAME,
            SESSION_PATH,
            SESSION_INTERFACE,
            "RegisterClient",
        )
        .with_body(vec![
            Value::Str("shutdown-probe".to_owned()),
            Value::Str(String::new()),
        ]),
    )?;
    let client_path = registration
        .body
        .first()
        .and_then(Value::as_str)
        .context("RegisterClient returned no client object")?
        .to_owned();
    write_marker(
        &directory,
        "inhibitor-ready",
        "portal and session manager\n",
    )?;

    let mut portal_closed = false;
    let mut query_rejected = false;
    while !stop.load(Ordering::Acquire) {
        let now_approved = approved.load(Ordering::Acquire);
        if now_approved && !portal_closed {
            connection.send(Message::call(
                PORTAL_NAME,
                &request_path,
                PORTAL_REQUEST,
                "Close",
            ))?;
            portal_closed = true;
            if query_rejected {
                send_response(&mut connection, &client_path, true)?;
                query_rejected = false;
            }
        }
        connection.flush()?;
        for message in connection.receive()? {
            if message.kind != MessageKind::Signal
                || message.path.as_deref() != Some(client_path.as_str())
                || message.interface.as_deref() != Some(CLIENT_INTERFACE)
            {
                continue;
            }
            match message.member.as_deref() {
                Some("QueryEndSession") => {
                    let accepted = approved.load(Ordering::Acquire);
                    send_response(&mut connection, &client_path, accepted)?;
                    query_rejected = !accepted;
                    write_marker(
                        &directory,
                        if accepted {
                            "query-approved"
                        } else {
                            "query-rejected"
                        },
                        if accepted { "yes\n" } else { "not yet\n" },
                    )?;
                }
                Some("EndSession") => {
                    let accepted = approved.load(Ordering::Acquire);
                    send_response(&mut connection, &client_path, accepted)?;
                    if accepted {
                        write_marker(&directory, "end-approved", "yes\n")?;
                    }
                }
                Some("CancelEndSession") => {
                    query_rejected = false;
                    write_marker(&directory, "cancelled", "cancelled\n")?;
                }
                _ => {}
            }
        }
        connection.wait(Some(LOOP_STEP));
    }
    Ok(())
}

fn arguments() -> Result<PathBuf> {
    let mut arguments = std::env::args_os().skip(1);
    ensure!(
        arguments.next().as_deref() == Some(std::ffi::OsStr::new("--state-directory")),
        "usage: seeddesk-shutdown-probe --state-directory PATH"
    );
    let directory = PathBuf::from(arguments.next().context("missing state directory")?);
    ensure!(arguments.next().is_none(), "unexpected extra argument");
    probe_support::ensure_state_directory(&directory, "shutdown-probe")?;
    Ok(directory)
}

fn main() -> Result<()> {
    if std::env::args_os().skip(1).eq(["--seeddesk-build-id"]) {
        println!("{}", seeddesk::build_id());
        return Ok(());
    }
    let state_directory = arguments()?;
    let approved = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let actor_directory = state_directory.clone();
    let actor_approved = Arc::clone(&approved);
    let actor_stop = Arc::clone(&stop);
    let actor = thread::spawn(move || {
        let result = run_bus_actor(actor_directory.clone(), actor_approved, actor_stop);
        if let Err(error) = &result {
            let _ = write_marker(&actor_directory, "bus-error", &format!("{error:#}\n"));
        }
        result
    });

    let mut wl = probe_support::WaylandLoop::<Probe>::connect("shutdown probe")?;
    let (compositor, shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "the shutdown probe")?;
    let window = probe_support::create_probe_window(
        &compositor,
        &shell,
        &wl.queue,
        WindowDecorations::RequestServer,
        "Shutdown probe — unsaved document",
        Some("org.seeddesk.ShutdownProbe"),
        (320, 180),
    );
    let pool = SlotPool::new(usize::try_from(WIDTH * HEIGHT * 4).unwrap_or(0), &shm)?;
    let mut state = Probe {
        registry_state: RegistryState::new(&wl.globals),
        seat_state: SeatState::new(&wl.globals, &wl.queue),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        shm,
        pool,
        window,
        keyboard: None,
        state_directory: state_directory.clone(),
        approved,
        configured_size: (WIDTH, HEIGHT),
        scale: 1,
        configured: false,
        prompt: false,
        dirty: false,
    };

    while !state_directory.join("end-approved").exists() {
        if state_directory.join("bus-error").exists() {
            bail!("shutdown-probe private-bus actor failed")
        }
        wl.event_loop.dispatch(LOOP_STEP, &mut state)?;
        if state.configured && state.dirty {
            state.draw()?;
        }
    }
    stop.store(true, Ordering::Release);
    actor
        .join()
        .map_err(|_| anyhow::anyhow!("shutdown-probe private-bus actor panicked"))??;
    write_marker(&state_directory, "closed", "closed after agreement\n")?;
    Ok(())
}
