//! Never advertises wl_output so test surfaces avoid Task Manager frame-stall reporting.

use crate::events::mpsc;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use seeddesk_core::socket_end::EndOnDrop;
use seeddesk_core::widget_inspection::{
    widget_payload_parts, WidgetInspectionPayload, WidgetSelection,
};

use seeddesk_protocol_clients::{
    host_card::seeddesk_host_card_manager_v1::SeeddeskHostCardManagerV1,
    press_trigger::seeddesk_press_trigger_manager_v1::SeeddeskPressTriggerManagerV1,
    widget_inspector::seeddesk_widget_inspector_manager_v1::SeeddeskWidgetInspectorManagerV1,
    window_menu::seeddesk_window_menu_manager_v1::SeeddeskWindowMenuManagerV1,
};
use smithay_client_toolkit::reexports::protocols::{
    wp::{
        cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
        fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        viewporter::client::wp_viewporter::WpViewporter,
    },
    xdg::{
        activation::v1::client::xdg_activation_v1::XdgActivationV1,
        shell::client::xdg_wm_base::XdgWmBase,
    },
};
use wayland_client::{
    backend::protocol::{ArgumentType, Interface},
    protocol::{
        wl_compositor::WlCompositor, wl_data_device::WlDataDevice,
        wl_data_device_manager::WlDataDeviceManager, wl_data_offer::WlDataOffer,
        wl_data_source::WlDataSource, wl_display::WlDisplay, wl_seat::WlSeat, wl_shm::WlShm,
    },
    Proxy,
};

pub(crate) const DESK_WINDOW_SIZE: (u32, u32) = (1280, 800);

/// `xdg_toplevel` states, as the protocol numbers them.
const TOPLEVEL_MAXIMIZED: u32 = 1;
const TOPLEVEL_ACTIVATED: u32 = 4;
const TOPLEVEL_SUSPENDED: u32 = 9;
/// `wl_seat` capabilities: a pointer and a keyboard.
const SEAT_CAPABILITIES: u32 = 1 | 2;
/// `wl_shm` formats every compositor must offer: ARGB and XRGB 8888.
const SHM_FORMATS: [u32; 2] = [0, 1];
/// Descriptors one read can carry. The window sends at most a few at once.
const MAX_RECEIVED_DESCRIPTORS: usize = 28;
/// The first identity of the range a server creates objects in.
const FIRST_SERVER_OBJECT: u32 = 0xff00_0000;
const DND_ACTION_COPY: u32 = 1;
pub(crate) const URI_LIST_MIME_TYPE: &str = "text/uri-list";
/// The key-repeat schedule SeedDesk announces on every keyboard: the first
/// repetition 600 ms after the press, then 25 a second.
const DESK_REPEAT_DELAY_MS: i32 = 600;
const DESK_REPEAT_RATE: i32 = 25;
/// `wl_shm` formats a frame can be read back from: ARGB and XRGB 8888, both
/// four bytes a pixel, blue first in memory.
const SHM_ARGB8888: u32 = 0;
const SHM_XRGB8888: u32 = 1;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DeskFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The logical size the surface's viewport named when the buffer was
    /// committed, if it named one.
    pub(crate) logical: Option<(u32, u32)>,
    /// How many buffers the desk had seen committed to any surface before
    /// this one, so a test can tell a new frame from the one before.
    pub(crate) sequence: u64,
    pub(crate) has_alpha: bool,
    /// Rows of `width` pixels, four bytes each, blue first.
    pixels: Vec<u8>,
}

impl std::fmt::Debug for DeskFrame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeskFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("logical", &self.logical)
            .field("sequence", &self.sequence)
            .finish_non_exhaustive()
    }
}

impl DeskFrame {
    /// The colour and alpha of one device pixel, as the buffer holds them
    /// (premultiplied where the buffer carries alpha).
    pub(crate) fn pixel(&self, x: u32, y: u32) -> (crate::Color, u8) {
        assert!(
            x < self.width && y < self.height,
            "pixel ({x}, {y}) lies outside a {}x{} frame",
            self.width,
            self.height
        );
        let at = (usize::try_from(y).expect("a row fits usize")
            * usize::try_from(self.width).expect("a width fits usize")
            + usize::try_from(x).expect("a column fits usize"))
            * 4;
        let [blue, green, red, alpha] = [
            self.pixels[at],
            self.pixels[at + 1],
            self.pixels[at + 2],
            self.pixels[at + 3],
        ];
        (
            crate::Color(red, green, blue),
            if self.has_alpha { alpha } else { u8::MAX },
        )
    }

    pub(crate) fn count(
        &self,
        region: Option<crate::Area>,
        matches: impl Fn(crate::Color) -> bool,
    ) -> usize {
        let (left, top, right, bottom) = self.clip(region);
        let mut found = 0;
        for y in top..bottom {
            for x in left..right {
                if matches(self.pixel(x, y).0) {
                    found += 1;
                }
            }
        }
        found
    }

    pub(crate) fn count_color(
        &self,
        region: Option<crate::Area>,
        color: crate::Color,
        tolerance: u8,
    ) -> usize {
        self.count(region, |found| colors_match(found, color, tolerance))
    }

    pub(crate) fn bounds(
        &self,
        region: Option<crate::Area>,
        matches: impl Fn(crate::Color) -> bool,
    ) -> Option<crate::Area> {
        let (left, top, right, bottom) = self.clip(region);
        let mut bounds: Option<(u32, u32, u32, u32)> = None;
        for y in top..bottom {
            for x in left..right {
                if matches(self.pixel(x, y).0) {
                    bounds = Some(bounds.map_or((x, y, x, y), |(left, top, right, bottom)| {
                        (left.min(x), top.min(y), right.max(x), bottom.max(y))
                    }));
                }
            }
        }
        bounds.map(|(left, top, right, bottom)| crate::Area {
            x: i32::try_from(left).expect("a column fits i32"),
            y: i32::try_from(top).expect("a row fits i32"),
            width: i32::try_from(right - left + 1).expect("a width fits i32"),
            height: i32::try_from(bottom - top + 1).expect("a height fits i32"),
        })
    }

    pub(crate) fn differing_pixels(&self, other: &Self, region: Option<crate::Area>) -> usize {
        assert_eq!(
            (self.width, self.height),
            (other.width, other.height),
            "frames of two sizes compare pixel for pixel nowhere"
        );
        let (left, top, right, bottom) = self.clip(region);
        let mut differing = 0;
        for y in top..bottom {
            for x in left..right {
                if self.pixel(x, y) != other.pixel(x, y) {
                    differing += 1;
                }
            }
        }
        differing
    }

    /// Saves this frame under the test name and `label` if a frame dump directory is configured
    /// (see `frames.rs`); otherwise a no-op.
    pub(crate) fn keep(&self, label: &str) -> Option<std::path::PathBuf> {
        super::frames::keep(label, &self.pixels, self.width, self.height)
    }

    pub(super) fn bgra(&self) -> &[u8] {
        &self.pixels
    }

    fn clip(&self, region: Option<crate::Area>) -> (u32, u32, u32, u32) {
        let Some(area) = region else {
            return (0, 0, self.width, self.height);
        };
        let clamp = |value: i32, limit: u32| u32::try_from(value.max(0)).unwrap_or(0).min(limit);
        (
            clamp(area.x, self.width),
            clamp(area.y, self.height),
            clamp(area.x.saturating_add(area.width), self.width),
            clamp(area.y.saturating_add(area.height), self.height),
        )
    }
}

pub(crate) fn colors_match(found: crate::Color, wanted: crate::Color, tolerance: u8) -> bool {
    found.0.abs_diff(wanted.0) <= tolerance
        && found.1.abs_diff(wanted.1) <= tolerance
        && found.2.abs_diff(wanted.2) <= tolerance
}

/// Every form an offered selection carries, by media type, in the order
/// offered.
type SelectionForms = Vec<(String, Vec<u8>)>;

/// One `wl_buffer` made from a `wl_shm_pool`: where in the window's shared
/// memory its pixels are. The memory stays open for as long as the buffer
/// lives, whatever became of the pool it was made from.
#[derive(Clone)]
struct ShmBuffer {
    memory: Arc<OwnedFd>,
    offset: i32,
    width: i32,
    height: i32,
    stride: i32,
    format: u32,
}

struct ShmLayout {
    width: u32,
    height: u32,
    /// The bytes of one row of pixels.
    row: usize,
    stride: usize,
    offset: u64,
}

impl ShmBuffer {
    /// Validates format, dimensions, stride, and shm bounds; called at commit so invalid buffers
    /// are reported immediately despite lazy readback.
    fn layout(&self) -> Result<ShmLayout, String> {
        if !matches!(self.format, SHM_ARGB8888 | SHM_XRGB8888) {
            return Err(format!(
                "a buffer in shm format {} cannot be read",
                self.format
            ));
        }
        let (Ok(width), Ok(height), Ok(stride), Ok(offset)) = (
            u32::try_from(self.width),
            u32::try_from(self.height),
            usize::try_from(self.stride),
            u64::try_from(self.offset),
        ) else {
            return Err("a buffer with a negative size, stride or offset".to_owned());
        };
        let row = usize::try_from(width).expect("a width fits usize") * 4;
        if stride < row {
            return Err(format!(
                "a buffer stride of {stride} holds no {width}-pixel row"
            ));
        }
        let rows = usize::try_from(height).expect("a height fits usize");
        let end = match rows.checked_sub(1) {
            None => offset,
            Some(last) => offset + u64::try_from(last * stride + row).expect("an end fits u64"),
        };
        let size = self
            .file()
            .metadata()
            .map_err(|error| format!("measure a committed buffer's memory: {error}"))?
            .len();
        if end > size {
            return Err(format!(
                "a buffer ending at byte {end} of shared memory {size} bytes long"
            ));
        }
        Ok(ShmLayout {
            width,
            height,
            row,
            stride,
            offset,
        })
    }

