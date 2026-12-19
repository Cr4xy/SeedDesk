//! VM activation/focus-policy probe launched from a desktop entry; passes keyboard-serial
//! activation tokens to targets including a D-Bus single-instance service. Marker files expose only
//! bounded state and token values never enter SeedDesk diagnostics.

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::dbus::{
    Connection as BusConnection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
};
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    compositor::CompositorState,
    output::OutputState,
    reexports::calloop::LoopHandle,
    registry::RegistryState,
    seat::{keyboard::KeyEvent, Capability, SeatState},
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
    protocol::{wl_keyboard, wl_seat, wl_surface},
    Connection, QueueHandle,
};

use crate::fixture_probe::{self, probe_support};

const SOURCE_APP_ID: &str = "org.seeddesk.ActivationSource";
const DBUS_APP_ID: &str = "org.seeddesk.ActivationTarget";
const DBUS_APP_PATH: &str = "/org/seeddesk/ActivationTarget";
const APPLICATION_INTERFACE: &str = "org.freedesktop.Application";
const LOOP_STEP: Duration = Duration::from_millis(20);
const BUS_TIMEOUT: Duration = Duration::from_secs(20);
const WINDOW_CONFIGURE: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.activation_configure");
const WINDOW_WIDTH: i32 = 460;
const WINDOW_HEIGHT: i32 = 280;
const DIALOG_WIDTH: i32 = 320;
const DIALOG_HEIGHT: i32 = 180;
const MAX_COMMANDS: usize = 16;
const MAX_TOKEN_BYTES: usize = 512;
const OPEN_HELPER_ENVIRONMENT: &str = "SEEDDESK_OPEN_HELPER";
const OPEN_RESOURCE_ARGUMENT: &str = "--seeddesk-open-resource";
const SOURCE_COLOR: [u8; 4] = [45, 91, 150, 255];
const BACKGROUND_COLOR: [u8; 4] = [155, 61, 54, 255];
const DBUS_COLOR: [u8; 4] = [46, 132, 78, 255];
const DIALOG_COLOR: [u8; 4] = [205, 155, 46, 255];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeKind {
    Source,
    Client,
    Dbus,
}

struct Arguments {
    kind: ProbeKind,
    state_directory: PathBuf,
    marker: String,
    app_id: String,
}

fn arguments() -> Result<Arguments> {
    let mut values = env::args().skip(1);
    let mode = values.next().context("missing activation-probe mode")?;
    let kind = match mode.as_str() {
        "--activation-source" => ProbeKind::Source,
        "--activation-client" => ProbeKind::Client,
        "--activation-dbus-service" => ProbeKind::Dbus,
        _ => bail!("unknown activation-probe mode"),
    };
    ensure!(
        values.next().as_deref() == Some("--state-directory"),
        "missing --state-directory"
    );
    let state_directory = PathBuf::from(values.next().context("missing state directory")?);
    let (marker, app_id) = match kind {
        ProbeKind::Source => ("source".to_owned(), SOURCE_APP_ID.to_owned()),
        ProbeKind::Dbus => ("dbus".to_owned(), DBUS_APP_ID.to_owned()),
        ProbeKind::Client => {
            ensure!(
                values.next().as_deref() == Some("--marker"),
                "missing --marker"
            );
            let marker = values.next().context("missing client marker")?;
            ensure!(valid_identifier(&marker), "invalid client marker");
            ensure!(
                values.next().as_deref() == Some("--app-id"),
                "missing --app-id"
            );
            let app_id = values.next().context("missing client app ID")?;
            ensure!(valid_app_id(&app_id), "invalid client app ID");
            (marker, app_id)
        }
    };
    ensure!(
        values.next().is_none(),
        "unexpected activation-probe argument"
    );
    probe_support::ensure_state_directory(&state_directory, "activation-probe")?;
    Ok(Arguments {
        kind,
        state_directory,
        marker,
        app_id,
    })
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn valid_app_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.contains('.')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_TOKEN_BYTES && !value.chars().any(char::is_control)
}

fn marker_path(directory: &Path, marker: &str, suffix: &str) -> PathBuf {
    directory.join(format!("{marker}-{suffix}"))
}

