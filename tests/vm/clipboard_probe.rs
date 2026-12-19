//! Wayland clipboard probe: write mode drops its temporary toplevel and serves bytes until retained
//! by the compositor (crossing Xwayland for X clients). Read mode records ReadEvidence because
//! Wayland selections require keyboard focus, which SeedDesk withholds while another window holds
//! focus.

use std::{
    fs,
    io::{Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use smithay_client_toolkit::{
    data_device_manager::{
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{CopyPasteSource, DataSourceHandler},
        DataDeviceManagerState, WritePipe,
    },
    output::OutputState,
    registry::RegistryState,
    seat::{keyboard::KeyEvent, Capability, SeatState},
    shell::{
        xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm},
};
use wayland_client::{
    protocol::{
        wl_callback, wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
        wl_data_source::WlDataSource, wl_keyboard::WlKeyboard, wl_seat::WlSeat, wl_surface,
    },
    Connection, Dispatch, QueueHandle,
};

use crate::fixture_probe::{self, probe_support};

const WINDOW_WIDTH: i32 = 160;
const WINDOW_HEIGHT: i32 = 80;
const MAX_BYTES: usize = 24 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REPORTED_MIME_TYPES: usize = 16;
const MAX_REPORTED_MIME_BYTES: usize = 128;
const CLIPBOARD_READ: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.clipboard_read");
const MIME_TYPES: &[&str] = &[
    "text/plain;charset=utf-8",
    "text/plain",
    "text/html",
    "text/uri-list",
    "application/json",
    "image/png",
    "application/octet-stream",
];

enum Mode {
    Write {
        mime_type: String,
        payload: Vec<u8>,
        state_directory: PathBuf,
    },
    Read {
        mime_types: Vec<String>,
        max_bytes: usize,
        /// Where a caller that hands the keyboard over watches the read: its
        /// `mapped` and `focused` markers, and `result.json` once it ends. A
        /// caller that names none reads the answer on standard output.
        state_directory: Option<PathBuf>,
    },
}

impl Mode {
    fn is_write(&self) -> bool {
        matches!(self, Self::Write { .. })
    }

    fn state_directory(&self) -> Option<&PathBuf> {
        match self {
            Self::Write {
                state_directory, ..
            } => Some(state_directory),
            Self::Read {
                state_directory, ..
            } => state_directory.as_ref(),
        }
    }
}

#[derive(Serialize)]
struct ReadReport {
    mime_type: String,
    offered_mime_types: Vec<String>,
    data_base64: String,
    truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
struct ReadEvidence {
    keyboard: bool,
    data_device: bool,
    mapped: bool,
    keyboard_enters: u32,
    focused: bool,
    selection_events: u32,
    selection_offers: u32,
    clipboard_empty: bool,
    offered_mime_types: Vec<String>,
}

impl ReadEvidence {
    fn selection(&mut self, offered: Option<&[String]>) {
        self.selection_events = self.selection_events.saturating_add(1);
        self.clipboard_empty = offered.is_none();
        self.offered_mime_types = offered.map(reported_mime_types).unwrap_or_default();
        if offered.is_some() {
            self.selection_offers = self.selection_offers.saturating_add(1);
        }
    }

    fn offered(&self) -> String {
        if self.offered_mime_types.is_empty() {
            "nothing".to_owned()
        } else {
            self.offered_mime_types.join(", ")
        }
    }

    fn seen(&self) -> String {
        format!(
            "keyboard entries {}, selection events {}, offers {}",
            self.keyboard_enters, self.selection_events, self.selection_offers
        )
    }

    fn explain(&self) -> String {
        let cause = if !self.keyboard || !self.data_device {
            format!(
                "the seat gave it {}",
                match (self.keyboard, self.data_device) {
                    (false, false) => "neither a keyboard nor a data device",
                    (false, true) => "no keyboard",
                    _ => "no data device",
                }
            )
        } else if !self.mapped {
            "its window never drew".to_owned()
        } else if self.keyboard_enters == 0 {
            "its window never held the keyboard, and the desktop offers a selection only to \
             the client holding it; SeedDesk gives a window nobody launched the keyboard only \
             while no other window holds it"
                .to_owned()
        } else if self.selection_events == 0 {
            "its window held the keyboard, but the desktop sent it no selection".to_owned()
        } else if self.clipboard_empty {
            "the desktop said the clipboard is empty".to_owned()
        } else {
            format!("the desktop offered {}", self.offered())
        };
        format!("{cause}; {}", self.seen())
    }
}

fn reported_mime_types(offered: &[String]) -> Vec<String> {
    offered
        .iter()
        .take(MAX_REPORTED_MIME_TYPES)
        .map(|mime| {
            let name = mime
                .chars()
                .map(|character| {
                    if character.is_control() {
                        '\u{fffd}'
                    } else {
                        character
                    }
                })
                .collect::<String>();
            probe_support::bounded_utf8(&name, MAX_REPORTED_MIME_BYTES).to_owned()
        })
        .collect()
}

#[derive(Serialize)]
struct ReadResult<'a> {
    report: Option<&'a ReadReport>,
    failure: Option<&'a str>,
    evidence: &'a ReadEvidence,
}

struct ClipboardProbe {
    mode: Mode,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Option<Window>,
    window_surface: wl_surface::WlSurface,
    data_device_manager: DataDeviceManagerState,
    data_device: Option<DataDevice>,
    keyboard: Option<WlKeyboard>,
    source: Option<CopyPasteSource>,
    configured_size: Option<(i32, i32)>,
    needs_draw: bool,
    mapped: bool,
    focused: bool,
    selection_device: Option<WlDataDevice>,
    withdrawal_confirmed: bool,
    selection_cancelled: bool,
    window_withdrawn: bool,
    read_report: Option<ReadReport>,
    read_deadline: Instant,
    evidence: ReadEvidence,
    exit: bool,
    failure: Option<String>,
}

#[derive(Clone, Copy)]
enum ClipboardFence {
    Selection,
    Withdrawn,
}

impl Dispatch<wl_callback::WlCallback, ClipboardFence> for ClipboardProbe {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        fence: &ClipboardFence,
        connection: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match fence {
            ClipboardFence::Selection => {
                // Use async sync instead of blocking roundtrip so Send events keep dispatching.
                state.window_withdrawn = true;
                drop(state.window.take());
                connection.display().sync(queue, ClipboardFence::Withdrawn);
            }
            ClipboardFence::Withdrawn => {
                state.withdrawal_confirmed = true;
                state.finish_withdrawal();
            }
        }
    }
}

impl ClipboardProbe {
    fn finish_withdrawal(&mut self) {
        // The compositor must have removed the role and returned the
        // keyboard before the next VM operation can start typing.
        if self.window_withdrawn && self.withdrawal_confirmed && !self.focused {
            self.marker("selected");
            if self.selection_cancelled {
                self.exit = true;
            }
        }
    }

    fn fail(&mut self, error: impl std::fmt::Display) {
        if self.failure.is_none() {
            self.failure = Some(error.to_string());
        }
        self.exit = true;
    }

    fn marker(&mut self, name: &str) {
        let Some(state_directory) = self.mode.state_directory() else {
            return;
        };
        if let Err(error) = seeddesk_atomic_file::write(state_directory.join(name), b"ready\n") {
            self.fail(format!("write clipboard state marker: {error}"));
        }
    }

    fn draw(&mut self) {
        if !self.needs_draw {
            return;
        }
        let Some(size) = self.configured_size else {
            return;
        };
        let Some(window) = self.window.clone() else {
            return;
        };
        if let Err(error) = probe_support::draw_solid_window(
            &mut self.pool,
            &window,
            size,
            None,
            [56, 92, 160, 255],
            "clipboard window",
        ) {
            self.fail(format!("{error:#}"));
            return;
        }
        self.needs_draw = false;
        if !self.mapped {
            self.mapped = true;
            self.evidence.mapped = true;
            self.marker("mapped");
        }
    }

    fn take_selection(&mut self, connection: &Connection, queue: &QueueHandle<Self>, serial: u32) {
        if !self.mode.is_write() || self.source.is_some() {
            return;
        }
        let Some(device) = self.data_device.as_ref() else {
            self.fail("the clipboard source has no Wayland data device");
            return;
        };
        let Mode::Write { mime_type, .. } = &self.mode else {
            return;
        };
        let source = self
            .data_device_manager
            .create_copy_paste_source(queue, vec![mime_type.clone()]);
        source.set_selection(device, serial);
        self.source = Some(source);
        connection.display().sync(queue, ClipboardFence::Selection);
    }

    fn read_selection(&mut self, connection: &Connection, device: &WlDataDevice) {
        // Queued calloop events after exit=true can re-enter with a destroyed offer; don't
        // overwrite the report.
        if self.exit {
            return;
        }
        let Mode::Read {
            mime_types,
            max_bytes,
            ..
        } = &self.mode
        else {
            return;
        };
        let Some(data_device) = self
            .data_device
            .as_ref()
            .filter(|candidate| candidate.inner() == device)
        else {
            return;
        };
        // Both the keyboard and the desktop's answer about the selection are
        // here, so no offer is the answer itself: the clipboard is empty.
        let Some(offer) = data_device.data().selection_offer() else {
            self.fail(format!(
                "the clipboard is empty: the desktop offered this focused client no selection; {}",
                self.evidence.seen()
            ));
            return;
        };
        let offered_mime_types = offer.with_mime_types(|offered| {
            MIME_TYPES
                .iter()
                .filter(|mime| offered.iter().any(|candidate| candidate == **mime))
                .map(|mime| (*mime).to_owned())
                .collect::<Vec<_>>()
        });
        let chosen = mime_types
            .iter()
            .find(|wanted| offered_mime_types.contains(wanted))
            .cloned();
        let Some(mime_type) = chosen else {
            self.fail(format!(
                "the clipboard offers none of the requested MIME types; it offers {}",
                self.evidence.offered()
            ));
            offer.destroy();
            return;
        };
        let pipe = match offer.receive(mime_type.clone()) {
            Ok(pipe) => pipe,
            Err(error) => {
                self.fail(format!("request clipboard bytes: {error}"));
                offer.destroy();
                return;
            }
        };
        if let Err(error) = connection.flush() {
            self.fail(format!("flush the clipboard receive request: {error}"));
            offer.destroy();
            return;
        }
        let report = bounded_read_report(
            mime_type,
            offered_mime_types,
            pipe,
            *max_bytes,
            self.read_deadline,
        );
        offer.destroy();
        match report {
            Ok(report) => self.read_report = Some(report),
            Err(error) => {
                self.fail(format!("read clipboard bytes: {error}"));
                return;
            }
        }
        self.exit = true;
    }
}

impl WindowHandler for ClipboardProbe {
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
        self.configured_size = Some(probe_support::configured_size(
            &configure,
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
        ));
        self.needs_draw = true;
    }
}