    fn read(&self) -> Result<(u32, u32, bool, Vec<u8>), String> {
        let ShmLayout {
            width,
            height,
            row,
            stride,
            offset,
        } = self.layout()?;
        let mut pixels = vec![0; row * usize::try_from(height).expect("a height fits usize")];
        let file = self.file();
        if stride == row {
            std::os::unix::fs::FileExt::read_exact_at(&*file, &mut pixels, offset)
                .map_err(|error| format!("read a committed buffer: {error}"))?;
        } else {
            for (index, target) in pixels.chunks_exact_mut(row).enumerate() {
                let at = offset + u64::try_from(index * stride).expect("an offset fits u64");
                std::os::unix::fs::FileExt::read_exact_at(&*file, target, at)
                    .map_err(|error| format!("read a committed buffer's row {index}: {error}"))?;
            }
        }
        Ok((width, height, self.format == SHM_ARGB8888, pixels))
    }

    fn file(&self) -> std::mem::ManuallyDrop<std::fs::File> {
        // SAFETY: the descriptor stays owned by `memory`; the file is never
        // dropped, so it is never closed twice.
        std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(self.memory.as_raw_fd()) })
    }
}

/// Every global the desk advertises: the ones the window refuses to start
/// without, and the seat its input arrives through. Each is advertised at
/// the newest version the client's own bindings describe.
fn advertised_globals() -> Vec<&'static Interface> {
    vec![
        WlCompositor::interface(),
        WlShm::interface(),
        WlSeat::interface(),
        WlDataDeviceManager::interface(),
        XdgWmBase::interface(),
        WpViewporter::interface(),
        WpFractionalScaleManagerV1::interface(),
        WpCursorShapeManagerV1::interface(),
        SeeddeskWindowMenuManagerV1::interface(),
        SeeddeskPressTriggerManagerV1::interface(),
        SeeddeskHostCardManagerV1::interface(),
        SeeddeskWidgetInspectorManagerV1::interface(),
        XdgActivationV1::interface(),
        seeddesk_protocol_clients::text_input::Manager::interface(),
    ]
}

/// One activation token the desk issued, with everything its request cited.
/// Objects are named by their protocol identity on the window's connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IssuedActivationToken {
    pub(crate) token: String,
    pub(crate) serial: Option<u32>,
    pub(crate) seat: Option<u32>,
    pub(crate) surface: Option<u32>,
    pub(crate) app_id: Option<String>,
    pub(crate) destroyed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeskDrag {
    /// The type the window last accepted, `None` once it refused the offer.
    pub(crate) accepted: Option<String>,
    /// The actions the window last said it supports, and the one it prefers.
    pub(crate) actions: Option<(u32, u32)>,
    /// Whether the desk dropped it: only after the window accepted a copy.
    pub(crate) dropped: bool,
    pub(crate) received: Vec<String>,
    pub(crate) finished: bool,
}

pub(crate) type DeskWindowMenu = Vec<(u32, String)>;

/// One rectangle the window named for its press trigger, as `x, y, width,
/// height` on the wire; a withdrawal names one with no area.
pub(crate) type DeskPressTrigger = (i32, i32, i32, i32);

pub(crate) struct HeadlessDesk {
    /// Each command travels with the confirmation the desk sends once the
    /// events it caused are on the window's socket.
    commands: mpsc::Sender<(DeskCommand, mpsc::SyncSender<()>)>,
    /// Shut down (not just closed) on drop so forked child FDs cannot keep the desk blocked.
    wake: Option<EndOnDrop<UnixStream>>,
    problems: Arc<Mutex<Vec<String>>>,
    issued_tokens: Arc<Mutex<Vec<IssuedActivationToken>>>,
    drags: Arc<Mutex<Vec<DeskDrag>>>,
    window_requests: Arc<Mutex<Vec<&'static str>>>,
    title: Arc<Mutex<String>>,
    input_commits: Arc<std::sync::atomic::AtomicU64>,
    input_carets: Arc<Mutex<Vec<[i32; 4]>>>,
    window_menus: Arc<Mutex<Vec<DeskWindowMenu>>>,
    press_triggers: Arc<Mutex<Vec<DeskPressTrigger>>>,
    host_cards: Arc<Mutex<Vec<bool>>>,
    frames: Arc<Mutex<DeskFrames>>,
    selection_reads: Arc<Mutex<Vec<String>>>,
    window_clipboard: Arc<Mutex<DeskWindowClipboard>>,
    widget_inspections: Arc<Mutex<Vec<DeskWidgetInspection>>>,
    thread: Option<seeddesk_wait::Thread<()>>,
}

#[derive(Default)]
struct DeskWindowClipboard {
    /// Every form the selection offers, in the order the window offered
    /// them, while the window still holds the clipboard.
    offered: Option<Vec<String>>,
    /// The reading end of the pipe the desk last asked the window to fill.
    pasted: Option<OwnedFd>,
}

/// Latest presented window frame; pixels are copied lazily on read or before releasing the buffer
/// back to the client, avoiding per-commit full-frame copies that otherwise dominate desk thread
/// time.
#[derive(Default)]
struct DeskFrames {
    window: Option<DeskFrame>,
    shown: Option<ShownFrame>,
}

struct ShownFrame {
    surface: u32,
    buffer: u32,
    memory: ShmBuffer,
    logical: Option<(u32, u32)>,
    sequence: u64,
}