fn write_marker(directory: &Path, marker: &str, suffix: &str, value: impl AsRef<[u8]>) {
    let _ = seeddesk_atomic_file::write(marker_path(directory, marker, suffix), value);
}

/// Reads a command file whole and leaves empty files unconsumed so a non-atomic writer only costs a
/// retry rather than losing the command.
fn take_command(directory: &Path, marker: &str, suffix: &str) -> Option<Vec<u8>> {
    let path = marker_path(directory, marker, suffix);
    let value = fs::read(&path).ok()?;
    if value.is_empty() {
        return None;
    }
    let _ = fs::remove_file(path);
    Some(value)
}

#[derive(Debug)]
struct ProbeActivationRequest {
    directory: PathBuf,
    marker: String,
    number: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusedSurface {
    None,
    Main,
    Dialog,
}

struct Probe {
    kind: ProbeKind,
    marker: String,
    app_id: String,
    state_directory: PathBuf,
    connection: Connection,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    shell: XdgShell,
    activation: ActivationState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    dialog: Option<Window>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    loop_handle: LoopHandle<'static, Self>,
    first_seat: Option<wl_seat::WlSeat>,
    activation_seat: Option<wl_seat::WlSeat>,
    configured_size: (i32, i32),
    dialog_size: (i32, i32),
    scale: i32,
    dialog_scale: i32,
    configured: bool,
    dialog_configured: bool,
    dirty: bool,
    dialog_dirty: bool,
    focused: FocusedSurface,
    focus_count: u32,
    main_key_count: u32,
    dialog_key_count: u32,
    token_count: u32,
    handled_commands: BTreeSet<String>,
    children: Vec<Child>,
    bus_tokens: Option<Receiver<String>>,
    pending_bus_tokens: Vec<String>,
    stop_bus: Option<Arc<AtomicBool>>,
    bus_actor: Option<thread::JoinHandle<Result<()>>>,
    exit: bool,
}

impl Probe {
    fn draw(&mut self) -> Result<()> {
        if self.configured && self.dirty {
            let color = match self.kind {
                ProbeKind::Source => SOURCE_COLOR,
                ProbeKind::Client => BACKGROUND_COLOR,
                ProbeKind::Dbus => DBUS_COLOR,
            };
            probe_support::draw_solid_window(
                &mut self.pool,
                &self.window,
                self.configured_size,
                Some(self.scale),
                probe_support::rgba_to_bgra(color),
                "activation-probe frame",
            )?;
            self.dirty = false;
        }
        if self.dialog_configured && self.dialog_dirty {
            if let Some(dialog) = self.dialog.as_ref() {
                probe_support::draw_solid_window(
                    &mut self.pool,
                    dialog,
                    self.dialog_size,
                    Some(self.dialog_scale),
                    probe_support::rgba_to_bgra(DIALOG_COLOR),
                    "activation-probe frame",
                )?;
            }
            self.dialog_dirty = false;
        }
        Ok(())
    }

    fn note_focus(&mut self, surface: &wl_surface::WlSurface) {
        self.focused = if self.window.wl_surface() == surface {
            FocusedSurface::Main
        } else if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.wl_surface() == surface)
        {
            FocusedSurface::Dialog
        } else {
            FocusedSurface::None
        };
        self.focus_count = self.focus_count.saturating_add(1);
        write_marker(
            &self.state_directory,
            &self.marker,
            "focus-count",
            format!("{}\n", self.focus_count),
        );
        let focused = match self.focused {
            FocusedSurface::Main => "main\n",
            FocusedSurface::Dialog => "dialog\n",
            FocusedSurface::None => "other\n",
        };
        write_marker(
            &self.state_directory,
            &self.marker,
            "focused-surface",
            focused,
        );
    }