impl probe_support::ProbeSeat for ClipboardProbe {
    fn on_new_capability(
        &mut self,
        queue: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat_state.get_keyboard(queue, &seat, None) {
                Ok(keyboard) => {
                    self.keyboard = Some(keyboard);
                    self.evidence.keyboard = true;
                }
                Err(error) => self.fail(format!("bind clipboard keyboard: {error}")),
            }
        }
        if self.data_device.is_none() {
            self.data_device = Some(self.data_device_manager.get_data_device(queue, &seat));
            self.evidence.data_device = true;
        }
    }

    fn on_remove_capability(&mut self, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
        }
    }

    fn on_remove_seat(&mut self) {
        self.data_device = None;
        self.selection_device = None;
    }
}

impl probe_support::ProbeKeyboard for ClipboardProbe {
    fn on_key_enter(
        &mut self,
        connection: &Connection,
        surface: &wl_surface::WlSurface,
        _: &[u32],
    ) {
        if surface == &self.window_surface {
            self.focused = true;
            self.evidence.keyboard_enters = self.evidence.keyboard_enters.saturating_add(1);
            self.marker("focused");
            if let Some(device) = self.selection_device.clone() {
                self.read_selection(connection, &device);
            }
        }
    }

    fn on_key_leave(&mut self, surface: &wl_surface::WlSurface) {
        if surface == &self.window_surface {
            self.focused = false;
            self.finish_withdrawal();
        }
    }