impl DeskFrames {
    fn copy_shown(&mut self) -> Result<(), String> {
        let Some(shown) = self.shown.take() else {
            return Ok(());
        };
        let (width, height, has_alpha, pixels) = shown.memory.read()?;
        self.window = Some(DeskFrame {
            width,
            height,
            logical: shown.logical,
            sequence: shown.sequence,
            has_alpha,
            pixels,
        });
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DeskWidgetInspection {
    pub(crate) payload: Option<WidgetInspectionPayload>,
    pub(crate) chunks: usize,
}

enum DeskCommand {
    Composition {
        update: seeddesk_ui::composition::Update,
        serial: Option<u32>,
    },
    CompositionLeave,
    InspectWidget {
        position: (f64, f64),
    },
    CompleteWidgetPick {
        pick: u32,
        selection: Option<WidgetSelection>,
    },
    Configure {
        width: u32,
        height: u32,
        maximized: bool,
    },
    Suspend(bool),
    ActivateWindowMenu {
        tag: u32,
    },
    /// Hold a primary press back for the window's press trigger, as the
    /// desktop does, and tell the window it was pressed.
    PressTrigger,
    /// Bring a drag offering `data` as a URI list over the window's own
    /// surface at this surface-local position.
    DragOver {
        data: Vec<u8>,
        position: (f64, f64),
    },
    Drop,
    /// Tell every fractional-scale object this render scale, in 120ths.
    SetScale(u32),
    OfferSelection(Vec<(String, Vec<u8>)>),
    PasteWindowSelection(String),
}

impl HeadlessDesk {
    pub(crate) fn start() -> io::Result<(Self, UnixStream)> {
        let (client, server) = UnixStream::pair()?;
        let (wake, woken) = UnixStream::pair()?;
        let (commands, received) = mpsc::channel();
        let problems = Arc::new(Mutex::new(Vec::new()));
        let issued_tokens = Arc::new(Mutex::new(Vec::new()));
        let drags = Arc::new(Mutex::new(Vec::new()));
        let window_requests = Arc::new(Mutex::new(Vec::new()));
        let frames = Arc::new(Mutex::new(DeskFrames::default()));
        let window_menus = Arc::new(Mutex::new(Vec::new()));
        let press_triggers = Arc::new(Mutex::new(Vec::new()));
        let host_cards = Arc::new(Mutex::new(Vec::new()));
        let selection_reads = Arc::new(Mutex::new(Vec::new()));
        let window_clipboard = Arc::new(Mutex::new(DeskWindowClipboard::default()));
        let widget_inspections = Arc::new(Mutex::new(Vec::new()));
        let mut desk = DeskState::new(
            Arc::clone(&problems),
            Arc::clone(&issued_tokens),
            Arc::clone(&drags),
            Arc::clone(&window_requests),
        );
        desk.widget_inspections = Arc::clone(&widget_inspections);
        let title = Arc::clone(&desk.title);
        let input_commits = Arc::clone(&desk.input_commits);
        let input_carets = Arc::clone(&desk.input_carets);
        desk.frames = Arc::clone(&frames);
        desk.window_menus = Arc::clone(&window_menus);
        desk.press_triggers = Arc::clone(&press_triggers);
        desk.host_cards = Arc::clone(&host_cards);
        desk.selection_reads = Arc::clone(&selection_reads);
        desk.window_clipboard = Arc::clone(&window_clipboard);
        let thread = seeddesk_wait::spawn(
            thread::Builder::new().name("mutator-test-desk".to_owned()),
            move || {
                // Ended with the desk, so the window reads its desk as gone
                // even while a fork elsewhere still holds a copy.
                let server = EndOnDrop::new(server);
                let woken = EndOnDrop::new(woken);
                serve(desk, &server, &woken, &received);
            },
        )?;
        Ok((
            Self {
                commands,
                wake: Some(EndOnDrop::new(wake)),
                problems,
                issued_tokens,
                drags,
                window_requests,
                title,
                input_commits,
                input_carets,
                window_menus,
                press_triggers,
                host_cards,
                frames,
                selection_reads,
                window_clipboard,
                widget_inspections,
                thread: Some(thread),
            },
            client,
        ))
    }

    /// Ask the window's registered provider to hit-test its actual UI.
    pub(crate) fn compose(&self, update: seeddesk_ui::composition::Update, serial: Option<u32>) {
        self.command(DeskCommand::Composition { update, serial });
    }
    pub(crate) fn composition_leave(&self) {
        self.command(DeskCommand::CompositionLeave);
    }
    pub(crate) fn inspect_widget(&self, position: (f64, f64)) {
        self.command(DeskCommand::InspectWidget { position });
    }

    pub(crate) fn widget_inspections(&self) -> Vec<DeskWidgetInspection> {
        self.widget_inspections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Answer the exact picker the window created. The broker's selection
    /// semantics are tested by the headless session; this desk is its peer.
    pub(crate) fn complete_widget_pick(&self, pick: u32, selection: Option<WidgetSelection>) {
        self.command(DeskCommand::CompleteWidgetPick { pick, selection });
    }

    /// Configure every toplevel at this size, and return once the events
    /// that say so are on the socket: a round trip after this sees them.
    pub(crate) fn configure(&self, width: u32, height: u32, maximized: bool) {
        self.command(DeskCommand::Configure {
            width,
            height,
            maximized,
        });
    }

    /// Say whether anybody can see the window, as a desktop does when it is
    /// covered, minimized or on another virtual desktop.
    pub(crate) fn suspend(&self, suspended: bool) {
        self.command(DeskCommand::Suspend(suspended));
    }

    pub(crate) fn window_menu_declarations(&self) -> Vec<DeskWindowMenu> {
        self.window_menus
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn activate_window_menu(&self, tag: u32) {
        self.command(DeskCommand::ActivateWindowMenu { tag });
    }

    pub(crate) fn press_trigger_declarations(&self) -> Vec<DeskPressTrigger> {
        self.press_triggers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether the window's surface showed a card, as each commit carrying
    /// a new answer applied it, in order.
    pub(crate) fn host_card_commits(&self) -> Vec<bool> {
        self.host_cards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn press_trigger(&self) {
        self.command(DeskCommand::PressTrigger);
    }

    pub(crate) fn drag_over(&self, data: &[u8], position: (f64, f64)) {
        self.command(DeskCommand::DragOver {
            data: data.to_vec(),
            position,
        });
    }

    /// Release the drag: a drop when the window accepted a copy, and the
    /// drag leaving the window otherwise.
    pub(crate) fn release_drag(&self) {
        self.command(DeskCommand::Drop);
    }

    pub(crate) fn set_scale(&self, scale: f64) {
        let in_120ths = (scale * 120.0).round();
        assert!(
            in_120ths >= 1.0 && in_120ths <= f64::from(u32::MAX),
            "a render scale of {scale} has no place on the wire"
        );
        self.command(DeskCommand::SetScale(in_120ths as u32));
    }

    pub(crate) fn offer_selection(&self, forms: Vec<(String, Vec<u8>)>) {
        self.command(DeskCommand::OfferSelection(forms));
    }

    pub(crate) fn window_frame(&self) -> Option<DeskFrame> {
        let mut frames = self.frames.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = frames.copy_shown() {
            self.problems
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!(
                    "the desk could not read a presented buffer: {error}"
                ));
        }
        frames.window.clone()
    }

    pub(crate) fn selection_reads(&self) -> Vec<String> {
        self.selection_reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn window_selection(&self) -> Option<Vec<String>> {
        self.window_clipboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .offered
            .clone()
    }

    /// Requests the window's clipboard selection as `mime` via a pipe and returns the reading end
    /// (or `None` if no selection is held); data arrives only after the window dispatches the
    /// request.
    pub(crate) fn paste_window_selection(&self, mime: &str) -> Option<OwnedFd> {
        self.command(DeskCommand::PasteWindowSelection(mime.to_owned()));
        self.window_clipboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pasted
            .take()
    }

    /// Returns `xdg_toplevel` requests sent by the window, oldest first, by protocol request name.
    pub(crate) fn window_requests(&self) -> Vec<&'static str> {
        self.window_requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn title(&self) -> String {
        self.title
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    pub(crate) fn input_commits(&self) -> u64 {
        self.input_commits
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Every text cursor the window committed to its text input, oldest
    /// first, as `[x, y, width, height]`.
    pub(crate) fn input_carets(&self) -> Vec<[i32; 4]> {
        self.input_carets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn drags(&self) -> Vec<DeskDrag> {
        self.drags
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn command(&self, command: DeskCommand) {
        let (sent, confirmed) = mpsc::sync_channel(1);
        self.commands
            .send((command, sent))
            .expect("the test desk is serving");
        let mut wake: &UnixStream = self.wake.as_ref().expect("the test desk is serving");
        wake.write_all(&[1]).expect("wake the test desk");
        confirmed
            .recv_timeout(crate::tests_prelude::test_budget(Duration::from_secs(10)))
            .expect("the test desk carried the command out");
    }

    pub(crate) fn problems(&self) -> Vec<String> {
        self.problems
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn issued_activation_tokens(&self) -> Vec<IssuedActivationToken> {
        self.issued_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for HeadlessDesk {
    fn drop(&mut self) {
        drop(self.wake.take());
        if let Some(thread) = self.thread.take() {
            if !super::join_within(thread, "the test desk", Duration::from_secs(10))
                && !thread::panicking()
            {
                panic!("the test desk panicked");
            }
        }
    }
}

fn serve(
    mut desk: DeskState,
    socket: &UnixStream,
    woken: &UnixStream,
    commands: &mpsc::Receiver<(DeskCommand, mpsc::SyncSender<()>)>,
) {
    let mut incoming = Vec::new();
    loop {
        let mut polled = [
            libc::pollfd {
                fd: socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: woken.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: both descriptors stay open for the whole call, and the
        // array holds exactly the two entries the count names.
        if unsafe { libc::poll(polled.as_mut_ptr(), 2, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            desk.problem(format!("the desk could not wait for its window: {error}"));
            return;
        }
        if polled[1].revents != 0 {
            let mut wakes = [0_u8; 64];
            let mut reader = woken;
            match reader.read(&mut wakes) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let mut confirmations = Vec::new();
            while let Ok((command, sent)) = commands.try_recv() {
                match command {
                    DeskCommand::Composition { update, serial } => desk.compose(update, serial),
                    DeskCommand::CompositionLeave => desk.composition_leave(),
                    DeskCommand::InspectWidget { position } => desk.inspect_widget(position),
                    DeskCommand::CompleteWidgetPick { pick, selection } => {
                        desk.complete_widget_pick(pick, selection)
                    }
                    DeskCommand::Configure {
                        width,
                        height,
                        maximized,
                    } => desk.configure(width, height, maximized),
                    DeskCommand::Suspend(suspended) => {
                        desk.suspended = suspended;
                        let (width, height) = desk.size;
                        desk.configure(width, height, desk.maximized);
                    }
                    DeskCommand::ActivateWindowMenu { tag } => desk.activate_window_menu(tag),
                    DeskCommand::PressTrigger => desk.press_trigger(),
                    DeskCommand::DragOver { data, position } => desk.drag_over(data, position),
                    DeskCommand::Drop => desk.release_drag(),
                    DeskCommand::SetScale(scale) => desk.set_scale(scale),
                    DeskCommand::OfferSelection(forms) => desk.offer_selection(forms),
                    DeskCommand::PasteWindowSelection(mime) => desk.paste_window_selection(&mime),
                }
                confirmations.push(sent);
            }
            if !desk.flush(socket) {
                return;
            }
            for sent in confirmations {
                let _ = sent.send(());
            }
        }
        if polled[0].revents != 0 {
            match receive(socket, &mut incoming, &mut desk.descriptors) {
                Ok(0) => return,
                Ok(_) => desk.handle(&mut incoming),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => return,
                Err(error) => {
                    desk.problem(format!("the desk could not read its window: {error}"));
                    return;
                }
            }
            if !desk.flush(socket) {
                return;
            }
        }
    }
}

/// Read what the window has sent, queueing every descriptor that came with
/// it for the request that carries it, in the order they were sent.
fn receive(
    socket: &UnixStream,
    incoming: &mut Vec<u8>,
    descriptors: &mut VecDeque<OwnedFd>,
) -> io::Result<usize> {
    let mut bytes = [0_u8; 4096];
    // Sized in `u64`s so the control buffer is aligned for `cmsghdr`.
    let mut control = [0_u64; 32];
    let mut vector = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: an all-zero `msghdr` is a valid empty header; every pointer
    // set below refers to a buffer that outlives the call.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut vector;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = std::mem::size_of_val(&control);
    // SAFETY: the header describes buffers owned by this frame.
    let received = unsafe {
        libc::recvmsg(
            socket.as_raw_fd(),
            &mut header,
            libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
        )
    };
    let received = usize::try_from(received).map_err(|_| io::Error::last_os_error())?;
    // SAFETY: the kernel filled the control buffer this header describes,
    // and each descriptor an SCM_RIGHTS message carries is owned exactly
    // once, by the queue, from the moment it arrived.
    unsafe {
        let mut message = libc::CMSG_FIRSTHDR(&header);
        while !message.is_null() {
            if (*message).cmsg_level == libc::SOL_SOCKET && (*message).cmsg_type == libc::SCM_RIGHTS
            {
                let data = libc::CMSG_DATA(message).cast::<libc::c_int>();
                let length = (*message)
                    .cmsg_len
                    .saturating_sub(libc::CMSG_LEN(0) as usize);
                let count =
                    (length / std::mem::size_of::<libc::c_int>()).min(MAX_RECEIVED_DESCRIPTORS);
                for index in 0..count {
                    descriptors.push_back(OwnedFd::from_raw_fd(data.add(index).read_unaligned()));
                }
            }
            message = libc::CMSG_NXTHDR(&header, message);
        }
    }
    incoming.extend_from_slice(&bytes[..received]);
    Ok(received)
}

fn send_with_descriptors(socket: &UnixStream, bytes: &[u8], descriptors: &[OwnedFd]) -> isize {
    let raw = descriptors
        .iter()
        .map(AsRawFd::as_raw_fd)
        .collect::<Vec<libc::c_int>>();
    let payload = u32::try_from(std::mem::size_of_val(raw.as_slice()))
        .expect("a handful of descriptors fits a control message");
    // SAFETY: CMSG_SPACE and CMSG_LEN are pure arithmetic on the length.
    let (space, length) = unsafe { (libc::CMSG_SPACE(payload), libc::CMSG_LEN(payload)) };
    // Sized in `u64`s so the control buffer is aligned for `cmsghdr`.
    let mut control = vec![0_u64; usize::try_from(space).expect("u32 fits usize").div_ceil(8)];
    let mut vector = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: an all-zero `msghdr` is a valid empty header; every pointer
    // set below refers to a buffer that outlives the call.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut vector;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = std::mem::size_of_val(control.as_slice());
    // SAFETY: the control buffer has room for one header carrying `payload`
    // bytes, which is exactly what is written into it, and `sendmsg` only
    // reads the buffers the header describes. The kernel duplicates each
    // descriptor into the message; the caller's stay its own.
    unsafe {
        let message = libc::CMSG_FIRSTHDR(&header);
        (*message).cmsg_level = libc::SOL_SOCKET;
        (*message).cmsg_type = libc::SCM_RIGHTS;
        (*message).cmsg_len = usize::try_from(length).expect("u32 fits usize");
        std::ptr::copy_nonoverlapping(raw.as_ptr(), libc::CMSG_DATA(message).cast(), raw.len());
        libc::sendmsg(socket.as_raw_fd(), &header, libc::MSG_NOSIGNAL)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Argument {
    Int(i32),
    Uint(u32),
    Fixed(i32),
    Str(Option<String>),
    Object(u32),
    NewId(u32),
    Array(Vec<u8>),
    Fd,
}

impl Argument {
    fn encode(&self, body: &mut Vec<u8>) {
        match self {
            Self::Int(value) | Self::Fixed(value) => body.extend_from_slice(&value.to_ne_bytes()),
            Self::Uint(value) | Self::Object(value) | Self::NewId(value) => {
                body.extend_from_slice(&value.to_ne_bytes());
            }
            Self::Str(None) => body.extend_from_slice(&0_u32.to_ne_bytes()),
            Self::Str(Some(text)) => {
                let length = u32::try_from(text.len() + 1).expect("a desk string fits the wire");
                body.extend_from_slice(&length.to_ne_bytes());
                body.extend_from_slice(text.as_bytes());
                body.push(0);
                pad(body);
            }
            Self::Array(bytes) => {
                let length = u32::try_from(bytes.len()).expect("a desk array fits the wire");
                body.extend_from_slice(&length.to_ne_bytes());
                body.extend_from_slice(bytes);
                pad(body);
            }
            // A descriptor travels beside the bytes, in the order the events
            // carrying them are queued: see `DeskState::flush`.
            Self::Fd => {}
        }
    }
}

fn pad(body: &mut Vec<u8>) {
    while !body.len().is_multiple_of(4) {
        body.push(0);
    }
}

fn word(body: &mut &[u8]) -> Option<[u8; 4]> {
    let (word, rest) = body.split_first_chunk::<4>()?;
    *body = rest;
    Some(*word)
}

fn padded<'body>(body: &mut &'body [u8], length: usize) -> Option<&'body [u8]> {
    let taken = length.checked_add(3)? & !3;
    if body.len() < taken {
        return None;
    }
    let (value, rest) = body.split_at(taken);
    *body = rest;
    Some(&value[..length])
}

fn parse(signature: &[ArgumentType], mut body: &[u8]) -> Option<Vec<Argument>> {
    let mut arguments = Vec::with_capacity(signature.len());
    for kind in signature {
        arguments.push(match kind {
            ArgumentType::Int => Argument::Int(i32::from_ne_bytes(word(&mut body)?)),
            ArgumentType::Uint => Argument::Uint(u32::from_ne_bytes(word(&mut body)?)),
            ArgumentType::Fixed => Argument::Fixed(i32::from_ne_bytes(word(&mut body)?)),
            ArgumentType::Object(_) => Argument::Object(u32::from_ne_bytes(word(&mut body)?)),
            ArgumentType::NewId => Argument::NewId(u32::from_ne_bytes(word(&mut body)?)),
            ArgumentType::Str(_) => {
                let length = usize::try_from(u32::from_ne_bytes(word(&mut body)?)).ok()?;
                if length == 0 {
                    Argument::Str(None)
                } else {
                    let (text, terminator) = padded(&mut body, length)?.split_at(length - 1);
                    if terminator != [0] {
                        return None;
                    }
                    Argument::Str(Some(String::from_utf8(text.to_vec()).ok()?))
                }
            }
            ArgumentType::Array => {
                let length = usize::try_from(u32::from_ne_bytes(word(&mut body)?)).ok()?;
                Argument::Array(padded(&mut body, length)?.to_vec())
            }
            ArgumentType::Fd => Argument::Fd,
        });
    }
    body.is_empty().then_some(arguments)
}

#[derive(Clone, Copy)]
struct DeskObject {
    interface: &'static Interface,
    version: u32,
}

struct DeskState {
    /// Advertised in this order; a global's name is its place, from one.
    globals: Vec<&'static Interface>,
    text_inputs: HashMap<u32, u32>,
    entered_inputs: BTreeSet<u32>,
    objects: HashMap<u32, DeskObject>,
    /// Frame callbacks each surface asked for since its last commit.
    frame_callbacks: HashMap<u32, Vec<u32>>,
    /// The buffer each surface attached since its last commit, zero for none.
    attached: HashMap<u32, u32>,
    /// The buffer each surface's last commit put on screen.
    shown: HashMap<u32, u32>,
    /// The `xdg_surface` each `wl_surface` was given.
    roles: HashMap<u32, u32>,
    /// The `xdg_toplevel` each `xdg_surface` was given.
    toplevels: HashMap<u32, u32>,
    configured: BTreeSet<u32>,
    size: (u32, u32),
    maximized: bool,
    suspended: bool,
    serial: u32,
    outgoing: Vec<u8>,
    outgoing_descriptors: Vec<OwnedFd>,
    problems: Arc<Mutex<Vec<String>>>,
    /// What each `xdg_activation_token_v1` not yet committed has cited.
    token_requests: HashMap<u32, IssuedActivationToken>,
    /// Each committed token object, with its place in `issued_tokens`.
    committed_tokens: HashMap<u32, usize>,
    issued_tokens: Arc<Mutex<Vec<IssuedActivationToken>>>,
    descriptors: VecDeque<OwnedFd>,
    next_server_object: u32,
    /// The drag over the window: its offer, the data it offers, and its
    /// place in `drags`.
    drag: Option<(u32, Vec<u8>, usize)>,
    drags: Arc<Mutex<Vec<DeskDrag>>>,
    window_requests: Arc<Mutex<Vec<&'static str>>>,
    title: Arc<Mutex<String>>,
    input_commits: Arc<std::sync::atomic::AtomicU64>,
    /// The text cursor each text input set since its last commit, and every
    /// one committed.
    staged_input_carets: HashMap<u32, [i32; 4]>,
    input_carets: Arc<Mutex<Vec<[i32; 4]>>>,
    staged_window_menus: HashMap<u32, DeskWindowMenu>,
    window_menus: Arc<Mutex<Vec<DeskWindowMenu>>>,
    press_triggers: Arc<Mutex<Vec<DeskPressTrigger>>>,
    /// The surface each card marker belongs to, what each says until that
    /// surface's next commit, and each answer a commit applied.
    host_card_surfaces: HashMap<u32, u32>,
    pending_host_cards: HashMap<u32, bool>,
    host_cards: Arc<Mutex<Vec<bool>>>,
    pools: HashMap<u32, Arc<OwnedFd>>,
    shm_buffers: HashMap<u32, ShmBuffer>,
    commits: u64,
    frames: Arc<Mutex<DeskFrames>>,
    /// The surface each `wp_viewport` sizes, and the logical size each
    /// surface's viewport last named.
    viewports: HashMap<u32, u32>,
    destinations: HashMap<u32, (u32, u32)>,
    /// Every `wp_fractional_scale_v1`, and the render scale in 120ths the
    /// desk tells each one, once a test named one.
    fractional_scales: BTreeSet<u32>,
    scale: Option<u32>,
    selection: Option<(u32, SelectionForms)>,
    selection_reads: Arc<Mutex<Vec<String>>>,
    data_sources: HashMap<u32, Vec<String>>,
    window_selection: Option<u32>,
    window_clipboard: Arc<Mutex<DeskWindowClipboard>>,
    widget_inspections: Arc<Mutex<Vec<DeskWidgetInspection>>>,
    widget_parts: HashMap<(u32, u32), (String, usize)>,
    widget_providers: HashMap<u32, u32>,
}

impl DeskState {
    fn new(
        problems: Arc<Mutex<Vec<String>>>,
        issued_tokens: Arc<Mutex<Vec<IssuedActivationToken>>>,
        drags: Arc<Mutex<Vec<DeskDrag>>>,
        window_requests: Arc<Mutex<Vec<&'static str>>>,
    ) -> Self {
        Self {
            globals: advertised_globals(),
            text_inputs: HashMap::new(),
            entered_inputs: BTreeSet::new(),
            objects: HashMap::from([(
                1,
                DeskObject {
                    interface: WlDisplay::interface(),
                    version: 1,
                },
            )]),
            frame_callbacks: HashMap::new(),
            attached: HashMap::new(),
            shown: HashMap::new(),
            roles: HashMap::new(),
            toplevels: HashMap::new(),
            configured: BTreeSet::new(),
            size: DESK_WINDOW_SIZE,
            maximized: false,
            suspended: false,
            serial: 0,
            outgoing: Vec::new(),
            outgoing_descriptors: Vec::new(),
            problems,
            token_requests: HashMap::new(),
            committed_tokens: HashMap::new(),
            issued_tokens,
            descriptors: VecDeque::new(),
            next_server_object: FIRST_SERVER_OBJECT,
            drag: None,
            drags,
            window_requests,
            title: Arc::new(Mutex::new(String::new())),
            input_commits: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            staged_input_carets: HashMap::new(),
            input_carets: Arc::new(Mutex::new(Vec::new())),
            staged_window_menus: HashMap::new(),
            window_menus: Arc::new(Mutex::new(Vec::new())),
            press_triggers: Arc::new(Mutex::new(Vec::new())),
            host_card_surfaces: HashMap::new(),
            pending_host_cards: HashMap::new(),
            host_cards: Arc::new(Mutex::new(Vec::new())),
            pools: HashMap::new(),
            shm_buffers: HashMap::new(),
            commits: 0,
            frames: Arc::new(Mutex::new(DeskFrames::default())),
            viewports: HashMap::new(),
            destinations: HashMap::new(),
            fractional_scales: BTreeSet::new(),
            scale: None,
            selection: None,
            selection_reads: Arc::new(Mutex::new(Vec::new())),
            data_sources: HashMap::new(),
            window_selection: None,
            window_clipboard: Arc::new(Mutex::new(DeskWindowClipboard::default())),
            widget_inspections: Arc::new(Mutex::new(Vec::new())),
            widget_parts: HashMap::new(),
            widget_providers: HashMap::new(),
        }
    }

    fn problem(&self, problem: String) {
        self.problems
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(problem);
    }

    fn flush(&mut self, socket: &UnixStream) -> bool {
        let mut written = 0;
        while written < self.outgoing.len() {
            let remaining = &self.outgoing[written..];
            let sent = if self.outgoing_descriptors.is_empty() {
                // SAFETY: the pointer and length describe `remaining`, which
                // stays borrowed for the call. MSG_NOSIGNAL keeps a window
                // that has already gone from raising SIGPIPE in the test
                // process.
                unsafe {
                    libc::send(
                        socket.as_raw_fd(),
                        remaining.as_ptr().cast(),
                        remaining.len(),
                        libc::MSG_NOSIGNAL,
                    )
                }
            } else {
                send_with_descriptors(socket, remaining, &self.outgoing_descriptors)
            };
            match usize::try_from(sent) {
                Ok(sent) => {
                    written += sent;
                    // Ancillary fds are sent with the first bytes, so clear them even on partial
                    // write.
                    self.outgoing_descriptors.clear();
                }
                Err(_) if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        self.outgoing.clear();
        true
    }

    fn handle(&mut self, incoming: &mut Vec<u8>) {
        let mut consumed = 0;
        while let Some(header) = incoming.get(consumed..consumed + 8) {
            let sender = u32::from_ne_bytes(header[..4].try_into().expect("four bytes"));
            let word = u32::from_ne_bytes(header[4..].try_into().expect("four bytes"));
            let length = usize::try_from(word >> 16).expect("a u16 fits usize");
            let opcode = u16::try_from(word & 0xffff).expect("masked to sixteen bits");
            if length < 8 || length % 4 != 0 {
                self.problem(format!(
                    "a request to object {sender} claims an impossible length of {length} bytes"
                ));
                incoming.clear();
                return;
            }
            let Some(message) = incoming.get(consumed..consumed + length) else {
                break;
            };
            let body = message[8..].to_vec();
            consumed += length;
            self.request(sender, opcode, &body);
        }
        incoming.drain(..consumed);
    }

    fn request(&mut self, sender: u32, opcode: u16, body: &[u8]) {
        let Some(DeskObject { interface, version }) = self.objects.get(&sender).copied() else {
            self.problem(format!(
                "a request to object {sender}, which the desk never saw created"
            ));
            return;
        };
        let Some(message) = interface.requests.get(usize::from(opcode)) else {
            self.problem(format!("{} has no request {opcode}", interface.name));
            return;
        };
        let Some(arguments) = parse(message.signature, body) else {
            self.problem(format!(
                "{}.{} does not have the shape its description gives it",
                interface.name, message.name
            ));
            return;
        };
        let mut carried = Vec::new();
        for _ in arguments
            .iter()
            .filter(|argument| **argument == Argument::Fd)
        {
            match self.descriptors.pop_front() {
                Some(descriptor) => carried.push(descriptor),
                None => {
                    self.problem(format!(
                        "{}.{} carries a descriptor that never arrived",
                        interface.name, message.name
                    ));
                    return;
                }
            }
        }
        for argument in &arguments {
            let Argument::NewId(id) = *argument else {
                continue;
            };
            let created = match message.child_interface {
                Some(child) => Some(DeskObject {
                    interface: child,
                    version,
                }),
                None => self.bound(&arguments),
            };
            let Some(created) = created else {
                self.problem(format!(
                    "{}.{} creates object {id} of no interface the desk offers",
                    interface.name, message.name
                ));
                return;
            };
            self.objects.insert(id, created);
        }
        match (interface.name, message.name, arguments.as_slice()) {
            (
                "seeddesk_widget_inspector_manager_v1",
                "inspect_surface",
                [Argument::NewId(provider), Argument::Object(surface)],
            ) => {
                self.widget_providers.insert(*provider, *surface);
            }
            (
                "seeddesk_widget_inspector_v1",
                "result_chunk",
                [Argument::Uint(query), Argument::Str(Some(part))],
            ) => {
                let entry = self.widget_parts.entry((sender, *query)).or_default();
                entry.0.push_str(part);
                entry.1 += 1;
            }
            (
                "seeddesk_widget_inspector_v1",
                "result",
                [Argument::Uint(query), Argument::Str(Some(last))],
            ) => {
                let (mut payload, chunks) = self
                    .widget_parts
                    .remove(&(sender, *query))
                    .unwrap_or_default();
                payload.push_str(last);
                match serde_json::from_str(&payload) {
                    Ok(payload) => self
                        .widget_inspections
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(DeskWidgetInspection {
                            payload: Some(payload),
                            chunks,
                        }),
                    Err(error) => self.problem(format!("invalid widget response: {error}")),
                }
            }
            ("seeddesk_widget_inspector_v1", "unavailable", [Argument::Uint(query)]) => {
                self.widget_parts.remove(&(sender, *query));
                self.widget_inspections
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(DeskWidgetInspection {
                        payload: None,
                        chunks: 0,
                    });
            }
            ("wl_display", "sync", [Argument::NewId(callback)]) => self.finish_callback(*callback),
            ("wl_display", "get_registry", [Argument::NewId(registry)]) => {
                self.announce_globals(*registry);
            }
            (
                "wl_registry",
                "bind",
                [_, Argument::Str(Some(name)), Argument::Uint(version), Argument::NewId(id)],
            ) => self.welcome(*id, name, *version),
            ("zwp_text_input_manager_v3", "get_text_input", [Argument::NewId(input), ..]) => {
                self.text_inputs.insert(*input, 0);
                self.enter_composition();
            }
            (
                "zwp_text_input_v3",
                "set_cursor_rectangle",
                [Argument::Int(x), Argument::Int(y), Argument::Int(width), Argument::Int(height)],
            ) => {
                self.staged_input_carets
                    .insert(sender, [*x, *y, *width, *height]);
            }
            ("zwp_text_input_v3", "commit", []) => {
                self.input_commits
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Some(caret) = self.staged_input_carets.remove(&sender) {
                    self.input_carets
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(caret);
                }
                if let Some(serial) = self.text_inputs.get_mut(&sender) {
                    *serial = serial.wrapping_add(1);
                }
            }
            ("wl_surface", "attach", [Argument::Object(buffer), ..]) => {
                self.attached.insert(sender, *buffer);
            }
            ("wl_surface", "frame", [Argument::NewId(callback)]) => {
                self.frame_callbacks
                    .entry(sender)
                    .or_default()
                    .push(*callback);
            }
            ("wl_surface", "commit", []) => self.commit(sender),
            (
                "xdg_wm_base",
                "get_xdg_surface",
                [Argument::NewId(role), Argument::Object(surface)],
            ) => {
                self.roles.insert(*surface, *role);
            }
            ("xdg_surface", "get_toplevel", [Argument::NewId(toplevel)]) => {
                self.toplevels.insert(sender, *toplevel);
                self.enter_composition();
            }
            (
                "xdg_activation_token_v1",
                "set_serial",
                [Argument::Uint(serial), Argument::Object(seat)],
            ) => {
                let request = self.token_requests.entry(sender).or_default();
                request.serial = Some(*serial);
                request.seat = Some(*seat);
            }
            ("xdg_activation_token_v1", "set_app_id", [Argument::Str(app_id)]) => {
                self.token_requests.entry(sender).or_default().app_id = app_id.clone();
            }
            ("xdg_activation_token_v1", "set_surface", [Argument::Object(surface)]) => {
                self.token_requests.entry(sender).or_default().surface = Some(*surface);
            }
            ("xdg_activation_token_v1", "commit", []) => self.issue_activation_token(sender),
            ("wl_data_offer", "accept", [_, Argument::Str(mime)]) => {
                self.record_drag(sender, |drag| drag.accepted = mime.clone());
            }
            (
                "wl_data_offer",
                "set_actions",
                [Argument::Uint(actions), Argument::Uint(preferred)],
            ) => self.choose_drag_action(sender, *actions, *preferred),
            ("wl_data_offer", "receive", [Argument::Str(Some(mime)), Argument::Fd]) => {
                let pipe = carried.pop().expect("the descriptor was claimed above");
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|(offer, _)| *offer == sender)
                {
                    self.send_selection_data(mime, pipe);
                } else {
                    self.send_drag_data(sender, mime, pipe);
                }
            }
            ("wl_shm", "create_pool", [Argument::NewId(pool), Argument::Fd, _]) => {
                let memory = carried.pop().expect("the descriptor was claimed above");
                self.pools.insert(*pool, Arc::new(memory));
            }
            (
                "wl_shm_pool",
                "create_buffer",
                [Argument::NewId(buffer), Argument::Int(offset), Argument::Int(width), Argument::Int(height), Argument::Int(stride), Argument::Uint(format)],
            ) => {
                if let Some(memory) = self.pools.get(&sender) {
                    self.shm_buffers.insert(
                        *buffer,
                        ShmBuffer {
                            memory: Arc::clone(memory),
                            offset: *offset,
                            width: *width,
                            height: *height,
                            stride: *stride,
                            format: *format,
                        },
                    );
                }
            }
            (
                "wp_viewporter",
                "get_viewport",
                [Argument::NewId(viewport), Argument::Object(surface)],
            ) => {
                self.viewports.insert(*viewport, *surface);
            }
            ("wp_viewport", "set_destination", [Argument::Int(width), Argument::Int(height)]) => {
                if let Some(surface) = self.viewports.get(&sender).copied() {
                    match (u32::try_from(*width), u32::try_from(*height)) {
                        (Ok(width), Ok(height)) if width > 0 && height > 0 => {
                            self.destinations.insert(surface, (width, height));
                        }
                        _ => {
                            self.destinations.remove(&surface);
                        }
                    }
                }
            }
            (
                "wp_fractional_scale_manager_v1",
                "get_fractional_scale",
                [Argument::NewId(scale), Argument::Object(_)],
            ) => {
                self.fractional_scales.insert(*scale);
                if let Some(preferred) = self.scale {
                    self.tell_scale(*scale, preferred);
                }
            }
            ("wl_seat", "get_keyboard", [Argument::NewId(keyboard)]) => {
                self.announce_repeat(*keyboard);
            }
            ("seeddesk_window_menu_v1", "clear", []) => {
                self.staged_window_menus.entry(sender).or_default().clear();
            }
            (
                "seeddesk_window_menu_v1",
                "add_entry",
                [Argument::Uint(tag), Argument::Str(Some(label))],
            ) => {
                self.staged_window_menus
                    .entry(sender)
                    .or_default()
                    .push((*tag, label.clone()));
            }
            ("seeddesk_window_menu_v1", "commit", []) => {
                let entries = std::mem::take(self.staged_window_menus.entry(sender).or_default());
                self.window_menus
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(entries);
            }
            (
                "seeddesk_press_trigger_v1",
                "set_region",
                [Argument::Int(x), Argument::Int(y), Argument::Int(width), Argument::Int(height)],
            ) => {
                self.press_triggers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((*x, *y, *width, *height));
            }
            (
                "seeddesk_host_card_manager_v1",
                "get_host_card",
                [Argument::NewId(card), Argument::Object(surface)],
            ) => {
                self.host_card_surfaces.insert(*card, *surface);
            }
            ("seeddesk_host_card_v1", "set_shown", [Argument::Uint(shown)]) => {
                if let Some(surface) = self.host_card_surfaces.get(&sender).copied() {
                    self.pending_host_cards.insert(surface, *shown != 0);
                }
            }
            ("wl_data_offer", "finish", []) => {
                self.record_drag(sender, |drag| drag.finished = true);
            }
            ("wl_data_device_manager", "create_data_source", [Argument::NewId(source)]) => {
                self.data_sources.insert(*source, Vec::new());
            }
            ("wl_data_source", "offer", [Argument::Str(Some(mime))]) => {
                self.data_sources
                    .entry(sender)
                    .or_default()
                    .push(mime.clone());
            }
            ("wl_data_device", "set_selection", [Argument::Object(source), _]) => {
                self.take_window_selection(*source);
            }
            ("xdg_toplevel", "set_title", [Argument::Str(Some(title))]) => {
                *self.title.lock().unwrap_or_else(PoisonError::into_inner) = title.to_string();
            }
            ("xdg_toplevel", "set_maximized" | "unset_maximized" | "set_minimized" | "move", _) => {
                self.window_requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(message.name);
            }
            _ => {}
        }
        if message.is_destructor {
            self.forget(sender);
        }
    }

    fn bound(&self, arguments: &[Argument]) -> Option<DeskObject> {
        let [Argument::Uint(name), Argument::Str(Some(interface)), Argument::Uint(version), Argument::NewId(_)] =
            arguments
        else {
            return None;
        };
        let global = *self
            .globals
            .get(usize::try_from(*name).ok()?.checked_sub(1)?)?;
        (global.name == interface && (1..=global.version).contains(version)).then_some(DeskObject {
            interface: global,
            version: *version,
        })
    }

    fn inspect_widget(&mut self, position: (f64, f64)) {
        let providers = self
            .widget_providers
            .iter()
            .filter_map(|(provider, surface)| {
                self.roles
                    .get(surface)
                    .filter(|role| self.toplevels.contains_key(role))
                    .map(|_| *provider)
            })
            .collect::<Vec<_>>();
        if providers.len() != 1 {
            self.problem(format!(
                "expected one window widget provider, found {}",
                providers.len()
            ));
            return;
        }
        let provider = providers[0];
        self.serial = self.serial.wrapping_add(1);
        self.send(
            provider,
            self.objects[&provider].interface,
            "inspect",
            &[
                Argument::Uint(self.serial),
                Argument::Fixed((position.0 * 256.0).round() as i32),
                Argument::Fixed((position.1 * 256.0).round() as i32),
            ],
        );
    }

    fn complete_widget_pick(&mut self, pick: u32, selection: Option<WidgetSelection>) {
        let Some(object) = self
            .objects
            .get(&pick)
            .copied()
            .filter(|object| object.interface.name == "seeddesk_widget_pick_v1")
        else {
            self.problem(format!("the window has no live widget picker {pick}"));
            return;
        };
        if let Some(selection) = selection {
            let encoded = serde_json::to_string(&selection).expect("encode desk widget selection");
            let parts = widget_payload_parts(&encoded);
            let (last, earlier) = parts.split_last().unwrap();
            for part in earlier {
                self.send(
                    pick,
                    object.interface,
                    "picked_chunk",
                    &[Argument::Str(Some((*part).to_owned()))],
                );
            }
            self.send(
                pick,
                object.interface,
                "picked",
                &[Argument::Str(Some((*last).to_owned()))],
            );
        } else {
            self.send(
                pick,
                object.interface,
                "cancelled",
                &[Argument::Str(Some("cancelled".to_owned()))],
            );
        }
    }

    fn announce_globals(&mut self, registry: u32) {
        let registry_interface = self.objects[&registry].interface;
        for (place, global) in self.globals.clone().into_iter().enumerate() {
            self.send(
                registry,
                registry_interface,
                "global",
                &[
                    Argument::Uint(u32::try_from(place + 1).expect("a handful of globals")),
                    Argument::Str(Some(global.name.to_owned())),
                    Argument::Uint(global.version),
                ],
            );
        }
    }

    /// What a freshly bound global says about itself before anything is asked.
    fn welcome(&mut self, id: u32, interface: &str, version: u32) {
        let described = self.objects[&id].interface;
        match interface {
            "wl_shm" => {
                for format in SHM_FORMATS {
                    self.send(id, described, "format", &[Argument::Uint(format)]);
                }
            }
            "wl_seat" => {
                self.send(
                    id,
                    described,
                    "capabilities",
                    &[Argument::Uint(SEAT_CAPABILITIES)],
                );
                if version >= 2 {
                    self.send(
                        id,
                        described,
                        "name",
                        &[Argument::Str(Some("seat0".to_owned()))],
                    );
                }
            }
            _ => {}
        }
    }

    /// Issue the token one committed request asked for. The desk issues every
    /// one, as SeedDesk does: whether a token is honoured is decided when it
    /// is redeemed, never by refusing to answer.
    fn issue_activation_token(&mut self, object: u32) {
        let Some(DeskObject { interface, .. }) = self.objects.get(&object).copied() else {
            return;
        };
        let mut issued = self.token_requests.remove(&object).unwrap_or_default();
        let place = {
            let mut tokens = self
                .issued_tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            issued.token = format!("desk-activation-{}", tokens.len() + 1);
            tokens.push(issued.clone());
            tokens.len() - 1
        };
        self.committed_tokens.insert(object, place);
        self.send(
            object,
            interface,
            "done",
            &[Argument::Str(Some(issued.token))],
        );
    }

    /// Answer one callback, which the answer destroys.
    fn finish_callback(&mut self, callback: u32) {
        let Some(DeskObject { interface, .. }) = self.objects.get(&callback).copied() else {
            return;
        };
        self.serial = self.serial.wrapping_add(1);
        self.send(callback, interface, "done", &[Argument::Uint(self.serial)]);
        self.forget(callback);
    }

    fn commit(&mut self, surface: u32) {
        if let Some(shown) = self.pending_host_cards.remove(&surface) {
            self.host_cards
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(shown);
        }
        if let Some(buffer) = self
            .attached
            .get(&surface)
            .copied()
            .filter(|buffer| *buffer != 0)
        {
            self.present(surface, buffer);
        }
        if let Some(buffer) = self.attached.remove(&surface) {
            let replaced = if buffer == 0 {
                self.shown.remove(&surface)
            } else {
                self.shown.insert(surface, buffer)
            };
            if let Some(replaced) = replaced.filter(|replaced| *replaced != buffer) {
                // The window may draw into a released buffer again.
                self.copy_shown(replaced);
                if let Some(DeskObject { interface, .. }) = self.objects.get(&replaced).copied() {
                    self.send(replaced, interface, "release", &[]);
                }
            }
        }
        for callback in self.frame_callbacks.remove(&surface).unwrap_or_default() {
            self.finish_callback(callback);
        }
        if let Some(role) = self.roles.get(&surface).copied() {
            if self.toplevels.contains_key(&role) && !self.configured.contains(&role) {
                self.configure_toplevel(role);
            }
        }
    }

    fn present(&mut self, surface: u32, buffer: u32) {
        let Some(shm) = self.shm_buffers.get(&buffer) else {
            // A buffer the desk never saw made from shared memory is not one
            // the window draws with; nothing of it can be shown.
            return;
        };
        if let Err(error) = shm.layout() {
            self.problem(format!(
                "the desk could not read a presented buffer: {error}"
            ));
            return;
        }
        let shown = ShownFrame {
            surface,
            buffer,
            memory: shm.clone(),
            logical: self.destinations.get(&surface).copied(),
            sequence: self.commits,
        };
        self.commits += 1;
        if self.window_surface() == Some(surface) {
            self.frames
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .shown = Some(shown);
        }
    }

    /// Copy the window's shown frame out before `object`, its buffer or its
    /// surface, goes: once released or destroyed, the memory is the window's
    /// to draw into again.
    fn copy_shown(&mut self, object: u32) {
        let result = {
            let mut frames = self.frames.lock().unwrap_or_else(PoisonError::into_inner);
            if !frames
                .shown
                .as_ref()
                .is_some_and(|shown| shown.buffer == object || shown.surface == object)
            {
                return;
            }
            frames.copy_shown()
        };
        if let Err(error) = result {
            self.problem(format!(
                "the desk could not read a presented buffer: {error}"
            ));
        }
    }

    fn set_scale(&mut self, scale: u32) {
        self.scale = Some(scale);
        for object in self.fractional_scales.clone() {
            self.tell_scale(object, scale);
        }
    }

    fn tell_scale(&mut self, object: u32, scale: u32) {
        if let Some(DeskObject { interface, .. }) = self.objects.get(&object).copied() {
            self.send(
                object,
                interface,
                "preferred_scale",
                &[Argument::Uint(scale)],
            );
        }
    }

    /// Announce SeedDesk's key-repeat schedule on a keyboard new enough to
    /// be told one.
    fn announce_repeat(&mut self, keyboard: u32) {
        let Some(DeskObject { interface, version }) = self.objects.get(&keyboard).copied() else {
            return;
        };
        if version >= 4 {
            self.send(
                keyboard,
                interface,
                "repeat_info",
                &[
                    Argument::Int(DESK_REPEAT_RATE),
                    Argument::Int(DESK_REPEAT_DELAY_MS),
                ],
            );
        }
    }

    /// Offer every form as one selection, the way a compositor relays the
    /// selection another client set: a new offer naming each type, then the
    /// selection event carrying it.
    fn offer_selection(&mut self, forms: Vec<(String, Vec<u8>)>) {
        let Some((device, device_object)) = self.data_device() else {
            self.problem("a selection was offered to a window with no data device".to_owned());
            return;
        };
        self.cancel_window_selection();
        let offer = self.next_server_object;
        self.next_server_object += 1;
        let offer_interface = WlDataOffer::interface();
        self.objects.insert(
            offer,
            DeskObject {
                interface: offer_interface,
                version: device_object.version,
            },
        );
        let device_interface = WlDataDevice::interface();
        self.send(
            device,
            device_interface,
            "data_offer",
            &[Argument::NewId(offer)],
        );
        for (mime, _) in &forms {
            self.send(
                offer,
                offer_interface,
                "offer",
                &[Argument::Str(Some(mime.clone()))],
            );
        }
        self.send(
            device,
            device_interface,
            "selection",
            &[Argument::Object(offer)],
        );
        self.selection = Some((offer, forms));
    }

    /// The window took the clipboard with `source`, or gave it up with none.
    /// The source it held before, if another, is cancelled, as a compositor
    /// cancels whatever a new selection replaces.
    fn take_window_selection(&mut self, source: u32) {
        if self.window_selection != Some(source) {
            self.cancel_window_selection();
        }
        if source != 0 {
            if !self.data_sources.contains_key(&source) {
                self.problem(format!(
                    "the window set the clipboard to {source}, which is no data source it offered forms of"
                ));
                return;
            }
            self.window_selection = Some(source);
        }
        self.publish_window_selection();
    }

    fn cancel_window_selection(&mut self) {
        let Some(source) = self.window_selection.take() else {
            return;
        };
        self.send(source, WlDataSource::interface(), "cancelled", &[]);
        self.publish_window_selection();
    }

    fn publish_window_selection(&self) {
        self.window_clipboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .offered = self
            .window_selection
            .and_then(|source| self.data_sources.get(&source))
            .cloned();
    }

    fn paste_window_selection(&mut self, mime: &str) {
        let Some(source) = self.window_selection else {
            return;
        };
        let mut ends = [0; 2];
        // SAFETY: `ends` has room for exactly the two descriptors `pipe2`
        // writes, and each is owned exactly once from the moment it returns.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            self.problem(format!(
                "the desk could not make a pipe to paste through: {}",
                io::Error::last_os_error()
            ));
            return;
        }
        // SAFETY: as above; `pipe2` succeeded, so both are open descriptors.
        let (reading, writing) =
            unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
        self.send(
            source,
            WlDataSource::interface(),
            "send",
            &[Argument::Str(Some(mime.to_owned())), Argument::Fd],
        );
        self.outgoing_descriptors.push(writing);
        self.window_clipboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pasted = Some(reading);
    }

    /// Writes on a separate thread because large selections can exceed the pipe buffer.
    fn send_selection_data(&mut self, mime: &str, pipe: OwnedFd) {
        self.selection_reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(mime.to_owned());
        let Some(data) = self.selection.as_ref().and_then(|(_, forms)| {
            forms
                .iter()
                .find(|(offered, _)| offered == mime)
                .map(|(_, data)| data.clone())
        }) else {
            self.problem(format!(
                "the window read the selection as {mime}, which it never offered"
            ));
            return;
        };
        let problems = Arc::clone(&self.problems);
        let spawned = thread::Builder::new()
            .name("mutator-test-desk-selection".to_owned())
            .spawn(move || {
                if let Err(error) = std::fs::File::from(pipe).write_all(&data) {
                    // A reader that stops early closes its end; that is the
                    // window's choice, not the desk's problem.
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        problems
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(format!("the desk could not write the selection: {error}"));
                    }
                }
            });
        if let Err(error) = spawned {
            self.problem(format!(
                "the desk could not start writing the selection: {error}"
            ));
        }
    }

    fn configure(&mut self, width: u32, height: u32, maximized: bool) {
        self.size = (width, height);
        self.maximized = maximized;
        let roles = self.toplevels.keys().copied().collect::<Vec<_>>();
        for role in roles {
            self.configure_toplevel(role);
        }
    }

    fn activate_window_menu(&mut self, tag: u32) {
        let menus = self
            .objects
            .iter()
            .filter(|(_, object)| object.interface.name == "seeddesk_window_menu_v1")
            .map(|(id, object)| (*id, object.interface))
            .collect::<Vec<_>>();
        if menus.is_empty() {
            self.problem("a window menu entry was picked, but the window has no menu".to_owned());
        }
        for (menu, interface) in menus {
            self.send(menu, interface, "activated", &[Argument::Uint(tag)]);
        }
    }

    fn press_trigger(&mut self) {
        let triggers = self
            .objects
            .iter()
            .filter(|(_, object)| object.interface.name == "seeddesk_press_trigger_v1")
            .map(|(id, object)| (*id, object.interface))
            .collect::<Vec<_>>();
        if triggers.is_empty() {
            self.problem("a press trigger was pressed, but the window declared none".to_owned());
        }
        for (trigger, interface) in triggers {
            self.send(trigger, interface, "triggered", &[]);
        }
    }

    fn enter_composition(&mut self) {
        let Some(surface) = self.window_surface() else {
            return;
        };
        for input in self.text_inputs.keys().copied().collect::<Vec<_>>() {
            if self.entered_inputs.insert(input) {
                self.send(
                    input,
                    seeddesk_protocol_clients::text_input::Input::interface(),
                    "enter",
                    &[Argument::Object(surface)],
                );
            }
        }
    }
    fn compose(&mut self, update: seeddesk_ui::composition::Update, serial: Option<u32>) {
        let inputs: Vec<_> = self.text_inputs.iter().map(|(i, s)| (*i, *s)).collect();
        for (input, current) in inputs {
            let interface = seeddesk_protocol_clients::text_input::Input::interface();
            if let Some(preedit) = &update.preedit {
                self.send(
                    input,
                    interface,
                    "preedit_string",
                    &[
                        Argument::Str(Some(preedit.text.clone())),
                        Argument::Int(preedit.cursor_begin),
                        Argument::Int(preedit.cursor_end),
                    ],
                );
            }
            if let Some(commit) = &update.commit {
                self.send(
                    input,
                    interface,
                    "commit_string",
                    &[Argument::Str(Some(commit.clone()))],
                );
            }
            if update.delete_before != 0 || update.delete_after != 0 {
                self.send(
                    input,
                    interface,
                    "delete_surrounding_text",
                    &[
                        Argument::Uint(update.delete_before),
                        Argument::Uint(update.delete_after),
                    ],
                );
            }
            self.send(
                input,
                interface,
                "done",
                &[Argument::Uint(serial.unwrap_or(current))],
            );
        }
    }
    fn composition_leave(&mut self) {
        let Some(surface) = self.window_surface() else {
            return;
        };
        for input in self.entered_inputs.iter().copied().collect::<Vec<_>>() {
            self.send(
                input,
                seeddesk_protocol_clients::text_input::Input::interface(),
                "leave",
                &[Argument::Object(surface)],
            );
        }
        self.entered_inputs.clear();
    }
    fn window_surface(&self) -> Option<u32> {
        self.roles
            .iter()
            .filter(|(_, role)| self.toplevels.contains_key(role))
            .map(|(surface, _)| *surface)
            .min()
    }

    fn data_device(&self) -> Option<(u32, DeskObject)> {
        self.objects
            .iter()
            .filter(|(_, object)| object.interface.name == "wl_data_device")
            .map(|(id, object)| (*id, *object))
            .min_by_key(|(id, _)| *id)
    }

    fn drag_over(&mut self, data: Vec<u8>, position: (f64, f64)) {
        let (Some(surface), Some((device, device_object))) =
            (self.window_surface(), self.data_device())
        else {
            self.problem(
                "a drag was brought over a window with no surface or no data device".to_owned(),
            );
            return;
        };
        let offer = self.next_server_object;
        self.next_server_object += 1;
        let offer_interface = WlDataOffer::interface();
        self.objects.insert(
            offer,
            DeskObject {
                interface: offer_interface,
                version: device_object.version,
            },
        );
        let place = {
            let mut drags = self.drags.lock().unwrap_or_else(PoisonError::into_inner);
            drags.push(DeskDrag::default());
            drags.len() - 1
        };
        self.drag = Some((offer, data, place));
        let device_interface = WlDataDevice::interface();
        self.send(
            device,
            device_interface,
            "data_offer",
            &[Argument::NewId(offer)],
        );
        self.send(
            offer,
            offer_interface,
            "offer",
            &[Argument::Str(Some(URI_LIST_MIME_TYPE.to_owned()))],
        );
        if device_object.version >= 3 {
            self.send(
                offer,
                offer_interface,
                "source_actions",
                &[Argument::Uint(DND_ACTION_COPY)],
            );
        }
        self.serial = self.serial.wrapping_add(1);
        let fixed = |value: f64| Argument::Fixed((value * 256.0).round() as i32);
        self.send(
            device,
            device_interface,
            "enter",
            &[
                Argument::Uint(self.serial),
                Argument::Object(surface),
                fixed(position.0),
                fixed(position.1),
                Argument::Object(offer),
            ],
        );
    }

    fn release_drag(&mut self) {
        let Some((device, _)) = self.data_device() else {
            self.problem("a drag was released over a window with no data device".to_owned());
            return;
        };
        let Some((offer, place)) = self.drag.as_ref().map(|(offer, _, place)| (*offer, *place))
        else {
            self.problem("a drag was released with none over the window".to_owned());
            return;
        };
        let accepted = {
            let drags = self.drags.lock().unwrap_or_else(PoisonError::into_inner);
            let drag = &drags[place];
            drag.accepted.as_deref() == Some(URI_LIST_MIME_TYPE)
                && drag
                    .actions
                    .is_some_and(|(actions, _)| actions & DND_ACTION_COPY != 0)
        };
        let device_interface = WlDataDevice::interface();
        if accepted {
            self.record_drag(offer, |drag| drag.dropped = true);
            self.send(device, device_interface, "drop", &[]);
        } else {
            self.send(device, device_interface, "leave", &[]);
        }
    }

    fn record_drag(&self, offer: u32, record: impl FnOnce(&mut DeskDrag)) {
        let Some((_, _, place)) = self.drag.as_ref().filter(|(current, ..)| *current == offer)
        else {
            return;
        };
        if let Some(drag) = self
            .drags
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(*place)
        {
            record(drag);
        }
    }

    /// Settle the action from what the window supports, as a compositor
    /// does against a source offering only a copy.
    fn choose_drag_action(&mut self, offer: u32, actions: u32, preferred: u32) {
        self.record_drag(offer, |drag| drag.actions = Some((actions, preferred)));
        if self
            .drag
            .as_ref()
            .is_some_and(|(current, ..)| *current == offer)
        {
            let chosen = actions & DND_ACTION_COPY;
            self.send(
                offer,
                WlDataOffer::interface(),
                "action",
                &[Argument::Uint(chosen)],
            );
        }
    }

    /// Write the offered data into the window's pipe and close it: a URI
    /// list is a few bytes, well inside what a pipe holds.
    fn send_drag_data(&mut self, offer: u32, mime: &str, pipe: OwnedFd) {
        let Some((_, data, _)) = self.drag.as_ref().filter(|(current, ..)| *current == offer)
        else {
            self.problem(format!(
                "the window read offer {offer}, which is not being dragged"
            ));
            return;
        };
        let data = data.clone();
        self.record_drag(offer, |drag| drag.received.push(mime.to_owned()));
        if mime != URI_LIST_MIME_TYPE {
            return;
        }
        if let Err(error) = std::fs::File::from(pipe).write_all(&data) {
            self.problem(format!(
                "the desk could not write the dragged data: {error}"
            ));
        }
    }

    fn configure_toplevel(&mut self, role: u32) {
        let (Some(toplevel), Some(role_object)) = (
            self.toplevels.get(&role).copied(),
            self.objects.get(&role).copied(),
        ) else {
            return;
        };
        let Some(toplevel_object) = self.objects.get(&toplevel).copied() else {
            return;
        };
        let mut states = vec![TOPLEVEL_ACTIVATED];
        if self.maximized {
            states.push(TOPLEVEL_MAXIMIZED);
        }
        if self.suspended {
            states.push(TOPLEVEL_SUSPENDED);
        }
        let (width, height) = self.size;
        self.send(
            toplevel,
            toplevel_object.interface,
            "configure",
            &[
                Argument::Int(i32::try_from(width).expect("a desk width fits i32")),
                Argument::Int(i32::try_from(height).expect("a desk height fits i32")),
                Argument::Array(
                    states
                        .iter()
                        .flat_map(|state| state.to_ne_bytes())
                        .collect(),
                ),
            ],
        );
        self.serial = self.serial.wrapping_add(1);
        self.send(
            role,
            role_object.interface,
            "configure",
            &[Argument::Uint(self.serial)],
        );
        self.configured.insert(role);
    }

    fn forget(&mut self, object: u32) {
        if self.objects.remove(&object).is_none() {
            return;
        }
        self.copy_shown(object);
        // An identity the desk created is the desk's to reuse, and is never
        // given back.
        if object < FIRST_SERVER_OBJECT {
            self.send(
                1,
                WlDisplay::interface(),
                "delete_id",
                &[Argument::Uint(object)],
            );
        }
        if self
            .drag
            .as_ref()
            .is_some_and(|(offer, ..)| *offer == object)
        {
            self.drag = None;
        }
        self.widget_providers.remove(&object);
        self.widget_providers
            .retain(|_, surface| *surface != object);
        self.widget_parts
            .retain(|(provider, _), _| *provider != object);
        self.frame_callbacks.remove(&object);
        for callbacks in self.frame_callbacks.values_mut() {
            callbacks.retain(|callback| *callback != object);
        }
        self.attached.remove(&object);
        self.attached.retain(|_, buffer| *buffer != object);
        self.shown.remove(&object);
        self.shown.retain(|_, buffer| *buffer != object);
        self.roles.remove(&object);
        self.roles.retain(|_, role| *role != object);
        self.toplevels.remove(&object);
        self.toplevels.retain(|_, toplevel| *toplevel != object);
        self.configured.remove(&object);
        self.staged_window_menus.remove(&object);
        self.pools.remove(&object);
        self.shm_buffers.remove(&object);
        self.viewports.remove(&object);
        self.destinations.remove(&object);
        self.fractional_scales.remove(&object);
        if self
            .selection
            .as_ref()
            .is_some_and(|(offer, _)| *offer == object)
        {
            self.selection = None;
        }
        self.data_sources.remove(&object);
        if self.window_selection == Some(object) {
            self.window_selection = None;
            self.publish_window_selection();
        }
        self.token_requests.remove(&object);
        if let Some(place) = self.committed_tokens.remove(&object) {
            if let Some(issued) = self
                .issued_tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(place)
            {
                issued.destroyed = true;
            }
        }
    }

    fn send(
        &mut self,
        object: u32,
        interface: &'static Interface,
        event: &str,
        arguments: &[Argument],
    ) {
        let Some(opcode) = interface
            .events
            .iter()
            .position(|message| message.name == event)
        else {
            self.problem(format!(
                "{}.{event} is not an event the desk can send",
                interface.name
            ));
            return;
        };
        let mut body = Vec::new();
        for argument in arguments {
            argument.encode(&mut body);
        }
        let length = u32::try_from(body.len() + 8).expect("a desk event fits the wire");
        let opcode = u32::try_from(opcode).expect("a handful of events");
        self.outgoing.extend_from_slice(&object.to_ne_bytes());
        self.outgoing
            .extend_from_slice(&((length << 16) | opcode).to_ne_bytes());
        self.outgoing.extend_from_slice(&body);
    }
}

mod tests {
    use super::*;

    #[test]
    fn a_request_body_reads_back_exactly_what_was_written() {
        let written = [
            Argument::Uint(7),
            Argument::Str(Some("wl_surface".to_owned())),
            Argument::Int(-3),
            Argument::Array(vec![1, 2, 3, 4, 5]),
            Argument::Str(None),
            Argument::NewId(40),
        ];
        let mut body = Vec::new();
        for argument in &written {
            argument.encode(&mut body);
        }
        let signature = [
            ArgumentType::Uint,
            ArgumentType::Str(wayland_client::backend::protocol::AllowNull::No),
            ArgumentType::Int,
            ArgumentType::Array,
            ArgumentType::Str(wayland_client::backend::protocol::AllowNull::Yes),
            ArgumentType::NewId,
        ];
        assert_eq!(parse(&signature, &body), Some(written.to_vec()));
        assert_eq!(parse(&signature, &body[..body.len() - 4]), None);
        body.extend_from_slice(&[0; 4]);
        assert_eq!(parse(&signature, &body), None);
    }

    #[test]
    fn the_desk_advertises_no_output_for_a_frame_to_be_monitored_on() {
        assert!(advertised_globals()
            .iter()
            .all(|global| global.name != "wl_output"));
    }
}