    fn note_key(&mut self, connection: &Connection, queue: &QueueHandle<Self>, serial: u32) {
        match self.focused {
            FocusedSurface::Main => {
                self.main_key_count = self.main_key_count.saturating_add(1);
                write_marker(
                    &self.state_directory,
                    &self.marker,
                    "main-key-count",
                    format!("{}\n", self.main_key_count),
                );
            }
            FocusedSurface::Dialog => {
                self.dialog_key_count = self.dialog_key_count.saturating_add(1);
                write_marker(
                    &self.state_directory,
                    &self.marker,
                    "dialog-key-count",
                    format!("{}\n", self.dialog_key_count),
                );
            }
            FocusedSurface::None => return,
        }
        if self.kind != ProbeKind::Source || self.focused != FocusedSurface::Main {
            return;
        }
        let Some(target) = take_command(&self.state_directory, &self.marker, "request-target")
            .and_then(|value| String::from_utf8(value).ok())
            .map(|value| value.trim().to_owned())
            .filter(|value| valid_app_id(value))
        else {
            return;
        };
        let Some(seat) = self.activation_seat.as_ref() else {
            write_marker(
                &self.state_directory,
                &self.marker,
                "token-error",
                b"no seat\n",
            );
            return;
        };
        self.token_count = self.token_count.saturating_add(1);
        self.activation.request_token(
            queue,
            RequestData {
                app_id: Some(target),
                seat_and_serial: Some((seat.clone(), serial)),
                surface: Some(self.window.wl_surface().clone()),
                udata: ProbeActivationRequest {
                    directory: self.state_directory.clone(),
                    marker: self.marker.clone(),
                    number: self.token_count,
                },
            },
        );
        if connection.flush().is_err() {
            write_marker(
                &self.state_directory,
                &self.marker,
                "token-error",
                b"request failed\n",
            );
        }
    }

    fn activate_surface(&self, surface: &wl_surface::WlSurface, token: &str) -> bool {
        if !valid_token(token) {
            return false;
        }
        self.activation.activate::<()>(surface, token.to_owned());
        self.connection.flush().is_ok()
    }

    fn create_dialog(&mut self, queue: &QueueHandle<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let surface = self.compositor.create_surface(queue);
        let dialog = self
            .shell
            .create_window(surface, WindowDecorations::RequestServer, queue);
        dialog.set_title("Activation probe parent-owned dialog");
        dialog.set_app_id(self.app_id.clone());
        dialog.set_parent(Some(&self.window));
        dialog.set_min_size(Some((DIALOG_WIDTH as u32, DIALOG_HEIGHT as u32)));
        dialog.commit();
        self.dialog = Some(dialog);
        self.dialog_configured = false;
        self.dialog_dirty = false;
        write_marker(
            &self.state_directory,
            &self.marker,
            "dialog-created",
            b"created\n",
        );
    }

    fn spawn_client(&mut self, value: &[u8], activation: bool) -> Result<()> {
        let value = std::str::from_utf8(value).context("client command is not UTF-8")?;
        let mut lines = value.lines();
        let token = if activation {
            let token = lines.next().context("client command has no token")?;
            ensure!(valid_token(token), "client command token is invalid");
            Some(token.to_owned())
        } else {
            None
        };
        let marker = lines.next().context("client command has no marker")?;
        let app_id = lines.next().context("client command has no app ID")?;
        ensure!(valid_identifier(marker), "client command marker is invalid");
        ensure!(valid_app_id(app_id), "client command app ID is invalid");
        ensure!(lines.next().is_none(), "client command has extra fields");
        let executable = env::current_exe().context("find activation-probe executable")?;
        let mut command = Command::new(executable);
        command
            .args([
                "--activation-client",
                "--state-directory",
                self.state_directory
                    .to_str()
                    .context("state directory is not UTF-8")?,
                "--marker",
                marker,
                "--app-id",
                app_id,
            ])
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(token) = token {
            command
                .env("XDG_ACTIVATION_TOKEN", &token)
                .env("DESKTOP_STARTUP_ID", &token);
        }
        let child = command.spawn().context("start activation-probe client")?;
        self.children.push(child);
        Ok(())
    }