    fn on_press_key(
        &mut self,
        connection: &Connection,
        queue: &QueueHandle<Self>,
        serial: u32,
        _: KeyEvent,
    ) {
        self.take_selection(connection, queue, serial);
    }
}

impl DataDeviceHandler for ClipboardProbe {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataDevice,
        _: f64,
        _: f64,
        _: &wl_surface::WlSurface,
    ) {
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, connection: &Connection, _: &QueueHandle<Self>, device: &WlDataDevice) {
        if let Some(data_device) = self
            .data_device
            .as_ref()
            .filter(|candidate| candidate.inner() == device)
        {
            let offer = data_device.data().selection_offer();
            let offered = offer.map(|offer| offer.with_mime_types(<[String]>::to_vec));
            self.evidence.selection(offered.as_deref());
        }
        self.selection_device = Some(device.clone());
        if self.focused {
            self.read_selection(connection, device);
        }
    }
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for ClipboardProbe {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl DataSourceHandler for ClipboardProbe {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        pipe: WritePipe,
    ) {
        let Some(owned) = self.source.as_ref() else {
            return;
        };
        let Mode::Write {
            mime_type, payload, ..
        } = &self.mode
        else {
            return;
        };
        if owned.inner() != source || &mime != mime_type {
            return;
        }
        let payload = payload.clone();
        self.marker("send-started");
        let mut file = fs::File::from(OwnedFd::from(pipe));
        if let Err(error) = file.write_all(&payload) {
            self.fail(format!("serve clipboard bytes: {error}"));
        }
        drop(file);
        self.marker("send-closed");
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self
            .source
            .as_ref()
            .is_some_and(|candidate| candidate.inner() == source)
        {
            // Wait for window withdrawal before exiting on cancel so keyboard focus returns first.
            self.selection_cancelled = true;
            self.finish_withdrawal();
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

fixture_probe::impl_noop_compositor_handler!(ClipboardProbe);
fixture_probe::impl_seat_handler!(ClipboardProbe);
fixture_probe::impl_keyboard_handler!(ClipboardProbe);
fixture_probe::impl_probe_registry!(ClipboardProbe; shm; OutputState, SeatState);

fn allowed_mime(mime: &str) -> Result<()> {
    ensure!(
        MIME_TYPES.contains(&mime),
        "unsupported clipboard MIME type {mime:?}"
    );
    Ok(())
}

fn arguments() -> Result<Mode> {
    let mut arguments = std::env::args().skip(1);
    match arguments.next().as_deref() {
        Some("--clipboard-write") => {
            let mime_type = arguments.next().context("missing clipboard MIME type")?;
            allowed_mime(&mime_type)?;
            ensure!(
                arguments.next().as_deref() == Some("--fixture-path"),
                "missing --fixture-path"
            );
            let fixture_path = arguments.next().context("missing clipboard fixture path")?;
            ensure!(
                arguments.next().as_deref() == Some("--state-directory"),
                "missing --state-directory"
            );
            let state_directory = PathBuf::from(
                arguments
                    .next()
                    .context("missing clipboard state directory")?,
            );
            ensure!(
                arguments.next().is_none(),
                "unexpected clipboard-write argument"
            );
            fs::create_dir_all(&state_directory).context("create clipboard state directory")?;
            let payload = fixture_probe::read_fixture(&fixture_path, MAX_BYTES + 1)?;
            ensure!(
                payload.len() <= MAX_BYTES,
                "clipboard payload exceeds {MAX_BYTES} bytes"
            );
            Ok(Mode::Write {
                mime_type,
                payload,
                state_directory,
            })
        }
        Some("--clipboard-read") => {
            let mut max_bytes = None;
            let mut mime_types = Vec::new();
            let mut state_directory = None;
            while let Some(argument) = arguments.next() {
                match argument.as_str() {
                    "--state-directory" => {
                        ensure!(state_directory.is_none(), "--state-directory was repeated");
                        state_directory = Some(PathBuf::from(
                            arguments
                                .next()
                                .context("missing clipboard state directory")?,
                        ));
                    }
                    "--max-bytes" => {
                        ensure!(max_bytes.is_none(), "--max-bytes was repeated");
                        max_bytes = Some(
                            arguments
                                .next()
                                .context("missing clipboard byte limit")?
                                .parse::<usize>()
                                .context("clipboard byte limit is not a number")?,
                        );
                    }
                    "--mime-type" => {
                        let mime = arguments.next().context("missing requested MIME type")?;
                        allowed_mime(&mime)?;
                        ensure!(
                            !mime_types.contains(&mime),
                            "requested MIME type was repeated"
                        );
                        mime_types.push(mime);
                    }
                    other => bail!("unexpected clipboard-read argument {other:?}"),
                }
            }
            let max_bytes = max_bytes.context("missing --max-bytes")?;
            validate_read_limit(max_bytes)?;
            ensure!(
                !mime_types.is_empty() && mime_types.len() <= 8,
                "requested MIME list is out of range"
            );
            if let Some(state_directory) = &state_directory {
                fs::create_dir_all(state_directory).context("create clipboard state directory")?;
            }
            Ok(Mode::Read {
                mime_types,
                max_bytes,
                state_directory,
            })
        }
        _ => bail!("clipboard helper needs --clipboard-write or --clipboard-read"),
    }
}

// A diagnostic read's caller supplies its evidence ceiling. The small upload
// fixture bound does not limit a real screenshot; one extra byte must fit so
// truncation can still be reported rather than mistaken for EOF.
fn validate_read_limit(max_bytes: usize) -> Result<()> {
    ensure!(
        max_bytes > 0 && max_bytes.checked_add(1).is_some(),
        "clipboard byte limit is out of range"
    );
    Ok(())
}

pub fn run() -> Result<()> {
    let mode = arguments()?;
    let mut wl = probe_support::WaylandLoop::<ClipboardProbe>::connect("clipboard client")?;
    let (compositor, shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "clipboard client")?;
    let data_device_manager = DataDeviceManagerState::bind(&wl.globals, &wl.queue)
        .context("SeedDesk omitted wl_data_device_manager")?;
    let window = probe_support::create_probe_window(
        &compositor,
        &shell,
        &wl.queue,
        WindowDecorations::None,
        "SeedDesk VM clipboard exchange",
        Some("org.seeddesk.VmClipboardExchange"),
        (WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    let window_surface = window.wl_surface().clone();
    let pool = SlotPool::new((WINDOW_WIDTH * WINDOW_HEIGHT * 4) as usize, &shm)
        .context("create clipboard SHM pool")?;
    let reading = matches!(mode, Mode::Read { .. });
    let mut probe = ClipboardProbe {
        mode,
        registry_state: RegistryState::new(&wl.globals),
        seat_state: SeatState::new(&wl.globals, &wl.queue),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        shm,
        pool,
        window: Some(window),
        window_surface,
        data_device_manager,
        data_device: None,
        keyboard: None,
        source: None,
        configured_size: None,
        needs_draw: false,
        mapped: false,
        focused: false,
        selection_device: None,
        withdrawal_confirmed: false,
        selection_cancelled: false,
        window_withdrawn: false,
        read_report: None,
        read_deadline: CLIPBOARD_READ.deadline(READ_TIMEOUT),
        evidence: ReadEvidence::default(),
        exit: false,
        failure: None,
    };
    while !probe.exit && (!reading || !CLIPBOARD_READ.expired(probe.read_deadline)) {
        wl.event_loop
            .dispatch(Duration::from_millis(10), &mut probe)
            .context("dispatch clipboard Wayland events")?;
        probe.draw();
        wl.connection
            .flush()
            .context("flush clipboard Wayland requests")?;
    }
    if !reading {
        if let Some(failure) = probe.failure {
            bail!(failure);
        }
        return Ok(());
    }
    probe.evidence.focused = probe.focused;
    let failure = match (&probe.read_report, probe.failure.take()) {
        (Some(_), _) => None,
        (None, Some(failure)) => Some(failure),
        (None, None) => Some(format!(
            "clipboard read timed out before a requested offer arrived: {}",
            probe.evidence.explain()
        )),
    };
    if let Some(state_directory) = probe.mode.state_directory() {
        let result = ReadResult {
            report: probe.read_report.as_ref(),
            failure: failure.as_deref(),
            evidence: &probe.evidence,
        };
        let encoded = serde_json::to_vec(&result).context("encode clipboard result")?;
        seeddesk_atomic_file::write(state_directory.join("result.json"), encoded)
            .context("write clipboard result")?;
    }
    if let Some(failure) = failure {
        bail!(failure);
    }
    if probe.mode.state_directory().is_none() {
        let report = probe
            .read_report
            .context("the clipboard read ended without a report")?;
        serde_json::to_writer(std::io::stdout(), &report).context("encode clipboard answer")?;
        println!();
    }
    Ok(())
}

/// What a read of one offer reports: at most `max_bytes` of what `reader`
/// holds, and whether it held more. One byte beyond the limit is read only to
/// tell an offer of exactly that length from a longer one.
fn bounded_read_report(
    mime_type: String,
    offered_mime_types: Vec<String>,
    mut reader: impl Read + AsRawFd,
    max_bytes: usize,
    deadline: Instant,
) -> std::io::Result<ReadReport> {
    let descriptor = reader.as_raw_fd();
    // The owner may keep its transfer open without sending any more bytes.
    // Never block inside a Wayland callback, where the outer watchdog cannot
    // run: preserve the pipe's flags and wait only within the read's budget.
    // SAFETY: the reader owns this live descriptor for the entire transfer.
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: F_SETFL changes only this live descriptor's status flags.
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut bytes = Vec::new();
    let limit = max_bytes.saturating_add(1);
    let mut buffer = [0; 4096];
    while bytes.len() < limit {
        let capacity = buffer.len().min(limit - bytes.len());
        match reader.read(&mut buffer[..capacity]) {
            Ok(0) => break,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                let remaining = CLIPBOARD_READ.remaining(deadline);
                if remaining.is_zero() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("clipboard transfer stalled after {} bytes", bytes.len()),
                    ));
                }
                let timeout = remaining.as_nanos().div_ceil(1_000_000);
                let timeout = i32::try_from(timeout).unwrap_or(i32::MAX);
                let mut poll = libc::pollfd {
                    fd: descriptor,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll points to one initialized record and never
                // outlives either that record or the reader's descriptor.
                if unsafe { libc::poll(&mut poll, 1, timeout) } < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    let truncated = bytes.len() > max_bytes;
    bytes.truncate(max_bytes);
    Ok(ReadReport {
        mime_type,
        offered_mime_types,
        data_base64: base64(&bytes),
        truncated,
    })
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(char::from(ALPHABET[usize::from(first >> 2)]));
        encoded.push(char::from(
            ALPHABET[usize::from(((first & 0x03) << 4) | (second >> 4))],
        ));
        encoded.push(if chunk.len() > 1 {
            char::from(ALPHABET[usize::from(((second & 0x0f) << 2) | (third >> 6))])
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            char::from(ALPHABET[usize::from(third & 0x3f)])
        } else {
            '='
        });
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_read_accepts_a_screenshot_ceiling_above_the_upload_fixture_bound() {
        assert!(validate_read_limit(MAX_BYTES + 1).is_ok());
        assert!(validate_read_limit(4 * 1024 * 1024).is_ok());
        assert!(validate_read_limit(0).is_err());
        assert!(validate_read_limit(usize::MAX).is_err());
    }

    #[test]
    fn clipboard_base64_is_canonical_for_text_and_binary() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"\0\xff"), "AP8=");
    }

    #[test]
    fn a_bounded_clipboard_read_reports_truncation_only_past_its_limit() {
        let offered = "X-to-wayland-東京".as_bytes();
        let report = |max_bytes: usize, bytes: &[u8]| {
            let (reader, mut writer) = std::io::pipe().unwrap();
            writer.write_all(bytes).unwrap();
            drop(writer);
            let report = bounded_read_report(
                "text/plain;charset=utf-8".to_owned(),
                vec!["text/plain;charset=utf-8".to_owned()],
                reader,
                max_bytes,
                CLIPBOARD_READ.deadline(READ_TIMEOUT),
            )
            .unwrap();
            serde_json::to_value(report).unwrap()
        };
        let clipped = report(5, offered);
        assert_eq!(clipped["truncated"], true);
        assert_eq!(clipped["data_base64"], base64(b"X-to-"));
        assert_eq!(clipped["data_base64"], "WC10by0=");
        for bound in [offered.len(), offered.len() + 1, 1024] {
            let whole = report(bound, offered);
            assert_eq!(whole["truncated"], false, "bound {bound}");
            assert_eq!(whole["data_base64"], base64(offered), "bound {bound}");
        }
        let exact = report(5, &offered[..5]);
        assert_eq!(exact["truncated"], false);
        assert_eq!(exact["data_base64"], "WC10by0=");
    }

    #[test]
    fn an_open_clipboard_writer_cannot_outlive_the_read_deadline() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"hello").unwrap();
        let error = bounded_read_report(
            "text/plain".to_owned(),
            vec!["text/plain".to_owned()],
            reader,
            1024,
            CLIPBOARD_READ.now(),
        )
        .err()
        .expect("an open writer must time out rather than block");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(
            error.to_string(),
            "clipboard transfer stalled after 5 bytes"
        );
    }

    #[test]
    fn a_closed_clipboard_writer_finishes_without_waiting() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"hello").unwrap();
        drop(writer);
        let report = bounded_read_report(
            "text/plain".to_owned(),
            vec!["text/plain".to_owned()],
            reader,
            1024,
            CLIPBOARD_READ.now(),
        )
        .unwrap();
        assert_eq!(report.data_base64, base64(b"hello"));
        assert!(!report.truncated);
    }

    /// Guards the VM lab failure where Calculator kept keyboard focus and the clipboard so the
    /// probe window was refused focus and received no offer.
    #[test]
    fn a_failed_read_says_which_half_of_a_paste_never_happened() {
        let seated = ReadEvidence {
            keyboard: true,
            data_device: true,
            mapped: true,
            ..ReadEvidence::default()
        };
        let declined = seated.explain();
        assert!(
            declined.starts_with("its window never held the keyboard"),
            "{declined}"
        );
        assert!(
            declined.ends_with("keyboard entries 0, selection events 0, offers 0"),
            "{declined}"
        );

        let mut focused = ReadEvidence {
            keyboard_enters: 1,
            ..seated.clone()
        };
        assert!(focused
            .explain()
            .starts_with("its window held the keyboard, but the desktop sent it no selection"));

        focused.selection(None);
        assert!(focused.clipboard_empty);
        assert!(focused
            .explain()
            .starts_with("the desktop said the clipboard is empty"));

        let calculator =
            ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"].map(str::to_owned);
        focused.selection(Some(calculator.as_slice()));
        assert!(!focused.clipboard_empty);
        assert_eq!(focused.offered_mime_types, calculator);
        assert_eq!(
            focused.explain(),
            "the desktop offered text/plain;charset=utf-8, text/plain, UTF8_STRING; \
             keyboard entries 1, selection events 2, offers 1"
        );

        let unseated = ReadEvidence::default().explain();
        assert!(
            unseated.starts_with("the seat gave it neither a keyboard nor a data device"),
            "{unseated}"
        );
        let undrawn = ReadEvidence {
            mapped: false,
            ..seated
        };
        assert!(undrawn.explain().starts_with("its window never drew"));
    }

    #[test]
    fn reported_offer_names_are_bounded_and_printable() {
        let mut offered = vec![
            "text/\nplain".to_owned(),
            "é".repeat(MAX_REPORTED_MIME_BYTES),
        ];
        offered
            .extend((0..2 * MAX_REPORTED_MIME_TYPES).map(|index| format!("application/x-{index}")));
        let reported = reported_mime_types(&offered);
        assert_eq!(reported.len(), MAX_REPORTED_MIME_TYPES);
        assert_eq!(reported[0], "text/\u{fffd}plain");
        assert!(reported[1].len() <= MAX_REPORTED_MIME_BYTES);
        assert!(reported[1].chars().all(|character| character == 'é'));
        let result = ReadResult {
            report: None,
            failure: Some("why"),
            evidence: &ReadEvidence::default(),
        };
        let encoded = serde_json::to_value(result).unwrap();
        assert_eq!(encoded["report"], serde_json::Value::Null);
        assert_eq!(encoded["evidence"]["keyboard_enters"], 0);
        assert_eq!(
            encoded["evidence"]["offered_mime_types"],
            serde_json::json!([])
        );
    }

    #[test]
    fn clipboard_mime_types_are_a_small_explicit_set() {
        for mime in MIME_TYPES {
            allowed_mime(mime).unwrap();
        }
        assert!(allowed_mime("application/x-unbounded-test").is_err());
    }
}