    fn open_resource(&mut self, value: &[u8]) -> Result<()> {
        let value = std::str::from_utf8(value).context("open command is not UTF-8")?;
        let (token, resource) = value
            .split_once('\n')
            .context("open command has no resource")?;
        ensure!(valid_token(token), "open command token is invalid");
        ensure!(
            !resource.is_empty() && resource.len() <= 4096 && !resource.contains('\n'),
            "open command resource is invalid"
        );
        let helper = env::var_os(OPEN_HELPER_ENVIRONMENT)
            .context("the session resource opener is missing")?;
        let child = Command::new(helper)
            .args([OPEN_RESOURCE_ARGUMENT, resource])
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .env("XDG_ACTIVATION_TOKEN", token)
            .env("DESKTOP_STARTUP_ID", token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("start the session resource opener with activation")?;
        self.children.push(child);
        Ok(())
    }

    fn process_commands(&mut self, queue: &QueueHandle<Self>) -> Result<()> {
        if self.kind == ProbeKind::Source {
            if take_command(&self.state_directory, &self.marker, "show-dialog").is_some() {
                self.create_dialog(queue);
            }
            if let Some(value) =
                take_command(&self.state_directory, &self.marker, "spawn-background")
            {
                self.spawn_client(&value, false)?;
            }
            for index in 1..=MAX_COMMANDS {
                let launch = format!("launch-{index}");
                if let Some(value) = take_command(&self.state_directory, &self.marker, &launch) {
                    self.spawn_client(&value, true)?;
                    write_marker(
                        &self.state_directory,
                        &self.marker,
                        &format!("launch-{index}-sent"),
                        b"sent\n",
                    );
                }
                let open = format!("open-{index}");
                if let Some(value) = take_command(&self.state_directory, &self.marker, &open) {
                    self.open_resource(&value)?;
                    write_marker(
                        &self.state_directory,
                        &self.marker,
                        &format!("open-{index}-sent"),
                        b"sent\n",
                    );
                }
            }
        }

        for index in 1..=MAX_COMMANDS {
            let suffix = format!("activate-{index}");
            if self.handled_commands.contains(&suffix) {
                continue;
            }
            let Some(value) = take_command(&self.state_directory, &self.marker, &suffix) else {
                continue;
            };
            self.handled_commands.insert(suffix);
            let token = String::from_utf8(value).unwrap_or_default();
            let sent = self.activate_surface(self.window.wl_surface(), token.trim());
            write_marker(
                &self.state_directory,
                &self.marker,
                &format!("activate-{index}-sent"),
                if sent { "yes\n" } else { "no\n" },
            );
        }

        if let Some(receiver) = self.bus_tokens.as_ref() {
            while let Ok(token) = receiver.try_recv() {
                self.pending_bus_tokens.push(token);
            }
        }
        if self.configured {
            for token in std::mem::take(&mut self.pending_bus_tokens) {
                let sent = self.activate_surface(self.window.wl_surface(), &token);
                write_marker(
                    &self.state_directory,
                    &self.marker,
                    "platform-activation-sent",
                    if sent { "yes\n" } else { "no\n" },
                );
            }
        }
        self.children
            .retain_mut(|child| child.try_wait().ok().flatten().is_none());
        if marker_path(&self.state_directory, "all", "stop").exists() {
            self.exit = true;
        }
        Ok(())
    }
}

impl probe_support::ProbeCompositor for Probe {
    fn on_scale_factor(&mut self, surface: &wl_surface::WlSurface, factor: i32) {
        let factor = factor.clamp(1, 8);
        if self.window.wl_surface() == surface {
            self.scale = factor;
            self.dirty = true;
        } else if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.wl_surface() == surface)
        {
            self.dialog_scale = factor;
            self.dialog_dirty = true;
        }
    }
}

impl WindowHandler for Probe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.wl_surface() == window.wl_surface())
        {
            self.dialog = None;
            self.dialog_configured = false;
            self.dialog_dirty = false;
            write_marker(
                &self.state_directory,
                &self.marker,
                "dialog-closed",
                b"closed\n",
            );
        } else if self.window.wl_surface() == window.wl_surface() {
            self.exit = true;
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.wl_surface() == window.wl_surface())
        {
            self.dialog_size =
                probe_support::configured_size(&configure, DIALOG_WIDTH, DIALOG_HEIGHT);
            self.dialog_configured = true;
            self.dialog_dirty = true;
            write_marker(
                &self.state_directory,
                &self.marker,
                "dialog-ready",
                b"ready\n",
            );
        } else {
            self.configured_size =
                probe_support::configured_size(&configure, WINDOW_WIDTH, WINDOW_HEIGHT);
            self.configured = true;
            self.dirty = true;
            write_marker(&self.state_directory, &self.marker, "ready", b"ready\n");
        }
    }
}

impl probe_support::ProbeSeat for Probe {
    fn on_new_capability(
        &mut self,
        queue: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        // Like ordinary applications that select their seat at startup, this
        // fixture never adopts a compositor-invented replacement seat.
        if self.first_seat.is_none() {
            self.first_seat = Some(seat.clone());
        }
        if self.first_seat.as_ref() != Some(&seat) {
            return;
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.activation_seat = Some(seat.clone());
            self.keyboard = self
                .seat_state
                .get_keyboard_with_repeat(
                    queue,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    Box::new(|_, _, _| {}),
                )
                .ok();
        }
    }

    fn on_remove_capability(&mut self, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
            self.activation_seat = None;
            self.focused = FocusedSurface::None;
        }
    }
}

impl probe_support::ProbeKeyboard for Probe {
    fn on_key_enter(&mut self, _: &Connection, surface: &wl_surface::WlSurface, _: &[u32]) {
        self.note_focus(surface);
    }

    fn on_key_leave(&mut self, _: &wl_surface::WlSurface) {
        self.focused = FocusedSurface::None;
        write_marker(
            &self.state_directory,
            &self.marker,
            "focused-surface",
            b"none\n",
        );
    }

    fn on_press_key(
        &mut self,
        connection: &Connection,
        queue: &QueueHandle<Self>,
        serial: u32,
        _: KeyEvent,
    ) {
        self.note_key(connection, queue, serial);
    }
}

fixture_probe::impl_compositor_handler!(Probe);
fixture_probe::impl_seat_handler!(Probe);
fixture_probe::impl_keyboard_handler!(Probe);
fixture_probe::impl_probe_registry!(Probe; shm; OutputState, SeatState);

impl ActivationHandler for Probe {
    type RequestUdata = ProbeActivationRequest;

    fn new_token(&mut self, token: String, data: &RequestData<Self::RequestUdata>) {
        let data = &data.udata;
        if valid_token(&token) {
            write_marker(
                &data.directory,
                &data.marker,
                &format!("token-{}", data.number),
                token,
            );
        } else {
            write_marker(
                &data.directory,
                &data.marker,
                "token-error",
                b"request failed\n",
            );
        }
    }
}

fn bus_socket() -> Result<PathBuf> {
    probe_support::session_bus_socket("the activation service")
}

fn request_bus_name(connection: &mut BusConnection) -> Result<()> {
    let serial = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
            .with_body(vec![Value::Str(DBUS_APP_ID.to_owned()), Value::Uint32(0)]),
    )?;
    let reply = connection.await_reply(serial)?;
    ensure!(
        reply.kind == MessageKind::MethodReturn && reply.body == vec![Value::Uint32(1)],
        "the activation service could not take its application name"
    );
    Ok(())
}

fn platform_data(message: &Message) -> Option<&Value> {
    match message.member.as_deref()? {
        "Activate" => message.body.first(),
        "Open" => message.body.get(1),
        "ActivateAction" => message.body.get(2),
        _ => None,
    }
}

fn run_bus_actor(
    directory: PathBuf,
    token_sender: Sender<String>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    // SAFETY: getuid always succeeds and reads no caller-provided memory.
    let uid = unsafe { libc::getuid() };
    let mut connection = BusConnection::open(&bus_socket()?, uid)?;
    request_bus_name(&mut connection)?;
    write_marker(&directory, "dbus", "name-owned", b"owned\n");
    let mut activate_count = 0u32;
    let mut open_count = 0u32;
    let mut action_count = 0u32;
    while !stop.load(Ordering::Acquire) {
        connection.flush()?;
        for call in connection.receive()? {
            if call.kind != MessageKind::MethodCall
                || call.path.as_deref() != Some(DBUS_APP_PATH)
                || call.interface.as_deref() != Some(APPLICATION_INTERFACE)
            {
                continue;
            }
            let (suffix, count) = match call.member.as_deref() {
                Some("Activate") => {
                    activate_count = activate_count.saturating_add(1);
                    ("activate-count", activate_count)
                }
                Some("Open") => {
                    open_count = open_count.saturating_add(1);
                    ("open-count", open_count)
                }
                Some("ActivateAction") => {
                    action_count = action_count.saturating_add(1);
                    ("action-count", action_count)
                }
                _ => continue,
            };
            let token = platform_data(&call)
                .and_then(|data| data.entry("activation-token"))
                .and_then(Value::as_str)
                .filter(|token| valid_token(token));
            write_marker(&directory, "dbus", suffix, format!("{count}\n"));
            write_marker(
                &directory,
                "dbus",
                "platform-token",
                if token.is_some() {
                    "present\n"
                } else {
                    "absent\n"
                },
            );
            if let Some(token) = token {
                let _ = token_sender.send(token.to_owned());
            }
            if call.expects_reply() {
                connection.send(Message::reply_to(&call, Vec::new()))?;
            }
        }
        connection.wait(Some(LOOP_STEP));
    }
    Ok(())
}

fn take_startup_activation(directory: &Path, marker: &str) -> Option<String> {
    let token = env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| valid_token(token));
    let startup = env::var("DESKTOP_STARTUP_ID")
        .ok()
        .filter(|value| valid_token(value));
    env::remove_var("XDG_ACTIVATION_TOKEN");
    env::remove_var("DESKTOP_STARTUP_ID");
    write_marker(
        directory,
        marker,
        "startup-token",
        if token.is_some() {
            "present\n"
        } else {
            "absent\n"
        },
    );
    write_marker(
        directory,
        marker,
        "startup-id-matches",
        if token.is_some() && token == startup {
            "yes\n"
        } else {
            "no\n"
        },
    );
    write_marker(
        directory,
        marker,
        "environment-scrubbed",
        if env::var_os("XDG_ACTIVATION_TOKEN").is_none()
            && env::var_os("DESKTOP_STARTUP_ID").is_none()
        {
            "yes\n"
        } else {
            "no\n"
        },
    );
    token
}

pub fn run() -> Result<()> {
    let arguments = arguments()?;
    let startup_token = take_startup_activation(&arguments.state_directory, &arguments.marker);
    write_marker(
        &arguments.state_directory,
        &arguments.marker,
        "pid",
        format!("{}\n", std::process::id()),
    );

    let (token_sender, token_receiver) = mpsc::channel();
    let (bus_tokens, stop_bus, bus_actor) = if arguments.kind == ProbeKind::Dbus {
        let stop = Arc::new(AtomicBool::new(false));
        let actor_directory = arguments.state_directory.clone();
        let actor_stop = Arc::clone(&stop);
        let actor = thread::spawn(move || {
            let result = run_bus_actor(actor_directory.clone(), token_sender, actor_stop);
            if let Err(error) = &result {
                write_marker(
                    &actor_directory,
                    "dbus",
                    "bus-error",
                    format!("{error:#}\n"),
                );
            }
            result
        });
        (Some(token_receiver), Some(stop), Some(actor))
    } else {
        (None, None, None)
    };

    let mut wl = probe_support::WaylandLoop::<Probe>::connect("activation probe")?;
    let (compositor, shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "the activation probe")?;
    let activation = ActivationState::bind(&wl.globals, &wl.queue)?;
    // The main and parent-owned dialog can both have a live buffer while the
    // compositor is presenting them.
    let pool = SlotPool::new(4 * 1024 * 1024, &shm)?;
    let window = probe_support::create_probe_window(
        &compositor,
        &shell,
        &wl.queue,
        WindowDecorations::RequestServer,
        match arguments.kind {
            ProbeKind::Source => "Activation source",
            ProbeKind::Client => "Background activation probe",
            ProbeKind::Dbus => "D-Bus activation target",
        },
        Some(&arguments.app_id),
        (WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    // Activate before first configure/buffer so the VM tests pre-map token redemption.
    if let Some(token) = startup_token.as_deref() {
        activation.activate::<()>(window.wl_surface(), token.to_owned());
        let sent = wl.connection.flush().is_ok();
        write_marker(
            &arguments.state_directory,
            &arguments.marker,
            "startup-activation-sent",
            if sent { "yes\n" } else { "no\n" },
        );
    }

    let mut state = Probe {
        kind: arguments.kind,
        marker: arguments.marker,
        app_id: arguments.app_id,
        state_directory: arguments.state_directory.clone(),
        connection: wl.connection.clone(),
        registry_state: RegistryState::new(&wl.globals),
        seat_state: SeatState::new(&wl.globals, &wl.queue),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        compositor,
        shell,
        activation,
        shm,
        pool,
        window,
        dialog: None,
        keyboard: None,
        loop_handle: wl.event_loop.handle(),
        first_seat: None,
        activation_seat: None,
        configured_size: (WINDOW_WIDTH, WINDOW_HEIGHT),
        dialog_size: (DIALOG_WIDTH, DIALOG_HEIGHT),
        scale: 1,
        dialog_scale: 1,
        configured: false,
        dialog_configured: false,
        dirty: false,
        dialog_dirty: false,
        focused: FocusedSurface::None,
        focus_count: 0,
        main_key_count: 0,
        dialog_key_count: 0,
        token_count: 0,
        handled_commands: BTreeSet::new(),
        children: Vec::new(),
        bus_tokens,
        pending_bus_tokens: Vec::new(),
        stop_bus,
        bus_actor,
        exit: false,
    };
    let deadline = WINDOW_CONFIGURE.deadline(BUS_TIMEOUT);
    while !state.exit {
        if marker_path(&state.state_directory, &state.marker, "bus-error").exists() {
            bail!("activation-probe D-Bus actor failed");
        }
        wl.event_loop.dispatch(LOOP_STEP, &mut state)?;
        state.draw()?;
        state.process_commands(&wl.queue)?;
        if !state.configured && WINDOW_CONFIGURE.expired(deadline) {
            bail!("activation-probe window was never configured");
        }
    }
    if let Some(stop) = state.stop_bus.take() {
        stop.store(true, Ordering::Release);
    }
    if let Some(actor) = state.bus_actor.take() {
        actor
            .join()
            .map_err(|_| anyhow::anyhow!("activation-probe bus actor panicked"))??;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_probe_identifiers_and_tokens_are_bounded() {
        assert!(valid_identifier("background-2"));
        assert!(!valid_identifier("../background"));
        assert!(valid_app_id(DBUS_APP_ID));
        assert!(!valid_app_id("no-dot"));
        assert!(valid_token("opaque-proof"));
        assert!(!valid_token("bad\nproof"));
        assert!(!valid_token(&"x".repeat(MAX_TOKEN_BYTES + 1)));
    }

    #[test]
    fn platform_data_is_taken_from_each_standard_application_method() {
        let data = Value::Array {
            element: "{sv}".to_owned(),
            items: vec![Value::DictEntry(
                Box::new(Value::Str("activation-token".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str("proof".to_owned())))),
            )],
        };
        let activate = Message::call(
            DBUS_APP_ID,
            DBUS_APP_PATH,
            APPLICATION_INTERFACE,
            "Activate",
        )
        .with_body(vec![data.clone()]);
        let open = Message::call(DBUS_APP_ID, DBUS_APP_PATH, APPLICATION_INTERFACE, "Open")
            .with_body(vec![
                Value::Array {
                    element: "s".to_owned(),
                    items: vec![Value::Str("file:///tmp/example".to_owned())],
                },
                data.clone(),
            ]);
        let action = Message::call(
            DBUS_APP_ID,
            DBUS_APP_PATH,
            APPLICATION_INTERFACE,
            "ActivateAction",
        )
        .with_body(vec![
            Value::Str("new-window".to_owned()),
            Value::Array {
                element: "v".to_owned(),
                items: Vec::new(),
            },
            data,
        ]);
        for message in [&activate, &open, &action] {
            assert_eq!(
                platform_data(message)
                    .and_then(|data| data.entry("activation-token"))
                    .and_then(Value::as_str),
                Some("proof")
            );
        }
    }
}
