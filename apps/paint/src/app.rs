//! `App` holds all Paint state and handles input via plain methods returning `Effect`s so tests run
//! headless without a window.
//! Compositor async clipboard round-trips live in `crate::main`, and hit-test `Layout`s come from
//! `crate::view`.

#[path = "tablet.rs"]
mod tablet;

use seeddesk_app_services::regional;
#[path = "qr_review.rs"]
pub mod qr_review;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use seeddesk_app_documents::document::{self, Flow};
use seeddesk_app_services::files;
use seeddesk_app_storage::homes as places;
pub use seeddesk_app_widgets::colour_picker::swatch::name as colour_name;
use seeddesk_app_widgets::colour_picker::{opaque, Picker};
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::field_input::{Host, Metrics, View};
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_widgets::number_field::{self, NumberField};
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_app_widgets::undo::{Applied, Direction, History};
use seeddesk_app_widgets::zoom_pan::{self, Extent, Placed, ZoomPan};
use seeddesk_app_widgets::{theme, tooltip};
use seeddesk_app_window::shell::{Pinch, PointerEventKind, BTN_LEFT, BTN_RIGHT};
use seeddesk_ui::appearance::{hex_rgb, parse_rgb};
use seeddesk_ui::{ButtonInteraction, ButtonState};

use crate::art::Icon;
use crate::formats;
use crate::geom::Rect;
use crate::image::{self, Flip, FloodArea, Image};
use crate::inspect::WidgetSource;
use crate::messages::{self, Notice};
use crate::text::Text;
#[cfg(test)]
use crate::tool::spray_amount_name;
use crate::tool::{
    tilt_name, tolerance_percent, with_opacity, Dashes, Edge, Selecting, Settings, Stroke, Tool,
    SIZES,
};
use crate::view::{Layout, Placement, FIT, PICTURE_VIEW};
use seeddesk_app_drawing::widget_source;

/// Definition-location anchors for "Point at..." inspection; placed beside each control's behaviour
/// in `app.rs` rather than layout.
pub const COMMAND_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const SIZE_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const PALETTE_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const PICTURE_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const SELECTION_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const FLOATING_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const HANDLE_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const DIALOG_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const PICKER_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
pub const TIP_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

pub const DEFAULT_WIDTH: i32 = 800;
pub const DEFAULT_HEIGHT: i32 = 600;

pub const RECENT_COLOURS: usize = 8;

/// Undo limits: each step retains a full image, so 192 MiB bounds large screenshots while 40 steps
/// prevents hundreds of tiny-edit entries.
const MAX_HISTORY_STEPS: usize = 40;
const MAX_HISTORY_BYTES: usize = 192 * 1024 * 1024;

/// Logical-pixel snap radius to close a polygon on its first corner, sized to match the ring drawn
/// around it.
const CLOSE_REACH: f64 = 8.0;

/// The colours offered under the picture. Two rows: greys along the top, and
/// the hues along the bottom.
pub const PALETTE: [u32; 32] = [
    0xff00_0000, // theme-ratchet: content
    0xff1c_1c1c, // theme-ratchet: content
    0xff3a_3a3a, // theme-ratchet: content
    0xff58_5858, // theme-ratchet: content
    0xff76_7676, // theme-ratchet: content
    0xff94_9494, // theme-ratchet: content
    0xffb2_b2b2, // theme-ratchet: content
    0xffd0_d0d0, // theme-ratchet: content
    0xffee_eeee, // theme-ratchet: content
    0xffff_ffff, // theme-ratchet: content
    0xff7f_3f00, // theme-ratchet: content
    0xffc0_7020, // theme-ratchet: content
    0xff40_2020, // theme-ratchet: content
    0xff80_4040, // theme-ratchet: content
    0xff00_0000, // theme-ratchet: content
    0xffb0_0000, // theme-ratchet: content
    0xffff_0000, // theme-ratchet: content
    0xffff_7f00, // theme-ratchet: content
    0xffff_ff00, // theme-ratchet: content
    0xff7f_ff00, // theme-ratchet: content
    0xff00_a000, // theme-ratchet: content
    0xff00_ffff, // theme-ratchet: content
    0xff00_7fff, // theme-ratchet: content
    0xff00_00ff, // theme-ratchet: content
    0xff4b_0082, // theme-ratchet: content
    0xff94_00d3, // theme-ratchet: content
    0xffff_00ff, // theme-ratchet: content
    0xffff_7f7f, // theme-ratchet: content
    0xffff_c0a0, // theme-ratchet: content
    0xffa0_c0ff, // theme-ratchet: content
    0xffc0_ffc0, // theme-ratchet: content
    image::TRANSPARENT,
];

pub use seeddesk_app_widgets::keys::KeyPress;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Put this picture, already a PNG, on the clipboard.
    OfferClipboard(u64, Vec<u8>),
    /// Resolve the still-current reviewed text immediately before publication.
    OfferQrCopy(crate::qr::CopyTarget),
    RequestPaste(u64),
    /// Close the window after there is no unsaved work, or after the person
    /// explicitly chose to discard it.
    Exit,
}

/// The chooser carries its originating document into the eventual export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileChoice {
    JpegExport { context: u64, quality: u8 },
}
type DocumentStep = document::Step<FileChoice>;

/// How often the window looks in on work under way whose result cannot wake
/// it ([`App::wait`]), which also steps the sign that it goes on.
pub const WORK_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// How long, in milliseconds, the window keeps looking for the receipt of a
/// copy of unsaved work it handed over; the copy's writer cannot wake it.
const COPY_RECEIPT_WINDOW_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Command(Command),
    Tool(Tool),
    ColumnScroll,
    Size(i32),
    Tolerance(u32),
    /// How much of the colour is laid down, in percent.
    Opacity(u32),
    StarPoints(u32),
    SprayAmount(u32),
    Selecting(Selecting),
    Tilt(i32),
    Dashes(Dashes),
    TextSize(u32),
    Edge(Edge),
    Filled,
    Swatch(usize),
    Recent(usize),
    Primary,
    Secondary,
    Picture,
    /// The room around the picture.
    Canvas,
    Handle(Handle),
    /// One of the handles round a selection, or round a picture waiting to
    /// be put down, which pull that piece larger or smaller.
    PieceHandle(Handle),
    Field(usize),
    Confirm,
    Cancel,
    Keep,
    Scale(i32),
    /// The button beside a failed export on the status line that writes the
    /// picture to that file again, bound to that failure's own number.
    RetryExport(u64),
    DismissExport(u64),
}

impl Target {
    const fn is_column_control(self) -> bool {
        matches!(
            self,
            Self::Tool(_)
                | Self::Size(_)
                | Self::Tolerance(_)
                | Self::Opacity(_)
                | Self::StarPoints(_)
                | Self::SprayAmount(_)
                | Self::Selecting(_)
                | Self::Tilt(_)
                | Self::Dashes(_)
                | Self::TextSize(_)
                | Self::Edge(_)
                | Self::Filled
        )
    }

    const fn is_button(self) -> bool {
        self.is_column_control()
            || matches!(
                self,
                Self::Command(_)
                    | Self::RetryExport(_)
                    | Self::DismissExport(_)
                    | Self::Confirm
                    | Self::Cancel
                    | Self::Keep
                    | Self::Scale(_)
                    | Self::Swatch(_)
                    | Self::Recent(_)
                    | Self::Primary
                    | Self::Secondary
            )
    }
}

/// Hover tooltip for icon-only controls: provides name, detail, and anchor box that `crate::view`
/// positions the tip panel beside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tip {
    pub name: String,
    pub detail: &'static str,
    pub anchor: Rect,
}

/// Canvas resize handles on all 8 edges/corners so pixels can be added/cropped on any side without
/// resampling (see `App::recanvas_to`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Handle {
    pub const ALL: [Self; 8] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Left,
        Self::Right,
        Self::BottomLeft,
        Self::Bottom,
        Self::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        messages::text(match self {
            Self::TopLeft => "Top left corner handle",
            Self::Top => "Top edge handle",
            Self::TopRight => "Top right corner handle",
            Self::Left => "Left edge handle",
            Self::Right => "Right edge handle",
            Self::BottomLeft => "Bottom left corner handle",
            Self::Bottom => "Bottom edge handle",
            Self::BottomRight => "Bottom right corner handle",
        })
    }

    pub fn piece_label(self) -> &'static str {
        messages::text(match self {
            Self::TopLeft => "Top left corner of the selection",
            Self::Top => "Top edge of the selection",
            Self::TopRight => "Top right corner of the selection",
            Self::Left => "Left edge of the selection",
            Self::Right => "Right edge of the selection",
            Self::BottomLeft => "Bottom left corner of the selection",
            Self::Bottom => "Bottom edge of the selection",
            Self::BottomRight => "Bottom right corner of the selection",
        })
    }

    pub const fn pull(self) -> (i32, i32) {
        match self {
            Self::TopLeft => (-1, -1),
            Self::Top => (0, -1),
            Self::TopRight => (1, -1),
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
            Self::BottomLeft => (-1, 1),
            Self::Bottom => (0, 1),
            Self::BottomRight => (1, 1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    New,
    Open,
    Save,
    Print,
    SaveAs,
    Paste,
    Copy,
    Cut,
    Undo,
    Redo,
    Crop,
    Resize,
    FlipAcross,
    FlipDown,
    RotateClockwise,
    RotateCounterclockwise,
    ExportJpeg,
    Delete,
    SelectAll,
    Deselect,
    ZoomOut,
    ZoomIn,
    ZoomActual,
    ZoomFit,
    ReadQr,
    RetryRecovery,
    Pixelate,
}

/// Pixelate block size: 1/3 of the shorter side, clamped to `PIXELATION_LEAST` (16px, wider than
/// 2x-DPI screen text so writing stays hidden) .. `PIXELATION_MOST` (64px, keeping rough colours on
/// large regions).
pub fn pixelation_block(area: Rect) -> i32 {
    (area.width.min(area.height) / 3).clamp(PIXELATION_LEAST, PIXELATION_MOST)
}

pub const PIXELATION_LEAST: i32 = 16;
pub const PIXELATION_MOST: i32 = 64;

pub const JPEG_QUALITY: u8 = 85;

/// Bit masks stay clear of tool/contextual IDs and shared top command ranges.
const RETRY_EXPORT_COMMAND: u32 = 0x4000_0000;
const DISMISS_EXPORT_COMMAND: u32 = 0x8000_0000;
const EXPORT_FAILURE_MASK: u32 = 0x3fff_ffff;

impl Command {
    /// Toolbar buttons in priority order: narrow windows drop items from the tail, so common
    /// actions lead and key-bound file commands sit last.
    pub const BAR: [Self; 13] = [
        Self::Paste,
        Self::Copy,
        Self::Cut,
        Self::Undo,
        Self::Redo,
        Self::Crop,
        Self::Resize,
        Self::FlipAcross,
        Self::FlipDown,
        Self::New,
        Self::Open,
        Self::Save,
        Self::Print,
    ];

    pub const ZOOM: [Self; 4] = [Self::ZoomOut, Self::ZoomActual, Self::ZoomIn, Self::ZoomFit];

    #[cfg(test)]
    pub const ALL: [Self; 27] = [
        Self::New,
        Self::Open,
        Self::Save,
        Self::Print,
        Self::SaveAs,
        Self::Paste,
        Self::Copy,
        Self::Cut,
        Self::Undo,
        Self::Redo,
        Self::Crop,
        Self::Resize,
        Self::FlipAcross,
        Self::FlipDown,
        Self::RotateClockwise,
        Self::RotateCounterclockwise,
        Self::ExportJpeg,
        Self::Delete,
        Self::Pixelate,
        Self::SelectAll,
        Self::Deselect,
        Self::ZoomOut,
        Self::ZoomIn,
        Self::ZoomActual,
        Self::ZoomFit,
        Self::ReadQr,
        Self::RetryRecovery,
    ];

    pub fn label(self) -> &'static str {
        messages::text(match self {
            Self::ReadQr => "Read QR codes",
            Self::RetryRecovery => "Retry protecting unsaved work",
            Self::New => "New",
            Self::Open => "Open…",
            Self::Save => "Save",
            Self::SaveAs => "Save as…",
            Self::Print => "Print…",
            Self::Paste => "Paste",
            Self::Copy => "Copy",
            Self::Cut => "Cut",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::Crop => "Crop",
            Self::Resize => "Resize…",
            Self::FlipAcross => "Flip left to right",
            Self::FlipDown => "Flip upside down",
            Self::RotateClockwise => "Rotate clockwise",
            Self::RotateCounterclockwise => "Rotate counterclockwise",
            Self::ExportJpeg => "Export as JPEG…",
            Self::Delete => "Clear",
            Self::Pixelate => "Pixelate",
            Self::SelectAll => "Select all",
            Self::Deselect => "Drop selection",
            Self::ZoomOut => "Zoom out",
            Self::ZoomIn => "Zoom in",
            Self::ZoomActual => "Actual size",
            Self::ZoomFit => "Fit in the window",
        })
    }

    pub fn hint(self) -> &'static str {
        messages::text(match self {
            Self::ReadQr => "Read the QR codes in the selection, or in the whole picture, as text you can copy",
            Self::RetryRecovery => {
                "Try again to keep the copy that protects unsaved work, or to look for work an earlier window left unsaved"
            }
            Self::New => "Start again on an empty picture",
            Self::Open => "Choose another picture to open in this window",
            Self::Save => "Save this picture as a PNG file",
            Self::Paste => "Paste the picture on the clipboard",
            Self::Copy => "Copy the selection, or the whole picture",
            Self::Cut => "Copy the selection and clear it",
            Self::Undo => "Undo the last change",
            Self::Redo => "Repeat the last change that was undone",
            Self::Crop => "Keep only what is selected",
            Self::Resize => "Give the picture a new size",
            Self::Print => "Print the current picture",
            Self::SaveAs => "Save this picture as another PNG file",
            Self::FlipAcross => {
                "Mirror the selection or the pasted picture, or else the whole picture, left to right"
            }
            Self::FlipDown => {
                "Turn the selection or the pasted picture, or else the whole picture, upside down"
            }
            Self::RotateClockwise => {
                "Turn the whole picture a quarter turn clockwise; Undo turns it back"
            }
            Self::RotateCounterclockwise => {
                "Turn the whole picture a quarter turn counterclockwise; Undo turns it back"
            }
            Self::ExportJpeg => {
                "Write a copy of the picture as a JPEG file. JPEG is lossy: the copy is smaller but loses a little detail, at quality 85, and transparent parts become white. The picture you are working on stays as it is."
            }
            Self::Delete => "Clear the selection to the second colour",
            Self::Pixelate => {
                "Hide the selection under coarse blocks of colour, so writing and faces in it can no longer be made out. Only the blocks are kept; to hide something completely, draw a filled box over it."
            }
            Self::SelectAll => "Select the whole picture",
            Self::Deselect => "Drop the selection",
            Self::ZoomOut => "Show the picture smaller",
            Self::ZoomIn => "Show the picture larger",
            Self::ZoomActual => "Show the picture at its own size",
            Self::ZoomFit => "Fit the whole picture in the window",
        })
    }

    /// Returns `None` intentionally for 8 keyboard/palette-only commands (toolbar width budget) and
    /// for `ZoomActual` (whose button renders the live numeric zoom instead of an icon).
    pub const fn icon(self) -> Option<Icon> {
        Some(match self {
            Self::New => Icon::New,
            Self::Open => Icon::Open,
            Self::Save => Icon::Save,
            Self::Print => return None,
            Self::Paste => Icon::Paste,
            Self::Copy => Icon::Copy,
            Self::Cut => Icon::Cut,
            Self::Undo => Icon::Undo,
            Self::Redo => Icon::Redo,
            Self::Crop => Icon::Crop,
            Self::Resize => Icon::Resize,
            Self::FlipAcross => Icon::FlipAcross,
            Self::FlipDown => Icon::FlipDown,
            Self::ZoomOut => Icon::ZoomOut,
            Self::ZoomIn => Icon::ZoomIn,
            Self::ZoomFit => Icon::ZoomFit,
            Self::SaveAs
            | Self::ReadQr
            | Self::RetryRecovery
            | Self::RotateClockwise
            | Self::RotateCounterclockwise
            | Self::ExportJpeg
            | Self::Delete
            | Self::Pixelate
            | Self::SelectAll
            | Self::Deselect
            | Self::ZoomActual => return None,
        })
    }
}

/// A picture waiting to be put down, which is what a paste is until it is,
/// and what a selection being dragged about is while it is being dragged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Floating {
    pub image: Image,
    /// Where its top left corner stands, in picture pixels.
    pub x: i32,
    pub y: i32,
    /// Where it was lifted off this picture, when it was: a selection being
    /// moved left a hole behind it, and taking the move back has to put that
    /// hole back as well as this.
    pub lifted: Option<Rect>,
    /// The picture and selection before lifting, retained across resizes.
    pub origin: Option<(std::sync::Arc<Image>, Rect)>,
}

impl Floating {
    pub const fn bounds(&self) -> Rect {
        Rect::new(self.x, self.y, self.image.width(), self.image.height())
    }
}

/// Multi-click polygon/curve draft that outlives mouse-up (unlike `Drag::Shape`), previewing edges
/// plus a segment to the pointer over pre-stroke `base`.
#[derive(Clone, Debug)]
pub struct PolygonDraft {
    /// The picture as it stood before the first corner: what every preview
    /// is drawn over, and what one undo takes the finished polygon back to.
    base: Image,
    /// The corners clicked so far, in picture pixels, in the order they were
    /// clicked.
    pub corners: Vec<(i32, i32)>,
    secondary: bool,
    /// Whether it is drawn as one smooth curve through its points rather than
    /// with straight sides: begun with the curve tool rather than the polygon.
    smooth: bool,
}

impl PolygonDraft {
    /// Closes the polygon only if window-space `point` is within snap reach of the first corner and
    /// closer to it than halfway to any other corner (prevents accidental closure on small shapes).
    fn closes_at(&self, placement: &Placement, point: (f64, f64)) -> bool {
        if self.corners.len() < 3 {
            return false;
        }
        let window = |corner: (i32, i32)| {
            placement.window_point(f64::from(corner.0) + 0.5, f64::from(corner.1) + 0.5)
        };
        let first = window(self.corners[0]);
        let reach = self.corners[1..]
            .iter()
            .map(|corner| {
                let other = window(*corner);
                (other.0 - first.0).hypot(other.1 - first.1) / 2.0
            })
            .fold(CLOSE_REACH, f64::min);
        (first.0 - point.0).hypot(first.1 - point.1) <= reach
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choosing {
    First,
    Second,
}

#[derive(Clone, Debug)]
pub struct Picking {
    pub picker: Picker,
    pub digits: Field,
    pub choosing: Choosing,
    dragging: Option<PickerPart>,
    /// The colour it held before the picker opened, which Escape puts back.
    before: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerPart {
    Square,
    Strip,
}

/// How many pixels a piece being pulled larger or smaller may have before
/// following the pointer only samples it, rather than resampling it at every
/// step: about the most that is resampled faster than a pointer moves.
const LIVE_RESAMPLE_PIXELS: i64 = 250_000;

/// Moves the dragged side/corner with opposite anchor fixed; corners preserve aspect ratio.
/// Clamped to `1..=image::MAX_DIMENSION` and intentionally never flips when pulled past the far
/// side.
fn pulled_piece(handle: Handle, from: Rect, moved: (f64, f64)) -> Rect {
    let (across, down) = handle.pull();
    let longest = f64::from(image::MAX_DIMENSION);
    let wide = f64::from(from.width.max(1));
    let high = f64::from(from.height.max(1));
    let mut width = f64::from(across).mul_add(moved.0, wide).clamp(1.0, longest);
    let mut height = f64::from(down).mul_add(moved.1, high).clamp(1.0, longest);
    if across != 0 && down != 0 {
        let factor = (width.mul_add(wide, height * high) / wide.mul_add(wide, high * high))
            .clamp(1.0 / wide.min(high), longest / wide.max(high));
        width = wide * factor;
        height = high * factor;
    }
    let width = (width.round() as i32).clamp(1, image::MAX_DIMENSION);
    let height = (height.round() as i32).clamp(1, image::MAX_DIMENSION);
    let x = if across < 0 {
        from.right() - width
    } else {
        from.x
    };
    let y = if down < 0 {
        from.bottom() - height
    } else {
        from.y
    };
    Rect::new(x, y, width, height)
}

#[derive(Clone, Debug)]
struct Step {
    image: Image,
    selection: Option<Rect>,
    shape: Option<Arc<FloodArea>>,
    floating: Option<Floating>,
    /// The picture as it stood before the pasted picture now floating above
    /// it arrived, so undoing the paste is an ordinary step Redo can follow.
    before_paste: bool,
}

#[derive(Clone, Debug)]
pub struct DeferredDrag {
    start: (f64, f64),
    at: (f64, f64),
    points: Vec<(f64, f64)>,
    secondary: bool,
    tool: Tool,
    settings: Settings,
    secondary_colour: u32,
    released: bool,
}
impl DeferredDrag {
    fn record_point(&mut self, x: f64, y: f64) {
        if self.at != (x, y) {
            self.points.push((x, y));
        }
        self.at = (x, y);
    }
}
type DeferredGesture = Rc<std::cell::RefCell<DeferredDrag>>;

#[derive(Clone, Debug)]
pub enum Drag {
    Deferred(DeferredGesture),
    Freehand(Box<Stroke>),
    /// Pulling out a shape. `base` is the picture as it was when the drag
    /// began, which the shape is redrawn over on every step and which the
    /// undo history keeps when the button comes up.
    Shape {
        start: (i32, i32),
        base: Image,
        settings: Settings,
    },
    /// Waiting for the worker to discover a clicked shape.
    Choosing,
    Select {
        start: (i32, i32),
    },
    Move {
        /// Where in the floating picture it was taken hold of.
        grab: (i32, i32),
        /// Selection to lift once the pointer actually moves; a stationary click leaves both the
        /// picture and selection untouched.
        lift: Option<Rect>,
    },
    /// Pulling a gradient across one area. `area` is measured once, on the
    /// picture as it was when the drag began, and `base` is that picture,
    /// which the gradient is laid over again on every step.
    Gradient {
        from: (f64, f64),
        area: Arc<std::sync::Mutex<Option<Arc<FloodArea>>>>,
        base: Image,
        secondary: bool,
    },
    Resize {
        handle: Handle,
        /// Where on the picture the handle was taken hold of. A handle stands
        /// beside the edge it moves rather than on it, so the edge follows how
        /// far the pointer has come instead of jumping to where it is.
        grab: (f64, f64),
        /// The part of the picture that would be kept, in picture pixels,
        /// which reaches outside it wherever the canvas is being grown.
        area: Rect,
    },
    Scale {
        handle: Handle,
        /// Where on the picture the handle was taken hold of, so the side it
        /// pulls follows how far the pointer has come from there.
        grab: (f64, f64),
        from: Rect,
        /// Original unscaled piece so repeated drag steps never degrade quality; `None` until the
        /// handle moves so a plain click leaves the picture untouched.
        original: Option<Image>,
    },
}

/// Active text-tool session delegating editing/clipboard to shared `Field` and compositing live
/// over pre-click `base` (Enter commits, Escape reverts).
pub struct Lettering {
    /// The picture as it stood before the click: what the words are laid over
    /// every time they change, and what one undo takes them back to.
    base: Image,
    /// Where the click was, in picture pixels: the left end of the line, half
    /// way up its capital letters.
    at: (i32, i32),
    pub field: Field,
    /// Whether it was begun with the right button, which letters in the second
    /// colour.
    secondary: bool,
    measure: OnPicture,
}

impl Lettering {
    /// Where the line the letters stand on begins, at `size`: a little below
    /// the click, so that the click marks the middle of the capital letters
    /// rather than their feet.
    const fn baseline(&self, size: u32) -> (i32, i32) {
        (self.at.0, self.at.1 + (size as i32 * 3 + 4) / 8)
    }
}

/// How far above its line the picture's face reaches, and how far below it,
/// as shares of its size: what the caret spans, from the top of a capital to
/// the foot of a descender.
const LETTER_ASCENT: f64 = 0.93;
const LETTER_DESCENT: f64 = 0.24;

/// Measures lettering using the picture's font scaled by zoom so the shared Field places its caret
/// and reads pointer hits on the zoomed canvas letters rather than UI text coordinates.
struct OnPicture {
    text: Rc<Text>,
    zoom: Cell<f64>,
}

impl Metrics for OnPicture {
    fn line_layout(
        &self,
        text: &str,
        size: f32,
    ) -> Option<Arc<seeddesk_ui::text_layout::LineLayout>> {
        self.line_shaper(size)
            .map(|shaper| Arc::new(shaper.shape(text)))
    }

    fn line_shaper(&self, size: f32) -> Option<seeddesk_app_drawing::text::LineShaper> {
        self.text.content_line_shaper(size)?.scaled(self.zoom.get())
    }

    fn layout_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut key = std::collections::hash_map::DefaultHasher::new();
        self.text.content_layout_key().hash(&mut key);
        self.zoom.get().to_bits().hash(&mut key);
        key.finish()
    }

    fn measure(&self, text: &str, size: f32) -> i32 {
        (f64::from(self.text.content_width(text, size)) * self.zoom.get()).round() as i32
    }
}

/// Which panel is in front of the picture. **Save changes?** is not one of
/// them: that question is the shared document flow's ([`App::document`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Resize,
}

impl Panel {
    pub fn title(self) -> &'static str {
        match self {
            Self::Resize => crate::messages::text("Resize the picture"),
        }
    }

    pub fn confirm(self) -> &'static str {
        match self {
            Self::Resize => crate::messages::text("Resize"),
        }
    }

    pub fn fields(self) -> [&'static str; 2] {
        match self {
            Self::Resize => [
                crate::messages::text("Width"),
                crate::messages::text("Height"),
            ],
        }
    }
}

#[derive(Clone, Debug)]
pub struct Dialog {
    pub panel: Panel,
    pub fields: Vec<NumberField>,
    pub focus: usize,
    /// Whether a resize keeps the picture's proportions.
    pub keep: bool,
}

impl Dialog {
    fn resize(image: &Image) -> Self {
        Self {
            panel: Panel::Resize,
            fields: vec![size_field(image.width()), size_field(image.height())],
            focus: 0,
            keep: true,
        }
    }

    fn number(&self, index: usize) -> Option<i32> {
        self.fields
            .get(index)?
            .typed()
            .map(|value| value.round() as i32)
    }
}

fn size_field(value: i32) -> NumberField {
    let mut number = NumberField::whole(i64::from(value), 1, i64::from(image::MAX_DIMENSION));
    number.set_format(number.format().with_unit("px"));
    number
}

/// Matches `formats::read_extensions()` so file panels only offer picture formats Paint can
/// actually open.
pub fn pictures() -> files::Filter {
    files::Filter::named(
        crate::messages::text("Pictures"),
        formats::read_extensions(),
    )
}

pub fn written() -> files::Filter {
    files::Filter::named(
        crate::messages::text("PNG pictures"),
        [formats::WRITTEN_EXTENSION],
    )
}

/// Reads any supported format and writes PNG in the Pictures folder; a picture opened from another
/// format is saved as a PNG beside it, never overwriting the old extension with PNG bytes.
pub fn document_kind() -> document::Kind {
    let home = places::home();
    let pictures_folder = places::user_directory(&home, "XDG_PICTURES_DIR", "Pictures");
    let folder = if pictures_folder.is_dir() {
        pictures_folder
    } else {
        home
    };
    document::Kind::new(crate::TITLE, "picture", written(), "seeddesk-paint")
        .with_app_message(seeddesk_app_services::regional::OwnedMessage::new(
            &crate::messages::CATALOG,
            "Paint",
            &[],
            None,
        ))
        .opening([pictures()])
        .starting_in(folder)
        .copies_up_to(u64::MAX)
}

#[derive(Clone)]
struct ReadJob {
    path: PathBuf,
    receipt: document::ReadReceipt,
}
#[derive(Debug)]
struct ReadReply {
    path: PathBuf,
    receipt: document::ReadReceipt,
    missing: bool,
    result: Result<Image, crate::messages::Notice>,
}
#[cfg(test)]
pub(crate) type ReadScript = Rc<std::cell::RefCell<Vec<Box<dyn FnOnce(Image)>>>>;
/// Pending picture opens; storage queues admit at most 2 stalled reads, and a newer Open drops
/// unstarted reads and signals in-flight ones to cancel.
struct Reads {
    shared: seeddesk_app_storage::saved::Reads,
    current: Option<(ReadJob, seeddesk_app_storage::saved::ReadTask<ReadReply>)>,
    #[cfg(test)]
    executor: Box<dyn FnMut(ReadJob) -> seeddesk_app_storage::saved::ReadTask<ReadReply>>,
}
impl Reads {
    fn new() -> Self {
        Self {
            shared: seeddesk_app_storage::saved::Reads::new(),
            current: None,
            #[cfg(test)]
            executor: Box::new(|job| {
                seeddesk_app_storage::saved::ReadTask::ready(Ok(read_picture(job)))
            }),
        }
    }
    fn submit(&mut self, job: ReadJob) {
        // Each receipt owns its own task. Dropping an older handle never waits
        // for its filesystem call, and its worker cannot publish into this one.
        self.cancel();
        #[cfg(test)]
        let task = (self.executor)(job.clone());
        #[cfg(not(test))]
        let task = {
            let read = job.clone();
            // The worker opens exactly what the storage cell reached,
            // through the name it holds, never the name asked for.
            self.shared.submit(
                job.path.clone(),
                "opening the picture",
                move |stop, reached| Ok(read_picture_at(read, reached, || stop.is_cancelled())),
            )
        };
        self.current = Some((job, task));
    }
    fn poll(&mut self) -> Option<(ReadJob, Result<ReadReply, crate::messages::Notice>)> {
        let (_, task) = self.current.as_ref()?;
        let answer = task.poll()?;
        let (job, _) = self.current.take().unwrap();
        Some((job, answer.map_err(Into::into)))
    }
    fn cancel(&mut self) {
        self.current = None;
        self.shared.cancel();
    }
}

#[cfg(test)]
fn read_picture(job: ReadJob) -> ReadReply {
    let path = job.path.clone();
    read_picture_at(job, &path, || false)
}

/// Read only reached (the storage-admitted path), never job.path.
fn read_picture_at(job: ReadJob, reached: &Path, stopped: impl Fn() -> bool) -> ReadReply {
    let cancelled = || messages::plain("Opening the picture was cancelled.");
    let read = if stopped() {
        None
    } else {
        formats::read_at(reached, &job.path, &stopped)
    };
    let (result, missing) = match read {
        Some(result) if !stopped() => {
            let missing = result.is_err() && !reached.exists();
            (result, missing)
        }
        _ => (Err(cancelled()), false),
    };
    ReadReply {
        path: job.path,
        receipt: job.receipt,
        missing,
        result,
    }
}

#[derive(Clone)]
enum ImageOperation {
    Resize(i32, i32),
    Rotate(u8),
    Canvas(Rect),
    Floating { from: Rect, area: Rect, quick: bool },
}
struct FloatingScale {
    id: u64,
    released: bool,
    moved: bool,
    after: std::collections::VecDeque<AfterScale>,
}
struct PendingSave {
    path: PathBuf,
    permit: document::PreparedSave,
}
enum AfterScale {
    Land,
    Save(PendingSave),
    Export(PathBuf, u8),
    Rotate(bool),
    Paste(Image),
    Copy(bool),
    Flip(Flip),
    Gesture(DeferredGesture),
}
enum AfterRegion {
    Save(PendingSave),
    Export(PathBuf, u8),
    Paste(Image),
    Gesture(DeferredGesture),
    Shape((i32, i32), u32, ShapeWait),
}
#[derive(Default)]
struct WholeTransform {
    id: u64,
    save: Option<PendingSave>,
    export: Option<(PathBuf, u8)>,
    follow_turns: u8,
    leave: Option<AfterTransform>,
}
enum AfterTransform {
    Command(Command),
    Close,
    Open(PathBuf),
}
struct PendingCopy {
    id: u64,
    context: u64,
    revision: u64,
    size: (i32, i32),
    cut: Option<(Rect, Option<Arc<FloodArea>>, u32)>,
}
#[derive(Clone)]
enum CopyPart {
    Whole,
    Area(Rect),
    Shape(Arc<FloodArea>),
}
#[derive(Clone)]
struct CopyJob {
    id: u64,
    image: Image,
    part: CopyPart,
}
fn work_copy(job: CopyJob) -> Result<Vec<u8>, crate::messages::Notice> {
    let part = match &job.part {
        CopyPart::Whole => Ok(job.image.clone()),
        CopyPart::Area(area) => job.image.cropped(*area),
        CopyPart::Shape(shape) => job.image.cut_out(shape),
    };
    part.and_then(|part| formats::encode(&part))
}
#[derive(Clone)]
struct PasteJob {
    id: u64,
    context: u64,
    bytes: Arc<Vec<u8>>,
}
fn work_paste(job: PasteJob) -> Result<Image, crate::messages::Notice> {
    formats::decode(&job.bytes)
}
/// The document's own file, read again for a clean window: because another
/// program changed it, or before a Save that would otherwise write pixels
/// older than what the file holds now.
#[derive(Clone)]
struct RefreshJob {
    receipt: document::RefreshReceipt,
    context: u64,
    before_save: bool,
}
fn work_refresh(job: RefreshJob) -> Result<Option<Image>, crate::messages::Notice> {
    let path = job.receipt.path();
    match formats::read(path) {
        Ok(image) => Ok(Some(image)),
        Err(_) if !path.exists() => Ok(None),
        Err(trouble) => Err(trouble),
    }
}
/// A crashed window's copy, read and checked whole away from the window
/// before anything of it is adopted.
#[derive(Clone)]
struct RecoveryJob {
    context: u64,
    revision: u64,
    recovery: Arc<document::Recovery>,
}
fn work_recovery(job: RecoveryJob) -> Result<crate::recovery::Copy, crate::messages::Notice> {
    crate::recovery::Copy::decode(&job.recovery.bytes)
}
#[derive(Clone)]
struct ImageJob {
    context: u64,
    revision: u64,
    id: u64,
    base: Image,
    operation: ImageOperation,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}
fn work_image(job: ImageJob) -> Result<Image, crate::messages::Notice> {
    let cancelled = || job.cancel.load(std::sync::atomic::Ordering::Relaxed);
    if cancelled() {
        return Err(messages::plain("The picture operation was cancelled."));
    }
    match job.operation {
        ImageOperation::Resize(width, height) => job.base.resampled_until(width, height, cancelled),
        ImageOperation::Canvas(area) => job.base.on_canvas(area, image::WHITE),
        ImageOperation::Rotate(turns) => job.base.turned_until(turns, cancelled),
        ImageOperation::Floating { area, quick, .. } => {
            if quick {
                job.base.sampled(area.width, area.height)
            } else {
                job.base.resampled_until(area.width, area.height, cancelled)
            }
        }
    }
}

#[derive(Clone)]
struct ShapeWait {
    at: (f64, f64),
    released: bool,
}

type AreaCache = Arc<std::sync::Mutex<Option<Arc<FloodArea>>>>;
#[derive(Clone)]
enum RegionOperation {
    Fill {
        point: (i32, i32),
        colour: u32,
        tolerance: u32,
    },
    Choose {
        point: (i32, i32),
        tolerance: u32,
    },
    Gradient {
        from: (f64, f64),
        to: (f64, f64),
        colours: (u32, u32),
        tolerance: u32,
        finished: bool,
    },
}
#[derive(Clone)]
struct RegionJob {
    context: u64,
    revision: u64,
    id: u64,
    base: Image,
    operation: RegionOperation,
    area: AreaCache,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}
struct RegionReply {
    image: Option<Image>,
    area: Option<Arc<FloodArea>>,
    changed: bool,
}
fn work_region(job: RegionJob) -> Result<RegionReply, crate::messages::Notice> {
    let cancelled = || job.cancel.load(std::sync::atomic::Ordering::Relaxed);
    if cancelled() {
        return Err(messages::plain("The picture operation was cancelled."));
    }
    let (point, tolerance) = match job.operation {
        RegionOperation::Fill {
            point,
            colour,
            tolerance,
        } => {
            if colour >> 24 == 0
                || !job.base.bounds().holds_pixel(point.0, point.1)
                || (tolerance == 0
                    && image::blend(job.base.pixel(point.0, point.1), colour, 1.0)
                        == job.base.pixel(point.0, point.1))
            {
                return Ok(RegionReply {
                    image: None,
                    area: None,
                    changed: false,
                });
            }
            (point, tolerance)
        }
        RegionOperation::Choose { point, tolerance } => (point, tolerance),
        RegionOperation::Gradient {
            from, tolerance, ..
        } => ((from.0.floor() as i32, from.1.floor() as i32), tolerance),
    };
    let cached = job
        .area
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let area = match cached {
        Some(area) => Some(area),
        None => job
            .base
            .flood_area_until(point.0, point.1, tolerance, cancelled)?
            .map(Arc::new),
    };
    *job.area.lock().unwrap_or_else(|error| error.into_inner()) = area.clone();
    let Some(area) = area else {
        return Ok(RegionReply {
            image: None,
            area: None,
            changed: false,
        });
    };
    if matches!(job.operation, RegionOperation::Choose { .. }) {
        return Ok(RegionReply {
            image: None,
            area: Some(area),
            changed: false,
        });
    }
    let mut image = job.base.clone();
    let changed = match job.operation {
        RegionOperation::Fill { colour, .. } => {
            image.paint_area_until(&area, image::Paint::Over, |_, _| colour, cancelled)?
        }
        RegionOperation::Gradient {
            from, to, colours, ..
        } => image.gradient_until(&area, from, to, colours.0, colours.1, cancelled)?,
        RegionOperation::Choose { .. } => unreachable!(),
    };
    Ok(RegionReply {
        image: Some(image),
        area: Some(area),
        changed,
    })
}

pub struct App {
    qr: qr_review::Qr,
    pub(crate) qr_panel: crate::qr_panel::QrPanel,
    reads: Reads,
    defer_startup_recovery: bool,
    #[cfg(test)]
    save_script: Option<document::SaveScript>,
    image_work: crate::work::Lane<ImageJob, Result<Image, crate::messages::Notice>>,
    image_work_id: u64,
    image_work_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    floating_scale: Option<FloatingScale>,
    whole_transform: Option<WholeTransform>,
    copy_id: u64,
    pending_copy: Option<PendingCopy>,
    recovery_retry: Option<document::RecoveryRetry>,
    copy_work: crate::work::Lane<CopyJob, Result<Vec<u8>, crate::messages::Notice>>,
    paste_id: u64,
    paste_work: crate::work::Lane<PasteJob, Result<Image, crate::messages::Notice>>,
    recovery_work:
        crate::work::Lane<RecoveryJob, Result<crate::recovery::Copy, crate::messages::Notice>>,
    followed: Option<PathBuf>,
    follow_generation: u64,
    follow_request: Option<(Option<PathBuf>, u64)>,
    refresh_wanted: bool,
    refresh_work: crate::work::Lane<RefreshJob, Result<Option<Image>, crate::messages::Notice>>,
    save_after_refresh: Option<PendingSave>,
    pub jpeg_export: crate::exports::Exports,
    close_after_export: bool,
    /// None until the first loop turn renders without a failure, so an initial failure triggers the
    /// moved-control guard.
    export_shown: Option<Option<u64>>,
    export_guard: seeddesk_ui::moved_controls::MovedControls<Target, Rect, Option<u64>>,
    /// The newest finished export the status line has already spoken of.
    export_heard: u64,
    region_work: crate::work::Lane<RegionJob, Result<RegionReply, crate::messages::Notice>>,
    region_id: u64,
    region_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    region_area: AreaCache,
    shape_wait: Option<ShapeWait>,
    after_region: std::collections::VecDeque<AfterRegion>,
    polling_regions: bool,
    region_original: Option<Image>,
    pub work_phase: f64,
    /// Retires delayed pastes whenever a replacement flow starts or installs.
    document_context: u64,
    paste_context: u64,
    region_accepted: bool,
    pub print: seeddesk_app_documents::printing::Flow,
    /// Shared font for panel/dialog measurement and hit-testing (must match so clicks land on
    /// labels) and for the canvas lettering tool.
    pub text: Rc<Text>,
    /// The window, in logical pixels, and how many buffer pixels one of them
    /// is.
    pub width: i32,
    pub height: i32,
    pub scale: i32,

    pub image: Image,
    /// Document flow; pasting onto an untouched starting picture replaces it rather than floating
    /// on top.
    pub document: Flow<FileChoice>,

    pub view: ZoomPan,

    pub tool: Tool,
    pub column_scroll: seeddesk_app_widgets::scroll_view::ScrollView,
    pub settings: Settings,
    pub secondary: u32,
    pub selection: Option<Rect>,
    /// Per-pixel flood-selection mask with coverage weights; meaningful only while `selection`
    /// still matches its exact bounding box (`App::chosen_shape`).
    shape: Option<Arc<FloodArea>>,
    pub floating: Option<Floating>,

    pub drag: Option<Drag>,
    pen: tablet::Input,
    pub polygon: Option<PolygonDraft>,
    pub lettering: Option<Lettering>,
    picking: Option<Picking>,
    /// The colours mixed in the picker or taken out of the picture lately,
    /// the newest first, which the palette keeps beside its own.
    pub recent: Vec<u32>,
    /// Which place in a full row of recent colours the next one takes.
    recent_next: usize,
    pub buttons: ButtonInteraction<Target>,
    /// Whether the press being held is the right button, which is what makes
    /// a colour clicked with it the second colour rather than the first.
    press_secondary: bool,
    /// Where the pointer is, in logical window pixels.
    pub pointer: Option<(f64, f64)>,
    pub hover: Option<Target>,
    tip: tooltip::Hover<Target, std::time::Duration>,
    /// Deadline on `App::tick`'s clock for the crash-recovery backup receipt so backup failures are
    /// surfaced promptly rather than waiting for the next press.
    copy_receipt_until: Option<u64>,

    pub dialog: Option<Dialog>,
    pub status: Status,
    presentation_language: seeddesk_app_services::regional::Language,

    history: History<Step>,

    pub effects: Vec<Effect>,
    pub redraw: bool,
}

impl App {
    /// Rebuild owned presentation while leaving document and field drafts intact.
    pub fn refresh_language(&mut self) {
        let language = seeddesk_app_services::regional::preferences().language;
        if language == self.presentation_language {
            return;
        }
        self.presentation_language = language;
        self.status
            .refresh_language()
            .unwrap_or_else(|_| panic!("paint retained catalog status is invalid"));
        self.document.reword_filters(
            crate::messages::text("PNG pictures"),
            &[crate::messages::text("Pictures")],
        );
        self.redraw = true;
    }

    pub fn start() -> Result<Self, crate::messages::Notice> {
        Ok(Self {
            qr: qr_review::Qr::default(),
            qr_panel: Default::default(),
            document_context: 0,
            paste_context: 0,
            region_accepted: false,
            reads: Reads::new(),
            defer_startup_recovery: false,
            #[cfg(test)]
            save_script: None,
            region_work: crate::work::Lane::new(work_region),
            region_id: 0,
            region_cancel: None,
            region_area: Arc::new(std::sync::Mutex::new(None)),
            shape_wait: None,
            after_region: Default::default(),
            polling_regions: false,
            region_original: None,
            image_work: crate::work::Lane::new(work_image),
            image_work_id: 0,
            image_work_cancel: None,
            floating_scale: None,
            whole_transform: None,
            copy_id: 0,
            pending_copy: None,
            recovery_retry: None,
            copy_work: crate::work::Lane::new(work_copy),
            paste_id: 0,
            paste_work: crate::work::Lane::new(work_paste),
            recovery_work: crate::work::Lane::new(work_recovery),
            followed: None,
            follow_generation: 0,
            follow_request: None,
            refresh_wanted: false,
            refresh_work: crate::work::Lane::new(work_refresh),
            save_after_refresh: None,
            jpeg_export: Default::default(),
            close_after_export: false,
            export_shown: None,
            export_guard: Default::default(),
            export_heard: 0,
            work_phase: 0.0,
            print: seeddesk_app_documents::printing::Flow::for_app("seeddesk-paint"),
            text: Rc::new(Text::new()?),
            width: 0,
            height: 0,
            scale: 1,
            image: Image::new(DEFAULT_WIDTH, DEFAULT_HEIGHT, image::WHITE)?,
            document: Flow::new(document_kind())
                .with_save_order(document::save_order::Service::session()),
            view: ZoomPan::new(PICTURE_VIEW).fitted(FIT),
            tool: Tool::Brush,
            column_scroll: seeddesk_app_widgets::scroll_view::ScrollView::new(),
            settings: Settings::default(),
            secondary: image::WHITE,
            selection: None,
            shape: None,
            floating: None,
            drag: None,
            pen: Default::default(),
            polygon: None,
            lettering: None,
            picking: None,
            recent: Vec::new(),
            recent_next: 0,
            buttons: ButtonInteraction::new(),
            press_secondary: false,
            pointer: None,
            hover: None,
            tip: tooltip::Hover::new(),
            copy_receipt_until: None,
            dialog: None,
            status: Status::new(),
            presentation_language: seeddesk_app_services::regional::preferences().language,
            history: History::new(MAX_HISTORY_STEPS).with_bytes(MAX_HISTORY_BYTES, |step| {
                step.image
                    .bytes()
                    .saturating_add(step.shape.as_ref().map_or(0, |shape| shape.bytes()))
                    .saturating_add(step.floating.as_ref().map_or(0, |f| {
                        f.image
                            .bytes()
                            .saturating_add(f.origin.as_ref().map_or(0, |(image, _)| image.bytes()))
                    }))
            }),
            effects: Vec::new(),
            redraw: true,
        })
    }

    pub fn resized(&mut self, width: i32, height: i32, scale: i32) {
        self.column_scroll.clamp(self.layout().column_extent);
        if (self.width, self.height, self.scale) == (width, height, scale) {
            return;
        }
        self.finish_pen();
        self.width = width.max(1);
        self.height = height.max(1);
        self.scale = scale.max(1);
        self.column_scroll.clamp(self.layout().column_extent);
        self.document
            .lay_out(Rect::new(0, 0, self.width, self.height));
        self.redraw = true;
    }

    pub fn layout(&self) -> Layout {
        Layout::scrolled(self.width, self.height, self.tool, self.column_scroll)
    }

    pub fn placed(&self) -> Placed {
        self.view.place(self.layout().canvas, Some(self.whole()))
    }

    pub fn placement(&self) -> Placement {
        Placement::of(self.placed(), &self.image)
    }

    fn whole(&self) -> Extent {
        Extent::new(
            0.0,
            0.0,
            f64::from(self.image.width()),
            f64::from(self.image.height()),
        )
    }

    pub fn window_title(&self) -> String {
        document::title(
            &self.document.name(),
            self.has_unsaved_work(),
            crate::messages::text(crate::TITLE),
        )
    }

    pub fn has_unsaved_work(&self) -> bool {
        self.document.unsaved()
            || self.whole_transform.is_some()
            || self.floating.is_some()
            || (self.region_cancel.is_some() && self.shape_wait.is_none())
    }

    fn touched(&mut self) {
        self.qr_source_changed();
        self.cancel_whole_transform();
        let after = self
            .floating_scale
            .take()
            .map_or_else(Default::default, |scale| scale.after);
        self.cancel_region();
        if let Some(cancel) = &self.image_work_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.document.changed(Instant::now());
        self.continue_cancelled_scale(after, true);
    }

    fn continue_cancelled_scale(
        &mut self,
        after: std::collections::VecDeque<AfterScale>,
        save: bool,
    ) {
        for action in after {
            match action {
                AfterScale::Save(pending) if save => {
                    self.document.cancel_pending_leave();
                    self.resume_save(pending);
                }
                AfterScale::Export(path, _) => self.cancel_deferred_export(path),
                AfterScale::Paste(picture) => self.place_pasted(picture),
                _ => {}
            }
        }
    }

    fn cancel_deferred_export(&mut self, path: PathBuf) {
        self.jpeg_export.fail(
            path,
            messages::plain("The picture operation was cancelled."),
        );
    }

    fn resume_save(&mut self, pending: PendingSave) {
        let step = self.continue_save(pending);
        self.carry_out(step);
    }

    pub fn qr_open(&self) -> bool {
        crate::qr_panel::QrPanel::is_open(self.qr_state())
    }

    /// A paste still floating is unsaved work as much as a stroke is, so the
    /// document hears of it before anything asks whether there is any.
    fn count_the_floating(&mut self) {
        if self.floating.is_some() && !self.document.unsaved() {
            if self
                .floating_scale
                .as_ref()
                .is_some_and(|scale| scale.released)
            {
                self.document.set_external_unsaved(true);
            } else {
                self.touched();
            }
        }
    }

    pub fn request_close(&mut self) {
        if let Some(transform) = &mut self.whole_transform {
            transform.leave = Some(AfterTransform::Close);
            return;
        }
        if self.jpeg_export.busy() {
            self.close_after_export = true;
            return;
        }
        let failure = self.jpeg_export.failures().next().cloned();
        if let Some(failure) = failure {
            self.report_export_failure(&failure);
            return;
        }
        self.put_down_drafts();
        self.count_the_floating();
        let step = self.document.close();
        self.carry_out(step);
    }

    fn report_export_failure(&mut self, failure: &crate::exports::Failure) {
        self.report_trouble(crate::messages::detail(
            "The picture file could not be written.",
            &[],
            format!("{}\n{}", failure.path.display(), failure.reason),
        ));
    }

    /// Say what just happened on the status line. Nothing at all takes
    /// back whatever was said, and the line goes back to the tool's hint.
    pub fn report(&mut self, message: impl Into<crate::messages::Notice>) {
        self.report_notice(
            message.into(),
            seeddesk_app_widgets::status_line::Tone::Plain,
        );
    }
    pub fn report_trouble(&mut self, message: impl Into<crate::messages::Notice>) {
        self.report_notice(
            message.into(),
            seeddesk_app_widgets::status_line::Tone::Trouble,
        );
    }
    fn report_notice(
        &mut self,
        notice: crate::messages::Notice,
        tone: seeddesk_app_widgets::status_line::Tone,
    ) {
        match notice {
            crate::messages::Notice::Owned(message) => {
                self.status
                    .say_owned(message, tone)
                    .unwrap_or_else(|_| panic!("paint catalog status is invalid"));
            }
            crate::messages::Notice::External(text) => {
                self.status.say(Words::new(text, tone));
            }
            crate::messages::Notice::Detail(message, detail) => {
                self.status
                    .say_owned_with_detail(message, tone, detail)
                    .unwrap_or_else(|_| panic!("paint catalog status is invalid"));
            }
        }
        self.redraw = true;
    }

    /// Records a full-image undo snapshot, dropping oldest steps to keep memory usage bounded.
    fn remember(&mut self, image: Image) {
        self.history.record(Step {
            image,
            selection: self.selection,
            shape: self.shape.clone(),
            floating: self.floating.clone(),
            before_paste: false,
        });
    }

    fn remember_before_paste(&mut self) {
        self.history.record(Step {
            image: self.image.clone(),
            selection: self.selection,
            shape: self.shape.clone(),
            floating: None,
            before_paste: true,
        });
    }

    /// Whether the newest step is the picture before the pasted picture
    /// floating now, which is what taking the paste back returns to.
    fn paste_is_newest(&self) -> bool {
        self.floating
            .as_ref()
            .is_some_and(|floating| floating.lifted.is_none())
            && self.history.newest().is_some_and(|step| step.before_paste)
    }

    fn remember_now(&mut self) {
        let image = self.image.clone();
        self.remember(image);
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    fn undo_step(&mut self) {
        if self.cancel_whole_transform() {
            self.report(messages::plain("Cancelled the picture operation"));
            return;
        }
        if self.undo_floating_resize() {
            return;
        }
        // Undo reverts a floating piece before history; a lifted selection restores both the piece
        // and the hole left behind atomically.
        if self.put_lifted_back() {
            self.report(messages::plain("Put the selection back"));
            self.redraw = true;
            return;
        }
        // Taking a paste back is a step like any other, so Redo brings the
        // same picture back where it stood.
        if self.paste_is_newest() {
            self.step(Direction::Undo);
            self.report(messages::plain("Took back the pasted picture"));
            return;
        }
        if self.floating.take().is_some() {
            self.touched();
            self.report(messages::plain("Took back the pasted picture"));
            self.redraw = true;
            return;
        }
        self.step(Direction::Undo);
    }

    fn redo_step(&mut self) {
        self.step(Direction::Redo);
    }

    fn undo_floating_resize(&mut self) -> bool {
        if self.floating.is_some() && self.history.newest().is_some_and(|s| s.floating.is_some()) {
            self.step(Direction::Undo);
            true
        } else {
            false
        }
    }

    fn step(&mut self, direction: Direction) {
        let Some((step, turn)) = self.history.take(direction) else {
            self.report(direction.nothing());
            return;
        };
        let said = turn.said();
        let mut left = Step {
            image: std::mem::replace(&mut self.image, step.image),
            selection: self.selection,
            shape: std::mem::replace(&mut self.shape, step.shape),
            floating: std::mem::replace(&mut self.floating, step.floating),
            before_paste: false,
        };
        // Doing a paste again leaves the picture without it to go back to.
        left.before_paste = left.floating.is_none()
            && self
                .floating
                .as_ref()
                .is_some_and(|floating| floating.lifted.is_none());
        self.history.applied(turn, Applied::Done(left));
        self.qr_source_changed();
        self.selection = step
            .selection
            .map(|rect| rect.intersect(self.image.bounds()));
        self.touched();
        self.after_picture_changed();
        self.report(said);
    }

    fn after_picture_changed(&mut self) {
        if let Some(selection) = self.selection {
            let kept = selection.intersect(self.image.bounds());
            self.qr_source_changed();
            self.selection = (!kept.is_empty()).then_some(kept);
        }
        self.redraw = true;
    }

    pub fn enabled(&self, command: Command) -> bool {
        match command {
            Command::ReadQr => self.qr_can_decode() && self.picking.is_none(),
            Command::RetryRecovery => self
                .recovery_retry
                .as_ref()
                .is_some_and(|retry| self.document.recovery_retry_is_current(retry)),
            Command::Undo => {
                self.whole_transform.is_some()
                    || self.region_cancel.is_some()
                    || self.can_undo()
                    || self.floating.is_some()
                    || self.polygon.is_some()
                    // Words still being typed are taken back by Undo even when
                    // nothing before them was kept.
                    || self.lettering.is_some()
            }
            Command::Redo => self.can_redo(),
            Command::Crop
            | Command::Cut
            | Command::Delete
            | Command::Pixelate
            | Command::Deselect => self.selection.is_some(),
            Command::ZoomIn => self.placement().zoom() < self.view.setup().most,
            Command::ZoomOut => self.placement().zoom() > self.view.setup().least,
            _ => true,
        }
    }

    pub fn command_table(&self) -> seeddesk_app_documents::commands::Table<Command> {
        crate::commands::table(self)
    }
    pub fn command_available(&self, command: Command) -> bool {
        self.enabled(command)
            && !self.document.standing()
            && self.dialog.is_none()
            && !self.qr_open()
    }
    pub fn window_commands(&self) -> seeddesk_app_documents::commands::Table<u32> {
        use seeddesk_app_documents::commands::{Command as E, Shortcut};
        use seeddesk_app_drawing::icon::{CommandIcon, Common};
        let mut table = self.command_table().map(|c| c as u32);
        let available = !self.document.standing() && self.dialog.is_none();
        table
            .commands
            .extend(Tool::ALL.into_iter().enumerate().map(|(i, tool)| {
                E::new(100 + i as u32, tool.label(), tool.common_icon())
                    .detail(tool.hint())
                    .shortcut(Shortcut::letter(tool.shortcut()))
                    .checked(tool == self.tool)
                    .enabled(available)
            }));
        table.commands.extend(
            [
                E::new(
                    200,
                    messages::text("Filled shapes"),
                    Common::Command(CommandIcon::Fill),
                )
                .shortcut(Shortcut::letter('x'))
                .checked(self.settings.filled),
                E::new(
                    201,
                    messages::text("Swap colours"),
                    Common::Command(CommandIcon::Rotate),
                )
                .shortcut(Shortcut::letter('w')),
                E::new(202, messages::text("Smaller brush"), Common::Minus)
                    .shortcut(Shortcut::letter('[')),
                E::new(203, messages::text("Larger brush"), Common::Plus)
                    .shortcut(Shortcut::letter(']')),
            ]
            .map(|c| c.enabled(available)),
        );
        let mut contextual = Vec::new();
        let any_key = |key| Shortcut::named(key).any_modifiers();
        let accept = if self.dialog.is_some() {
            Some("Resize picture")
        } else if self.picking.is_some() {
            Some("Keep picked colour")
        } else if self.lettering.is_some() {
            Some("Put words down")
        } else if self.polygon.is_some() {
            Some("Finish outline")
        } else if self.floating.is_some() {
            Some("Put selection down")
        } else {
            None
        };
        let has_context = accept.is_some() || self.region_cancel.is_some();
        if let Some(name) = accept {
            contextual.push(
                E::new(
                    300,
                    messages::text(name),
                    Common::Command(CommandIcon::Check),
                )
                .enabled(!self.choosing())
                .shortcut(any_key(Key::Enter)),
            );
        }
        let cancel = messages::text(
            if self.dialog.as_ref().is_some_and(|dialog| {
                dialog
                    .fields
                    .get(dialog.focus)
                    .is_some_and(|number| number.clone().revert())
            }) {
                "Restore entered size"
            } else if self.dialog.is_some() {
                "Cancel dialog"
            } else if self.region_cancel.is_some() {
                "Cancel picture operation"
            } else if self.picking.is_some() {
                "Restore previous colour"
            } else if self.lettering.is_some() {
                "Take words back"
            } else if self.polygon.is_some() {
                "Take outline back"
            } else if self.floating.is_some() {
                "Take selection back"
            } else {
                "Drop selection"
            },
        );
        if has_context {
            contextual.push(
                E::new(301, cancel, Common::Close)
                    .enabled(!self.choosing())
                    .shortcut(any_key(Key::Escape)),
            );
        } else if let Some(entry) = table
            .commands
            .iter_mut()
            .find(|c| c.action == Command::Deselect as u32)
        {
            entry.shortcuts.push(any_key(Key::Escape));
        }
        if self.polygon.is_some() {
            contextual.push(
                E::new(302, messages::text("Remove last corner"), Common::Delete)
                    .enabled(!self.choosing())
                    .shortcut(any_key(Key::Backspace))
                    .shortcut(any_key(Key::Delete)),
            );
        }
        // Encodes `failure.id & EXPORT_FAILURE_MASK` into contextual retry/dismiss commands so
        // stale entries from an earlier failed export find nothing to act on.
        if let Some((failure, _)) = crate::view::shown_export_failure(self) {
            let name = crate::view::file_name(&failure.path);
            let own = failure.id as u32 & EXPORT_FAILURE_MASK;
            contextual.push(
                E::new(
                    RETRY_EXPORT_COMMAND | own,
                    messages::format("Try exporting {name} again", &[("name", &name)]),
                    Common::Command(CommandIcon::Refresh),
                )
                .enabled(available && self.can_retry_jpeg_export(failure.id)),
            );
            contextual.push(
                E::new(
                    DISMISS_EXPORT_COMMAND | own,
                    messages::format("Dismiss the failed export of {name}", &[("name", &name)]),
                    Common::Close,
                )
                .enabled(available),
            );
        }
        contextual.extend(table.commands);
        table.commands = contextual;
        seeddesk_app_documents::commands::document(table, &self.document)
    }
    pub fn run_window_command(&mut self, action: u32) -> bool {
        if let Some(step) = self.document.window_command(action) {
            self.carry_out(step);
            return true;
        }
        if !self
            .window_commands()
            .get(action)
            .is_some_and(|c| c.enabled)
        {
            return false;
        }
        if let Some(tool) = action
            .checked_sub(100)
            .and_then(|i| Tool::ALL.get(i as usize).copied())
        {
            self.choose_tool(tool);
            return true;
        }
        if let kind @ (RETRY_EXPORT_COMMAND | DISMISS_EXPORT_COMMAND) =
            action & !EXPORT_FAILURE_MASK
        {
            if let Some(id) = crate::view::shown_export_failure(self).map(|(f, _)| f.id) {
                if kind == RETRY_EXPORT_COMMAND {
                    self.retry_jpeg_export(id);
                } else {
                    self.jpeg_export.acknowledge_failure(id);
                }
                self.redraw = true;
            }
            return true;
        }
        match action {
            200 => self.activate(Target::Filled),
            201 => self.swap_colours(),
            202 => self.step_size(-1),
            203 => self.step_size(1),
            300 => {
                if self.dialog.is_some() {
                    self.confirm_dialog();
                } else if self.picking.is_some() {
                    self.keep_picked();
                    self.redraw = true;
                } else if self.lettering.is_some() {
                    self.finish_lettering();
                } else if self.polygon.is_some() {
                    self.finish_polygon(false);
                } else if let Some(floating) = &self.floating {
                    let lifted = floating.lifted.is_some();
                    if self.settle_floating().is_err() {
                        self.redraw = true;
                        return true;
                    }
                    self.report(messages::plain(if lifted {
                        "Put the selection down"
                    } else {
                        "Put the pasted picture down"
                    }));
                }
            }
            301 => {
                if self.region_cancel.is_some() {
                    self.abandon_region();
                    self.report(messages::plain("Cancelled the picture operation"));
                } else if self.focused_size().is_some_and(NumberField::revert) {
                    let focus = self.dialog.as_ref().map_or(0, |dialog| dialog.focus);
                    self.follow_proportions(focus);
                } else if self.dialog.take().is_some() {
                    self.report("");
                } else if self.picking.is_some() {
                    self.give_up_picking();
                } else if self.lettering.is_some() {
                    self.cancel_lettering();
                } else if self.polygon.is_some() {
                    self.cancel_polygon();
                } else if self.undo_floating_resize() {
                    // Escape first takes back the canvas change, preserving
                    // the piece that was floating before it.
                } else if self.put_lifted_back() {
                    self.report(messages::plain("Put the selection back"));
                } else if self.floating.is_some() {
                    // Escape gives the paste up rather than taking it back, so
                    // the step kept for undoing it goes too.
                    if self.paste_is_newest() {
                        self.history.retract();
                    }
                    self.floating = None;
                    self.touched();
                    self.report(messages::plain("Dropped the pasted picture"));
                } else {
                    self.run(Command::Deselect);
                }
                self.redraw = true;
            }
            302 => self.drop_last_corner(),
            _ => {
                if let Some(c) = self
                    .command_table()
                    .commands
                    .iter()
                    .find(|c| c.action as u32 == action && c.enabled)
                {
                    self.run(c.action);
                } else {
                    return false;
                }
            }
        };
        true
    }

    pub fn run(&mut self, command: Command) {
        // A read request never lands a floating piece or finishes a draft.
        if command == Command::ReadQr {
            self.read_qr_codes();
            self.redraw = true;
            return;
        }
        // Retrying recovery changes nothing in the picture either.
        if command == Command::RetryRecovery {
            if self.enabled(command) {
                self.retry_recovery();
            }
            self.redraw = true;
            return;
        }
        self.finish_pen();
        if matches!(command, Command::New | Command::Open) {
            if let Some(transform) = &mut self.whole_transform {
                transform.leave = Some(AfterTransform::Command(command));
                return;
            }
        }
        if !self.enabled(command) {
            return;
        }
        if matches!(
            command,
            Command::Undo
                | Command::Redo
                | Command::Crop
                | Command::Resize
                | Command::FlipAcross
                | Command::FlipDown
                | Command::Delete
                | Command::Pixelate
                | Command::SelectAll
                | Command::Deselect
                | Command::Cut
        ) {
            let was_pending = self.region_cancel.is_some();
            self.abandon_region();
            if was_pending && command == Command::Undo {
                self.redraw = true;
                return;
            }
        }
        // A colour being picked is kept as it stands: whatever else is asked
        // for is asked of the picture, not of the picker.
        self.close_picker();
        // A polygon or lettering draft is finished before anything else acts on
        // the picture; Undo takes it back, and zooming carries on through it.
        let is_zoom = matches!(
            command,
            Command::ZoomIn | Command::ZoomOut | Command::ZoomActual | Command::ZoomFit
        );
        if self.polygon.is_some() {
            if command == Command::Undo {
                self.cancel_polygon();
                self.redraw = true;
                return;
            }
            if !is_zoom {
                self.finish_polygon(false);
            }
        }
        if self.lettering.is_some() {
            if command == Command::Undo {
                self.cancel_lettering();
                self.redraw = true;
                return;
            }
            if !is_zoom {
                self.finish_lettering();
            }
        }
        if matches!(
            command,
            Command::New | Command::Open | Command::Save | Command::SaveAs
        ) {
            self.put_down_drafts();
        }
        // Commits any floating piece before most picture commands (excluding Undo/Redo, replacement
        // flows awaiting discard confirmation, and transforms that act on the floating piece); on
        // OOM while landing, aborts the command except Save, which proceeds to fail cleanly for
        // retry.
        if !matches!(
            command,
            Command::Undo
                | Command::Redo
                | Command::Print
                | Command::Deselect
                | Command::New
                | Command::Open
                | Command::FlipAcross
                | Command::FlipDown
        ) && self.settle_floating().is_err()
            && !matches!(command, Command::Save | Command::SaveAs)
        {
            self.redraw = true;
            return;
        }
        match command {
            Command::ReadQr | Command::RetryRecovery => {
                unreachable!("read and retry requests return before edit settlement")
            }
            Command::New => {
                self.fence_open_intent();
                self.count_the_floating();
                let step = self.document.new_document();
                self.carry_out(step);
            }
            Command::Open => {
                self.fence_open_intent();
                self.count_the_floating();
                let step = self.document.open();
                self.carry_out(step);
            }
            Command::Save => {
                let step = self.document.save();
                self.carry_out(step);
            }
            Command::SaveAs => {
                let step = self.document.save_as();
                self.carry_out(step);
            }
            Command::Print => match crate::printing::document(self) {
                Ok(document) => self.print.open(document),
                Err(trouble) => self.report_trouble(trouble),
            },
            Command::Paste => self
                .effects
                .push(Effect::RequestPaste(self.paste_context())),
            Command::Copy => self.copy(false),
            Command::Cut => self.copy(true),
            Command::Undo => self.undo_step(),
            Command::Redo => self.redo_step(),
            Command::Crop => self.crop(),
            Command::Resize => self.dialog = Some(Dialog::resize(&self.image)),
            Command::FlipAcross => self.flip(Flip::Across),
            Command::FlipDown => self.flip(Flip::Down),
            Command::RotateClockwise => self.rotate_picture(true),
            Command::RotateCounterclockwise => self.rotate_picture(false),
            Command::ExportJpeg => self.ask_jpeg_export(JPEG_QUALITY),
            Command::Delete => self.clear_selection(),
            Command::Pixelate => self.pixelate_selection(),
            Command::SelectAll => {
                self.qr_source_changed();
                self.shape = None;
                self.selection = Some(self.image.bounds());
                self.tool = Tool::Select;
                self.report(messages::plain("The whole picture is selected"));
            }
            Command::Deselect => {
                self.qr_source_changed();
                self.selection = None;
                self.shape = None;
                self.report("");
            }
            Command::ZoomIn => self.zoom_command(zoom_pan::Command::ZoomIn),
            Command::ZoomOut => self.zoom_command(zoom_pan::Command::ZoomOut),
            Command::ZoomActual => self.zoom_command(zoom_pan::Command::ActualSize),
            Command::ZoomFit => self.zoom_command(zoom_pan::Command::Fit),
        }
        self.redraw = true;
    }

    /// Flips the floating piece, or lifts and flips the selection, or flips the whole picture;
    /// computes the flip before mutating state so OOM leaves everything unchanged.
    fn flip(&mut self, flip: Flip) {
        if self.defer_scale_action(AfterScale::Flip(flip)) {
            return;
        }
        let mut turned = false;
        if self.floating.is_none() {
            if let Some(area) = self.selection {
                if !self.lift_selection_as(area, |piece| piece.flipped(flip)) {
                    return;
                }
                turned = true;
            }
        }
        if let Some(floating) = &self.floating {
            if !turned {
                match floating.image.flipped(flip) {
                    Ok(image) => {
                        if let Some(floating) = &mut self.floating {
                            floating.image = image;
                        }
                    }
                    Err(trouble) => {
                        self.report_trouble(trouble);
                        return;
                    }
                }
            }
            // A shape turned over no longer covers the pixels the click
            // chose, so it lands chosen as the box it stands in. Like a
            // paste, it floats with the select tool in hand to carry it.
            self.qr_source_changed();
            self.shape = None;
            self.tool = Tool::Select;
            self.touched();
            self.report(messages::plain(match flip {
                Flip::Across => {
                    "Flipped horizontally — drag it into place, then click away or press Enter"
                }
                Flip::Down => {
                    "Flipped vertically — drag it into place, then click away or press Enter"
                }
            }));
            return;
        }
        let flipped = match self.image.flipped(flip) {
            Ok(flipped) => flipped,
            Err(trouble) => {
                self.report_trouble(trouble);
                return;
            }
        };
        self.remember_now();
        self.image = flipped;
        self.touched();
        self.after_picture_changed();
        self.report(messages::plain(match flip {
            Flip::Across => "Flipped the picture horizontally",
            Flip::Down => "Flipped the picture vertically",
        }));
    }

    pub fn paste_context(&self) -> u64 {
        self.paste_context
    }

    fn fence_open_intent(&mut self) {
        self.paste_context = self.paste_context.wrapping_add(1);
        self.reads.cancel();
        let _ = self.document.begin_read();
    }

    fn retire_document_context(&mut self) {
        self.qr_source_changed();
        self.cancel_whole_transform();
        self.close_after_export = false;
        self.pending_copy = None;
        if let Some(scale) = self.floating_scale.take() {
            for action in scale.after {
                if let AfterScale::Export(path, _) = action {
                    self.cancel_deferred_export(path);
                }
            }
        }
        self.abandon_region();
        self.paste_context = self.paste_context.wrapping_add(1);
        self.paste_work.discard_pending();
        self.copy_work.discard_pending();
        self.refresh_work.discard_pending();
        self.save_after_refresh = None;
        self.reads.cancel();
        if let Some(cancel) = &self.image_work_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.document_context = self.document_context.wrapping_add(1);
        let _ = self.document.begin_read();
    }

    fn new_picture(&mut self) -> DocumentStep {
        self.retire_document_context();
        let Ok(blank) = Image::new(DEFAULT_WIDTH, DEFAULT_HEIGHT, image::WHITE) else {
            return document::Step::Nothing;
        };
        self.remember_now();
        self.image = blank;
        self.qr_source_changed();
        self.selection = None;
        self.floating = None;
        self.drag = None;
        self.fit_picture();
        self.after_picture_changed();
        self.report(messages::plain("Started a new picture"));
        self.document.started()
    }

    fn carry_out(&mut self, mut step: DocumentStep) {
        loop {
            step = match step {
                document::Step::Nothing => break,
                document::Step::Open(path) => self.open_file_now(&path),
                document::Step::Save(path) => self.save_file(&path),
                document::Step::New => self.new_picture(),
                document::Step::Recover(recovery) => self.recover_owned(recovery),
                document::Step::Close => {
                    self.cancel_region();
                    self.after_region.clear();
                    self.effects.push(Effect::Exit);
                    break;
                }
                document::Step::Chose(FileChoice::JpegExport { context, quality }, path) => {
                    if context == self.document_context {
                        self.export_jpeg(path, quality);
                    }
                    document::Step::Nothing
                }
            };
        }
        // A question of the document's, or File Explorer asking which file,
        // stands in front of whatever panel of Paint's own was open.
        if self.document.standing() {
            self.dialog = None;
        }
        self.follow_document();
        self.redraw = true;
    }

    fn follow_document(&mut self) {
        let path = self.document.path().map(Path::to_path_buf);
        if path != self.followed {
            self.follow_generation = self.follow_generation.wrapping_add(1);
            self.followed = path.clone();
            self.follow_request = Some((path, self.follow_generation));
            self.refresh_wanted = false;
        }
    }

    pub fn take_follow_request(&mut self) -> Option<(Option<PathBuf>, u64)> {
        self.follow_request.take()
    }

    pub fn file_heard(&mut self, heard: crate::follow::Heard) {
        match heard {
            crate::follow::Heard::Changed { generation }
                if generation == self.follow_generation =>
            {
                self.refresh_wanted = true;
                self.start_refresh();
            }
            crate::follow::Heard::Trouble { generation, reason }
                if generation == self.follow_generation || generation == 0 =>
            {
                self.report_trouble(crate::messages::detail(
                    "Changes other programs make to this picture's file cannot be followed. Saving still reads the file first.",
                    &[],
                    reason,
                ));
            }
            _ => {}
        }
    }

    fn clean_for_refresh(&self) -> bool {
        !self.has_unsaved_work()
            && self.whole_transform.is_none()
            && self.floating.is_none()
            && self.lettering.is_none()
            && self.polygon.is_none()
            && self.drag.is_none()
            && self.region_cancel.is_none()
            && !self.image_work.busy()
            && !self.region_work.busy()
            && !self.opening()
    }

    /// Read the followed file again once it changed and the window is clean,
    /// or read it before a waiting clean Save. A save of this document still
    /// being written finishes first; the read follows it.
    fn start_refresh(&mut self) {
        if self.refresh_work.busy() {
            return;
        }
        let before_save = self.save_after_refresh.is_some();
        if !self.clean_for_refresh() {
            // A newer edit or picture work owns the waiting Save now: it saves
            // that, through the ordinary deferrals, and the file is not read.
            if let Some(pending) = self.save_after_refresh.take() {
                self.resume_save(pending);
            }
            return;
        }
        if !before_save && !self.refresh_wanted {
            return;
        }
        // While the document may not be read again — a save of it is still
        // being written, or something waits to leave — a waiting Save waits
        // too, and is never written without the read.
        let Some(receipt) = self.document.begin_refresh() else {
            return;
        };
        self.refresh_wanted = false;
        self.refresh_work.submit(RefreshJob {
            receipt,
            context: self.document_context,
            before_save,
        });
        self.redraw = true;
        self.poll_refresh_work();
    }

    fn poll_refresh_work(&mut self) {
        while let Some((job, reply)) = self.refresh_work.poll() {
            let reply = reply.and_then(|reply| reply);
            if job.context != self.document_context {
                continue;
            }
            let current =
                self.document.refresh_is_current(&job.receipt) && self.clean_for_refresh();
            let waiting = if job.before_save {
                self.save_after_refresh.take()
            } else {
                None
            };
            match reply {
                Ok(Some(image)) if current => self.install_refreshed(&job.receipt, image),
                Ok(_) if current || waiting.is_some() => {}
                Ok(_) => self.refresh_wanted = true,
                Err(reason) => {
                    if waiting.is_some() {
                        // Unreadable data is never written over; the picture
                        // stays, and Save tries again.
                        self.document.cancel_pending_leave();
                        self.report_trouble(crate::messages::context(
                            "The picture was not saved, because its file could not be read first: {reason}",
                            &[],
                            "reason",
                            reason,
                            "The picture was not saved, because its file could not be read first.",
                        ));
                    } else if current {
                        self.report_trouble(crate::messages::context(
                            "The picture another program changed could not be read: {reason}",
                            &[],
                            "reason",
                            reason,
                            "The picture another program changed could not be read.",
                        ));
                    }
                    continue;
                }
            }
            // The Save goes on with what the window holds now: the file's
            // newer pixels, the same pixels, or a later edit that superseded
            // this read. A missing file is written again.
            if let Some(pending) = waiting {
                self.resume_save(pending);
            }
            self.redraw = true;
        }
    }

    /// Reload external file changes into a clean window while preserving view, selection, and clean
    /// state.
    fn install_refreshed(&mut self, receipt: &document::RefreshReceipt, image: Image) {
        if image == self.image
            || !self.clean_for_refresh()
            || !self.document.refresh_is_current(receipt)
        {
            return;
        }
        let path = receipt.path().to_path_buf();
        self.remember_now();
        if !self.shape.as_ref().is_some_and(|shape| shape.fits(&image)) {
            self.shape = None;
        }
        self.image = image;
        self.qr_source_changed();
        // Late transfers and copies belonged to the pixels this replaced.
        self.paste_context = self.paste_context.wrapping_add(1);
        self.document_context = self.document_context.wrapping_add(1);
        self.pending_copy = None;
        self.after_picture_changed();
        if let Some(step) = self.document.refreshed_for(receipt, &path) {
            self.carry_out(step);
        }
        self.report(messages::plain(
            "Showing the picture as another program saved it",
        ));
    }

    pub fn look_for_unsaved_work(&mut self) {
        self.defer_startup_recovery = self.opening();
        self.document.look_for_unsaved_work();
        self.redraw = true;
    }

    fn keep_copy_if_due(&mut self, now: Instant) -> bool {
        if !self.document.copy_due(now) {
            return false;
        }
        let copy = self.recovery_copy();
        self.document
            .keep_copy_checked(move || copy.encode().map_err(|trouble| trouble.render()));
        true
    }

    fn retry_recovery(&mut self) {
        let Some(retry) = self.recovery_retry.take() else {
            return;
        };
        match self.document.retry_recovery(&retry) {
            document::RetryRecovery::CaptureNow => {
                let copy = self.recovery_copy();
                self.document
                    .keep_copy_checked(move || copy.encode().map_err(|trouble| trouble.render()));
                self.report(messages::plain(
                    "Trying again to keep a copy of the unsaved work",
                ));
            }
            document::RetryRecovery::Resubmitted => {
                self.report(messages::plain("Looking again for unsaved work"))
            }
            document::RetryRecovery::Stale => {}
        }
    }

    /// Report recovery read/write failures; call last in a turn so other notices do not hide them.
    fn report_recovery_trouble(&mut self) {
        let mut reasons = Vec::new();
        while let Some(notice) = self.document.take_recovery_notice() {
            if !reasons.contains(&notice.reason) {
                reasons.push(notice.reason);
            }
            self.recovery_retry = Some(notice.retry);
        }
        match reasons.len() {
            0 => {}
            1 => self.report_trouble(reasons.remove(0)),
            _ => self.report_trouble(crate::messages::detail(
                "Unsaved work could not be protected or taken back.",
                &[],
                reasons.join("\n"),
            )),
        }
    }

    fn recovery_copy(&self) -> crate::recovery::Copy {
        crate::recovery::Copy {
            image: self
                .lettering
                .as_ref()
                .map(|draft| &draft.base)
                .or_else(|| self.polygon.as_ref().map(|draft| &draft.base))
                .unwrap_or(&self.image)
                .clone(),
            draft: self
                .lettering
                .as_ref()
                .map(|draft| crate::recovery::Draft::Lettering {
                    at: draft.at,
                    text: draft.field.text().to_owned(),
                    secondary: draft.secondary,
                    settings: self.settings,
                    second: self.secondary,
                })
                .or_else(|| {
                    self.polygon
                        .as_ref()
                        .map(|draft| crate::recovery::Draft::Polygon {
                            corners: draft.corners.clone(),
                            secondary: draft.secondary,
                            smooth: draft.smooth,
                            settings: self.settings,
                            second: self.secondary,
                        })
                }),
            selection: self.selection,
            floating: self.floating.clone(),
            // A lifted selection keeps the exact shape it carries, and the
            // one it had where it was lifted off, which putting it back
            // restores: the step kept when it was lifted holds that.
            shape: self
                .floating
                .as_ref()
                .filter(|floating| floating.lifted.is_some())
                .and(self.shape.clone()),
            origin_shape: self
                .floating
                .as_ref()
                .and_then(|floating| floating.origin.as_ref())
                .and_then(|(origin, _)| {
                    self.history
                        .retained()
                        .find(|step| step.image.storage_identity() == origin.storage_identity())
                })
                .and_then(|step| step.shape.clone()),
            before: self
                .floating
                .as_ref()
                .and_then(|_| self.history.newest())
                .filter(|s| s.floating.is_some())
                .map(|s| crate::recovery::Before {
                    image: s.image.clone(),
                    selection: s.selection,
                    floating: s.floating.clone(),
                    shape: s
                        .floating
                        .as_ref()
                        .filter(|floating| floating.lifted.is_some())
                        .and(s.shape.clone()),
                }),
        }
    }

    #[cfg(test)]
    pub(crate) fn recover(&mut self, recovery: &document::Recovery) -> DocumentStep {
        self.recover_owned(recovery.clone())
    }

    /// Read the copy on a worker. Nothing of it is adopted until all of it
    /// has been read and checked, and only while the window still holds
    /// what it held when the copy was taken back.
    fn recover_owned(&mut self, recovery: document::Recovery) -> DocumentStep {
        self.recovery_work.submit(RecoveryJob {
            context: self.document_context,
            revision: self.document.revision(),
            recovery: Arc::new(recovery),
        });
        self.redraw = true;
        self.poll_recovery_work();
        document::Step::Nothing
    }

    fn poll_recovery_work(&mut self) {
        while let Some((job, reply)) = self.recovery_work.poll() {
            if job.context != self.document_context || job.revision != self.document.revision() {
                // The person has since replaced or changed the picture; the
                // copy waits for a later start rather than replacing it.
                self.document.recovery_superseded();
                continue;
            }
            let step = self.adopt_recovery(&job.recovery, reply.and_then(|reply| reply));
            self.carry_out(step);
        }
    }

    fn adopt_recovery(
        &mut self,
        recovery: &document::Recovery,
        decoded: Result<crate::recovery::Copy, crate::messages::Notice>,
    ) -> DocumentStep {
        match decoded {
            Ok(copy) => {
                // A recovered paste still floating is taken back the way the
                // window that crashed would have taken it back.
                let pasted = copy.before.is_none()
                    && copy
                        .floating
                        .as_ref()
                        .is_some_and(|floating| floating.lifted.is_none());
                self.retire_document_context();
                self.remember_now();
                if let Some((original, area)) =
                    copy.floating.as_ref().and_then(|f| f.origin.as_ref())
                {
                    self.history.record(Step {
                        image: original.as_ref().clone(),
                        selection: Some(*area),
                        shape: copy.origin_shape.clone(),
                        floating: None,
                        before_paste: false,
                    });
                }
                if let Some(before) = copy.before {
                    self.history.record(Step {
                        image: before.image,
                        selection: before.selection,
                        shape: before.shape,
                        floating: before.floating,
                        before_paste: false,
                    });
                }
                self.image = copy.image;
                self.qr_source_changed();
                self.shape = copy.shape;
                self.selection = copy.selection;
                if pasted {
                    self.remember_before_paste();
                }
                self.floating = copy.floating;
                self.drag = None;
                self.fit_picture();
                self.after_picture_changed();
                self.restore_draft(copy.draft);
                self.report(messages::notice_or_detail(
                    "Recovered {name}, which has not been saved yet",
                    &[("name", &recovery.name)],
                    "The unsaved picture was recovered.",
                    recovery.name.clone(),
                ));
                self.document.recovered(Instant::now())
            }
            Err(trouble) => {
                self.report_trouble(crate::messages::context(
                    "The unsaved picture could not be read: {trouble}",
                    &[],
                    "trouble",
                    trouble.clone(),
                    "The unsaved picture could not be read.",
                ));
                self.document.recover_failed()
            }
        }
    }

    fn restore_draft(&mut self, draft: Option<crate::recovery::Draft>) {
        self.lettering = None;
        self.polygon = None;
        match draft {
            Some(crate::recovery::Draft::Lettering {
                at,
                text,
                secondary,
                settings,
                second,
            }) => {
                self.settings = settings;
                self.secondary = second;
                self.tool = Tool::Text;
                self.lettering = Some(Lettering {
                    base: self.image.clone(),
                    at,
                    field: Field::new(text).with_limit(usize::MAX),
                    secondary,
                    measure: OnPicture {
                        text: Rc::clone(&self.text),
                        zoom: Cell::new(self.placement().zoom()),
                    },
                });
                self.redraw_lettering();
            }
            Some(crate::recovery::Draft::Polygon {
                corners,
                secondary,
                smooth,
                settings,
                second,
            }) => {
                self.settings = settings;
                self.secondary = second;
                self.tool = if smooth { Tool::Curve } else { Tool::Polygon };
                self.polygon = Some(PolygonDraft {
                    base: self.image.clone(),
                    corners,
                    secondary,
                    smooth,
                });
                self.redraw_polygon(None);
            }
            None => {}
        }
    }

    fn draft_changed(&mut self) {
        if self.lettering.is_some() || self.polygon.is_some() {
            self.document.recovery_changed(Instant::now());
        }
    }

    fn draft_cancelled(&mut self) {
        // A clean base clears the old draft in writer order. An unsaved base
        // schedules its own copy, replacing the draft that was taken back.
        self.document
            .set_unsaved(self.document.unsaved(), Instant::now());
    }

    fn replace_picture(&mut self, image: Image, fit: bool) {
        self.remember_now();
        self.image = image;
        self.qr_source_changed();
        self.selection = None;
        self.shape = None;
        self.touched();
        if fit {
            self.fit_picture();
        }
        self.after_picture_changed();
    }

    fn apply_selection_edit(
        &mut self,
        make: impl FnOnce(&Self, Rect) -> Result<Image, Notice>,
        notice: &'static str,
    ) {
        let Some(selection) = self.selection else {
            return;
        };
        let updated = match make(self, selection) {
            Ok(updated) => updated,
            Err(trouble) => {
                self.report_trouble(trouble);
                return;
            }
        };
        self.remember_now();
        self.image = updated;
        self.touched();
        self.redraw = true;
        self.report(messages::plain(notice));
    }

    fn crop(&mut self) {
        let Some(selection) = self.selection else {
            return;
        };
        match self.image.cropped(selection) {
            Ok(cropped) => {
                let (width, height) = (cropped.width(), cropped.height());
                self.replace_picture(cropped, true);
                self.report(messages::size_notice(
                    "Cropped to {width} × {height}",
                    width,
                    height,
                ));
            }
            Err(trouble) => self.report_trouble(trouble),
        }
    }

    fn clear_selection(&mut self) {
        self.apply_selection_edit(Self::cleared, "Cleared the selection");
    }

    fn pixelate_selection(&mut self) {
        self.apply_selection_edit(Self::pixelated, "Pixelated the selection");
    }

    /// Return a new pixelated image (blocks anchored at selection corner, blended by shape alpha)
    /// so allocation failure leaves the canvas unchanged.
    fn pixelated(&self, area: Rect) -> Result<Image, crate::messages::Notice> {
        let block = pixelation_block(area);
        let mut image = self.image.clone();
        match self.chosen_shape() {
            Some(shape) => {
                let mut blocks = self.image.clone();
                blocks.pixelate(area, block)?;
                image.paint_area(shape, image::Paint::Replace, |x, y| blocks.pixel(x, y))?;
            }
            None => image.pixelate(area, block)?,
        }
        Ok(image)
    }

    fn copy(&mut self, and_clear: bool) {
        if self.defer_scale_action(AfterScale::Land) {
            self.defer_scale_action(AfterScale::Copy(and_clear));
            return;
        }
        // A landing queued behind a scale may have been refused, and the part
        // is not taken from the picture with the piece missing.
        if self.settle_floating().is_err() {
            return;
        }
        let part = match (self.chosen_shape().and(self.shape.clone()), self.selection) {
            (Some(shape), _) => CopyPart::Shape(shape),
            (None, Some(selection)) => CopyPart::Area(selection),
            (None, None) => CopyPart::Whole,
        };
        let size = self
            .selection
            .map_or((self.image.width(), self.image.height()), |rect| {
                (rect.width, rect.height)
            });
        self.copy_id = self.copy_id.wrapping_add(1);
        self.pending_copy = Some(PendingCopy {
            id: self.copy_id,
            context: self.document_context,
            revision: self.document.revision(),
            size,
            cut: and_clear
                .then(|| {
                    self.selection.map(|area| {
                        (
                            area,
                            self.chosen_shape().and(self.shape.clone()),
                            self.secondary,
                        )
                    })
                })
                .flatten(),
        });
        self.copy_work.submit(CopyJob {
            id: self.copy_id,
            image: self.image.clone(),
            part,
        });
        self.redraw = true;
        self.poll_copy_work();
    }

    fn poll_copy_work(&mut self) {
        while let Some((job, reply)) = self.copy_work.poll() {
            if !self
                .pending_copy
                .as_ref()
                .is_some_and(|copy| copy.id == job.id)
            {
                continue;
            }
            match reply.and_then(|reply| reply) {
                Ok(bytes) => self.effects.push(Effect::OfferClipboard(job.id, bytes)),
                Err(trouble) => {
                    self.pending_copy = None;
                    self.report_trouble(trouble);
                }
            }
            self.redraw = true;
        }
    }

    /// Publication acknowledges the exact snapshot captured by Copy or Cut.
    /// A refusal never mutates the source; later edits retire Cut authority.
    pub fn clipboard_offered(&mut self, id: u64, accepted: bool) {
        if !self.pending_copy.as_ref().is_some_and(|copy| copy.id == id) {
            return;
        }
        let copy = self.pending_copy.take().unwrap();
        if !accepted {
            self.report_trouble(messages::plain(
                "The picture could not be copied. Nothing was cut.",
            ));
            return;
        }
        if copy.context == self.document_context && copy.revision == self.document.revision() {
            if let Some((area, shape, colour)) = copy.cut {
                // Cut on a picture of its own first, so the picture and its
                // history stay as they were when there is not the memory.
                let mut cut = self.image.clone();
                let done = match shape {
                    Some(shape) => cut
                        .paint_area(&shape, image::Paint::Replace, |_, _| colour)
                        .map(|_| ()),
                    None => cut.fill(area, colour, image::Paint::Replace),
                };
                if let Err(trouble) = done {
                    self.report_trouble(trouble);
                    return;
                }
                self.remember_now();
                self.image = cut;
                self.touched();
            }
        }
        self.report(messages::size_notice(
            "Copied {width} × {height} to the clipboard",
            copy.size.0,
            copy.size.1,
        ));
    }

    pub fn pasted_picture(&mut self, bytes: Vec<u8>) {
        self.paste_id = self.paste_id.wrapping_add(1);
        self.paste_work.submit(PasteJob {
            id: self.paste_id,
            context: self.paste_context,
            bytes: Arc::new(bytes),
        });
        self.redraw = true;
        self.poll_paste_work();
    }

    #[cfg(test)]
    pub fn pasted_image(&mut self, bytes: &[u8]) {
        self.pasted_picture(bytes.to_vec());
    }

    fn poll_paste_work(&mut self) {
        while let Some((job, reply)) = self.paste_work.poll() {
            if job.id != self.paste_id || job.context != self.paste_context {
                continue;
            }
            self.put_down_drafts();
            match reply.and_then(|reply| reply) {
                Ok(picture) => self.place_pasted(picture),
                Err(trouble) => self.report_trouble(crate::messages::context(
                    "Nothing to paste: {trouble}",
                    &[],
                    "trouble",
                    trouble.clone(),
                    "The picture could not be pasted.",
                )),
            }
            self.redraw = true;
        }
    }

    pub fn pasted_files(&mut self, list: &[u8]) {
        let Some(path) = seeddesk_app_ui::file_exchange::paths_in_uri_list(list)
            .into_iter()
            .next()
        else {
            self.paste_found_nothing();
            return;
        };
        self.open_path(&path);
    }

    pub fn paste_found_nothing(&mut self) {
        self.report_trouble(messages::plain(
            "The clipboard does not hold a picture Paint can paste.",
        ));
    }

    /// Replace an untouched, fileless blank canvas directly; otherwise grow the canvas if needed
    /// and float the paste.
    fn place_pasted(&mut self, picture: Image) {
        if self
            .floating_scale
            .as_ref()
            .is_some_and(|scale| scale.released)
        {
            self.defer_scale_action(AfterScale::Land);
            self.defer_scale_action(AfterScale::Paste(picture));
            return;
        }
        if self.region_accepted {
            self.after_region.push_back(AfterRegion::Paste(picture));
            return;
        }
        self.abandon_region();
        let size = (picture.width(), picture.height());
        if !self.document.unsaved() && self.document.path().is_none() && self.floating.is_none() {
            self.replace_picture(picture, true);
            self.report(messages::size_notice(
                "Pasted a {width} × {height} picture",
                size.0,
                size.1,
            ));
            return;
        }
        if self.settle_floating().is_err() {
            return;
        }
        if picture.width() > self.image.width() || picture.height() > self.image.height() {
            let width = self.image.width().max(picture.width());
            let height = self.image.height().max(picture.height());
            match self
                .image
                .on_canvas(Rect::new(0, 0, width, height), image::TRANSPARENT)
            {
                Ok(grown) => {
                    self.remember_now();
                    self.image = grown;
                    self.touched();
                    self.fit_picture();
                }
                Err(trouble) => {
                    self.report_trouble(trouble);
                    return;
                }
            }
        }
        let placement = self.placement();
        let corner = self.selection.map_or_else(
            || {
                let area = placement.area();
                placement.pixel(f64::from(area.x) + 1.0, f64::from(area.y) + 1.0)
            },
            |selection| (selection.x, selection.y),
        );
        let corner = (
            corner
                .0
                .clamp(0, (self.image.width() - picture.width()).max(0)),
            corner
                .1
                .clamp(0, (self.image.height() - picture.height()).max(0)),
        );
        self.remember_before_paste();
        self.qr_source_changed();
        self.floating = Some(Floating {
            image: picture,
            x: corner.0,
            y: corner.1,
            lifted: None,
            origin: None,
        });
        self.qr_source_changed();
        self.selection = None;
        self.tool = Tool::Select;
        self.touched();
        self.after_picture_changed();
        self.report(messages::size_notice(
            "Pasted a {width} × {height} picture — drag it into place, then click away or press Enter",
            size.0,
            size.1,
        ));
    }

    fn defer_scale_action(&mut self, action: AfterScale) -> bool {
        let Some(scale) = self.floating_scale.as_mut().filter(|scale| scale.released) else {
            return false;
        };
        if matches!(action, AfterScale::Export(..)) {
            scale
                .after
                .retain(|action| !matches!(action, AfterScale::Export(..)));
        }
        scale.after.push_back(action);
        true
    }
    fn deferred_gesture(&self, x: f64, y: f64, secondary: bool) -> DeferredGesture {
        Rc::new(std::cell::RefCell::new(DeferredDrag {
            start: (x, y),
            at: (x, y),
            points: Vec::new(),
            secondary,
            tool: self.tool,
            settings: self.settings,
            secondary_colour: self.secondary,
            released: false,
        }))
    }
    fn replay_gesture(&mut self, gesture: DeferredGesture) {
        let gesture = gesture.borrow().clone();
        let prior = (self.tool, self.settings, self.secondary);
        self.tool = gesture.tool;
        self.settings = gesture.settings;
        self.secondary = gesture.secondary_colour;
        self.begin_picture_drag(gesture.start.0, gesture.start.1, gesture.secondary);
        for point in gesture.points {
            self.continue_drag(point.0, point.1);
        }
        if gesture.released {
            self.finish_drag(gesture.at.0, gesture.at.1);
        }
        (self.tool, self.settings, self.secondary) = prior;
    }

    /// Restore the floating piece and report the notice on allocation failure so canvas and history
    /// stay unchanged; callers must abort follow-up actions on Err.
    fn fail_settle(&mut self, floating: Floating, trouble: Notice) -> Result<(), Notice> {
        self.floating = Some(floating);
        self.report_trouble(trouble.clone());
        Err(trouble)
    }

    pub fn settle_floating(&mut self) -> Result<(), Notice> {
        if self.defer_scale_action(AfterScale::Land) {
            return Ok(());
        }
        let Some(floating) = self.floating.take() else {
            return Ok(());
        };
        // Allocate the shifted carried shape before stamping or updating history so OOM leaves the
        // piece floating and state unchanged.
        let carried = match (floating.lifted, self.shape.as_deref()) {
            (Some(lifted), Some(shape)) if shape.bounds() == lifted => match shape.shifted(
                i64::from(floating.x) - i64::from(lifted.x),
                i64::from(floating.y) - i64::from(lifted.y),
            ) {
                Ok(shape) => Some(Arc::new(shape)),
                Err(trouble) => return self.fail_settle(floating, trouble),
            },
            _ => None,
        };
        // Only pastes (lifted.is_none()) push an undo step on landing; lifted moves already
        // recorded the pre-lift state, and pushing here would record the empty hole.
        if floating.lifted.is_none() {
            let mut landed = self.image.clone();
            if let Err(trouble) = landed.stamp(&floating.image, floating.x, floating.y) {
                return self.fail_settle(floating, trouble);
            }
            // The step kept for taking the paste back while it floated is
            // replaced by the one for taking back its landing.
            if self.history.newest().is_some_and(|step| step.before_paste) {
                self.history.retract();
            }
            // After a canvas resize, undoing this landing returns to the
            // resized canvas with the piece still floating. An ordinary
            // paste keeps its single-step undo, which removes the paste.
            let floating_step = self
                .history
                .newest()
                .is_some_and(|s| s.floating.is_some())
                .then(|| floating.clone());
            self.history.record(Step {
                image: std::mem::replace(&mut self.image, landed),
                selection: self.selection,
                shape: self.shape.clone(),
                floating: floating_step,
                before_paste: false,
            });
        } else if let Err(trouble) = self.image.stamp(&floating.image, floating.x, floating.y) {
            return self.fail_settle(floating, trouble);
        }
        self.qr_source_changed();
        self.shape = carried;
        self.qr_source_changed();
        self.selection = Some(floating.bounds().intersect(self.image.bounds()));
        self.touched();
        self.after_picture_changed();
        Ok(())
    }

    pub fn open_path(&mut self, path: &Path) {
        if let Some(transform) = &mut self.whole_transform {
            transform.leave = Some(AfterTransform::Open(path.to_owned()));
            return;
        }
        self.fence_open_intent();
        self.put_down_drafts();
        self.count_the_floating();
        let step = self.document.open_path(path.to_path_buf());
        self.carry_out(step);
    }

    #[cfg(test)]
    pub(crate) fn drive_saves_for_test(&mut self) {
        self.save_script = Some(self.document.script_saves_for_test());
    }

    #[cfg(test)]
    pub(crate) fn withhold_reads_for_test(&mut self) -> ReadScript {
        let requests: ReadScript = Default::default();
        let captured = requests.clone();
        self.reads.executor = Box::new(move |job| {
            let (send, receive) = std::sync::mpsc::channel();
            captured.borrow_mut().push(Box::new(move |image| {
                let _ = send.send(Ok(ReadReply {
                    path: job.path,
                    receipt: job.receipt,
                    missing: false,
                    result: Ok(image),
                }));
            }));
            seeddesk_app_storage::saved::ReadTask::from_receiver(receive)
        });
        requests
    }

    fn open_file_now(&mut self, path: &Path) -> DocumentStep {
        let receipt = self.document.begin_read();
        self.reads.submit(ReadJob {
            path: path.to_path_buf(),
            receipt,
        });
        self.poll_reads();
        self.redraw = true;
        document::Step::Nothing
    }

    fn settle_read(&mut self, read: ReadReply) {
        if !self.document.read_is_current(&read.receipt) {
            return;
        }
        let step = match read.result {
            Ok(picture) => {
                let Some(step) = self.document.opened_for(&read.receipt, &read.path) else {
                    return;
                };
                self.retire_document_context();
                let size = (picture.width(), picture.height());
                self.drag = None;
                self.view.drop_hold();
                self.remember_now();
                self.image = picture;
                self.qr_source_changed();
                self.selection = None;
                self.shape = None;
                self.floating = None;
                self.fit_picture();
                self.after_picture_changed();
                self.report(messages::size_notice(
                    "Opened a {width} × {height} picture",
                    size.0,
                    size.1,
                ));
                step
            }
            Err(trouble) => {
                self.report_trouble(trouble);
                self.document
                    .open_failed_for(&read.receipt, &read.path, read.missing)
                    .unwrap_or(document::Step::Nothing)
            }
        };
        self.carry_out(step);
    }

    fn save_file(&mut self, path: &Path) -> DocumentStep {
        let permit = match self.document.prepare_save() {
            Ok(permit) => permit,
            Err(reason) => {
                self.document.retry_save_preparation();
                self.document.save_blocked();
                self.report_trouble(crate::messages::detail(
                    "Saving could not be prepared. Try saving again.",
                    &[],
                    reason,
                ));
                return document::Step::Nothing;
            }
        };
        let pending = PendingSave {
            path: path.to_owned(),
            permit,
        };
        // Saving an untouched picture over its own file first reads that file,
        // so pixels another program saved there since are not written over
        // with older ones, even before that change was heard of.
        if self.clean_for_refresh() && self.document.path() == Some(path) {
            self.save_after_refresh = Some(pending);
            self.start_refresh();
            return document::Step::Nothing;
        }
        self.continue_save(pending)
    }

    /// Resume the original Save gesture. A transform can delay its producer,
    /// but never move that gesture behind a newer save to the same real file.
    fn continue_save(&mut self, mut pending: PendingSave) -> DocumentStep {
        if let Some(transform) = &mut self.whole_transform {
            transform.save = Some(pending);
            return document::Step::Nothing;
        }
        if self.region_cancel.is_some()
            && (self.shape_wait.is_none() || !self.after_region.is_empty())
        {
            self.after_region.push_back(AfterRegion::Save(pending));
            return document::Step::Nothing;
        }
        // A piece that cannot be put down fails this save as a save fails,
        // keeping the edits and the reason, so Save can be tried again.
        if let Err(trouble) = self.settle_floating() {
            let failure = trouble.into_save_error();
            self.document.save_in_background_message_prepared(
                pending.permit,
                pending.path,
                move |_| Err(failure),
            );
            self.redraw = true;
            #[cfg(test)]
            self.pump_test_saves();
            return document::Step::Nothing;
        }
        if let Some(scale) = self.floating_scale.as_mut().filter(|scale| scale.released) {
            scale.after.push_back(AfterScale::Save(pending));
            return document::Step::Nothing;
        }
        // Bind only this immutable producer snapshot. Request order and document
        // identity stay those of the initial gesture; a stale permit cannot
        // acquire the authority of a newer Save or a replacement document.
        let image = self.image.clone();
        let revision = self.document.revision();
        // A superseded request still drains with its original stale receipt;
        // it may not claim that this document is clean or finish a later Close.
        let _ = self
            .document
            .bind_prepared_save_snapshot(&mut pending.permit, revision);
        self.document.save_in_background_message_prepared(
            pending.permit,
            pending.path,
            move |destination| {
                use std::io::Write;
                let bytes =
                    formats::encode(&image).map_err(crate::messages::Notice::into_save_error)?;
                let stage = (|| {
                    let mut stage = seeddesk_atomic_file::Replacing::create_exact(destination)?;
                    stage.write_all(&bytes)?;
                    Ok(stage)
                })();
                stage.map_err(|error: std::io::Error| {
                    crate::messages::notice_or_detail(
                        "{path} could not be written: {error}",
                        &[
                            ("path", &destination.display().to_string()),
                            ("error", &error.to_string()),
                        ],
                        "The picture file could not be written.",
                        format!("{}\n{}", destination.display(), error),
                    )
                    .into_save_error()
                })
            },
        );
        self.redraw = true;
        #[cfg(test)]
        self.pump_test_saves();
        document::Step::Nothing
    }

    pub fn rotate_picture(&mut self, clockwise: bool) {
        self.put_down_drafts();
        if self.settle_floating().is_err() {
            return;
        }
        if self.defer_scale_action(AfterScale::Rotate(clockwise)) {
            return;
        }
        let turns = if clockwise { 1 } else { 3 };
        if let Some(transform) = &mut self.whole_transform {
            transform.follow_turns = (transform.follow_turns + turns) % 4;
            return;
        }
        self.queue_image_work(self.image.clone(), ImageOperation::Rotate(turns));
    }

    pub fn ask_jpeg_export(&mut self, quality: u8) {
        self.put_down_drafts();
        let suggested = self
            .document
            .path()
            .map(|path| path.with_extension("jpg"))
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "picture.jpg".to_owned());
        let question = document::Asking::new(
            seeddesk_app_services::file_question::Purpose::Save,
            vec![files::Filter::named(
                crate::messages::text("JPEG pictures"),
                ["jpg", "jpeg"],
            )],
        )
        .called(
            crate::messages::text("Export JPEG"),
            crate::messages::text("Export"),
        )
        .suggesting(&suggested);
        let step = self.document.ask(
            FileChoice::JpegExport {
                context: self.document_context,
                quality,
            },
            question,
        );
        self.carry_out(step);
    }

    /// Retry only the exact failed row and its still-current picture version.
    /// A changed/replaced picture needs a new deliberate Export action rather
    /// than silently sending different pixels to the earlier destination.
    #[allow(dead_code)] // Parent GUI handoff binds the Retry row by stable id.
    pub fn can_retry_jpeg_export(&self, id: u64) -> bool {
        if self.whole_transform.is_some()
            || self.region_cancel.is_some()
            || self.floating_scale.is_some()
            || self.floating.is_some()
            || self.lettering.is_some()
            || self.polygon.is_some()
            || self.document.standing()
        {
            return false;
        }
        self.jpeg_export.failures().any(|failure| {
            failure.id == id
                && failure.source
                    == Some(crate::exports::Source {
                        context: self.document_context,
                        revision: self.document.revision(),
                    })
        })
    }
    #[allow(dead_code)] // Parent GUI handoff binds the Retry row by stable id.
    pub fn retry_jpeg_export(&mut self, id: u64) -> bool {
        if !self.can_retry_jpeg_export(id) {
            return false;
        }
        let failure = self
            .jpeg_export
            .failures()
            .find(|failure| failure.id == id)
            .cloned()
            .unwrap();
        self.export_jpeg_as(failure.path, failure.quality, failure.publication);
        true
    }

    /// Export to an explicitly chosen destination. The GUI explains white
    /// transparency compositing and quality; exporting never marks PNG clean.
    #[allow(dead_code)] // Parent GUI handoff owns destination selection.
    pub fn export_jpeg(&mut self, path: PathBuf, quality: u8) {
        let publication = self.document.publication_for(&path);
        self.export_jpeg_as(path, quality, publication);
    }

    fn export_jpeg_as(
        &mut self,
        path: PathBuf,
        quality: u8,
        publication: document::save_order::Publication,
    ) {
        if !self.jpeg_export.waiting_as(path.clone(), publication) {
            self.redraw = true;
            return;
        }
        self.continue_jpeg_export(path, quality);
    }

    fn continue_jpeg_export(&mut self, path: PathBuf, quality: u8) {
        if !self.jpeg_export.prepared_for(&path) {
            return;
        }
        self.put_down_drafts();
        self.document.cancel_pending_leave();
        if let Some(transform) = &mut self.whole_transform {
            transform.export = Some((path, quality));
            return;
        }
        if self.region_cancel.is_some()
            && (self.shape_wait.is_none() || !self.after_region.is_empty())
        {
            self.after_region
                .retain(|action| !matches!(action, AfterRegion::Export(..)));
            self.after_region
                .push_back(AfterRegion::Export(path, quality));
            return;
        }
        // A piece that cannot be put down fails this export as a write fails,
        // saying why, rather than leaving it waiting with nothing left to
        // carry it on, which would hold the window open for ever.
        if let Err(trouble) = self.settle_floating() {
            self.jpeg_export.fail(path, trouble);
            self.redraw = true;
            return;
        }
        if self.defer_scale_action(AfterScale::Export(path.clone(), quality)) {
            return;
        }
        self.jpeg_export.submit(
            self.image.clone(),
            path,
            quality,
            crate::exports::Source {
                context: self.document_context,
                revision: self.document.revision(),
            },
        );
        self.redraw = true;
    }

    fn fit_picture(&mut self) {
        let placed = self.placed();
        let whole = self.whole();
        self.view.fit(&placed, whole, FIT);
        self.redraw = true;
    }

    fn zoom_command(&mut self, command: zoom_pan::Command) {
        let placed = self.placed();
        let area = placed.area;
        let anchor = self
            .pointer
            .filter(|(x, y)| area.holds(*x, *y))
            .unwrap_or_else(|| area.middle());
        let whole = self.whole();
        self.view
            .carry_out(&placed, command, anchor, Some((whole, FIT)));
        self.redraw = true;
        let said = match command {
            zoom_pan::Command::ZoomIn | zoom_pan::Command::ZoomOut => messages::notice(
                "Showing at {percent}%",
                &[("percent", &regional::integer(self.placement().percent()))],
            ),
            zoom_pan::Command::ActualSize => messages::plain("Shown at its own size"),
            zoom_pan::Command::Fit => messages::plain("Fitted to the window"),
        };
        self.report(said);
    }

    fn tell_zoom(&mut self, before: &Placed) {
        let now = self.placement();
        if now.placed.scale() != before.scale() {
            self.report(messages::notice(
                "Showing at {percent}%",
                &[("percent", &regional::integer(now.percent()))],
            ));
        }
    }

    fn view_pointer(
        &mut self,
        at: (f64, f64),
        kind: &PointerEventKind,
        modifiers: seeddesk_ui::TextFieldModifiers,
    ) -> bool {
        if !self.view.is_held() {
            let press = matches!(kind, PointerEventKind::Press { .. });
            if self.document.standing() || (press && (self.dialog.is_some() || self.drag.is_some()))
            {
                return false;
            }
        }
        let placed = self.placed();
        let pointed = self.view.pointer_at(&placed, at, kind, modifiers);
        if pointed.redraw {
            self.redraw = true;
            self.tell_zoom(&placed);
        }
        pointed.taken
    }

    pub fn pinch(&mut self, pinch: &Pinch) {
        self.finish_pen();
        if self.document.standing() {
            return;
        }
        let placed = self.placed();
        if self.view.pinch(&placed, pinch) {
            self.redraw = true;
            self.tell_zoom(&placed);
        }
    }

    #[cfg(test)]
    pub fn show_at(&mut self, zoom: f64) {
        let placed = self.placed();
        let middle = placed.area.middle();
        self.view.zoom_to(&placed, (zoom, zoom), middle);
        self.redraw = true;
    }

    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        let layout = self.layout().for_interaction();
        if let Some(dialog) = &self.dialog {
            return layout.dialog(dialog, &self.text).target_at(x, y);
        }
        let hit = |items: &[(Command, Rect)]| {
            items
                .iter()
                .find(|(_, area)| area.holds(x, y))
                .map(|(command, _)| Target::Command(*command))
        };
        fn hit_in<T: Copy>(
            items: &[(T, Rect)],
            x: f64,
            y: f64,
            target: fn(T) -> Target,
        ) -> Option<Target> {
            items
                .iter()
                .find(|(_, area)| area.holds(x, y))
                .map(|(value, _)| target(*value))
        }
        if let Some(found) = hit(&layout.commands)
            .or_else(|| hit(&layout.zoom))
            .or_else(|| {
                crate::view::export_buttons(self, &layout)
                    .into_iter()
                    .find(|(_, area)| area.holds(x, y))
                    .map(|(target, _)| target)
            })
            .or_else(|| layout.column_bar.press(x, y).map(|_| Target::ColumnScroll))
            .or_else(|| hit_in(&layout.tools, x, y, Target::Tool))
            .or_else(|| hit_in(&layout.sizes, x, y, Target::Size))
            .or_else(|| hit_in(&layout.tolerances, x, y, Target::Tolerance))
            .or_else(|| hit_in(&layout.opacities, x, y, Target::Opacity))
            .or_else(|| hit_in(&layout.star_points, x, y, Target::StarPoints))
            .or_else(|| hit_in(&layout.spray_amounts, x, y, Target::SprayAmount))
            .or_else(|| hit_in(&layout.selecting, x, y, Target::Selecting))
            .or_else(|| hit_in(&layout.tilts, x, y, Target::Tilt))
            .or_else(|| hit_in(&layout.dashes, x, y, Target::Dashes))
            .or_else(|| hit_in(&layout.text_sizes, x, y, Target::TextSize))
            .or_else(|| hit_in(&layout.edges, x, y, Target::Edge))
            .or_else(|| layout.filled.holds(x, y).then_some(Target::Filled))
            .or_else(|| layout.primary.holds(x, y).then_some(Target::Primary))
            .or_else(|| layout.secondary.holds(x, y).then_some(Target::Secondary))
            .or_else(|| hit_in(&layout.swatches, x, y, Target::Swatch))
            .or_else(|| hit_in(&layout.recent, x, y, Target::Recent))
        {
            return Some(found);
        }
        if layout.canvas.holds(x, y) {
            let placement = self.placement();
            if let Some(found) = self
                .piece()
                .and_then(|piece| {
                    hit_in(&placement.piece_handles(piece), x, y, Target::PieceHandle)
                })
                .or_else(|| hit_in(&placement.handles(), x, y, Target::Handle))
            {
                return Some(found);
            }
            let point = placement.image_point(x, y);
            return Some(if self.image.bounds().holds(point.0, point.1) {
                Target::Picture
            } else {
                Target::Canvas
            });
        }
        None
    }

    /// Dispatch a pointer event; the view gets first chance to consume it, though pointer position
    /// still updates even when consumed.
    pub fn pointer_event(
        &mut self,
        (x, y): (f64, f64),
        kind: &PointerEventKind,
        modifiers: seeddesk_ui::TextFieldModifiers,
    ) {
        if self.pen.active.is_some() {
            return;
        }
        if !self.document.standing() && self.dialog.is_none() && self.picking.is_none() {
            let layout = self.layout();
            if let PointerEventKind::Axis { vertical, .. } = kind {
                if layout.column.holds(x, y) {
                    self.redraw |= self.column_scroll.wheel(
                        seeddesk_app_widgets::scroll_view::Wheel::of(vertical),
                        44,
                        1.0,
                        layout.column_extent,
                    );
                    self.pointer_moved(x, y);
                    return;
                }
            }
        }
        if let PointerEventKind::Axis { vertical, .. } = kind {
            // A wheel reports notches; a touchpad reports distance.
            let notches = if vertical.discrete == 0 {
                vertical.absolute / 15.0
            } else {
                f64::from(vertical.discrete)
            };
            let taken =
                self.size_wheel((x, y), notches) || self.view_pointer((x, y), kind, modifiers);
            self.pointer_moved(x, y);
            if !taken {
                self.document_wheel(notches);
            }
            return;
        }
        let taken = self.view_pointer((x, y), kind, modifiers);
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.pointer_moved(x, y);
            }
            PointerEventKind::Leave { .. } => self.pointer_left(),
            // The wheel was read above.
            PointerEventKind::Axis { .. } => {}
            _ if taken => {}
            PointerEventKind::Press { button, .. } => match *button {
                BTN_LEFT => self.pointer_pressed(x, y, false),
                BTN_RIGHT => self.pointer_pressed(x, y, true),
                _ => {}
            },
            PointerEventKind::Release { button, time, .. } => {
                if matches!(*button, BTN_LEFT | BTN_RIGHT) {
                    self.pointer_released(x, y, *time);
                }
            }
        }
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) {
        if self.document.standing() {
            self.document_pointer_moved(x, y);
            return;
        }
        self.pointer = Some((x, y));
        if self.picker_follows(x, y) {
            self.hover = None;
            self.redraw = true;
            return;
        }
        if self.column_scroll.held() {
            let layout = self.layout();
            self.redraw |= self
                .column_scroll
                .drag(layout.column_bar, x, y, layout.column_extent);
        }
        let hover = self.target_at(x, y);
        if hover != self.hover {
            self.hover = hover;
            self.redraw = true;
        }
        if self.drag.is_some() {
            self.continue_drag(x, y);
        }
        if self.polygon.is_some() {
            // Update the live polygon preview edge over canvas/handles; pass None over controls to
            // hide it.
            let reaching = matches!(
                hover,
                Some(Target::Picture | Target::Canvas | Target::Handle(_))
            );
            self.redraw_polygon(reaching.then_some((x, y)));
        }
        // While a tool is in the picture the readout follows the pointer, so
        // the window is repainted even when nothing else changed.
        if matches!(hover, Some(Target::Picture)) || self.drag.is_some() {
            self.redraw = true;
        }
    }

    pub fn pointer_left(&mut self) {
        // A drag whose pointer is gone is finished where it last stood rather
        // than left armed: the next press would otherwise carry on a stroke
        // whose button came up somewhere this window never heard about.
        if let Some((x, y)) = self.pointer {
            if self.drag.is_some() {
                self.finish_drag(x, y);
            }
        }
        // The same for the picture held by the pointer: a pan whose button
        // came up somewhere else is over.
        self.view.drop_hold();
        self.column_scroll.release();
        self.pointer = None;
        self.hover = None;
        self.buttons.cancel();
        self.redraw = true;
    }

    pub fn pointer_pressed(&mut self, x: f64, y: f64, secondary: bool) {
        if self.document.standing() {
            self.document_pointer_moved(x, y);
            if !secondary {
                self.redraw |= self.document.press().unwrap_or(false);
            }
            return;
        }
        self.pointer = Some((x, y));
        if self.press_on_the_picker(x, y) {
            self.hover = None;
            self.redraw = true;
            return;
        }
        let target = self.target_at(x, y);
        self.hover = target;
        self.redraw = true;
        if target == Some(Target::ColumnScroll) {
            if !secondary {
                let layout = self.layout();
                self.column_scroll
                    .press(layout.column_bar, x, y, layout.column_extent);
            }
            return;
        }
        match target {
            Some(Target::Picture | Target::Canvas) => self.begin_picture_drag(x, y, secondary),
            // A polygon's corner may stand anywhere round the picture, a
            // handle's box included: the handles are for later.
            Some(Target::Handle(_)) if self.polygon.is_some() => {
                self.begin_picture_drag(x, y, secondary);
            }
            Some(Target::Handle(handle)) => {
                self.drag = Some(Drag::Resize {
                    handle,
                    grab: self.placement().image_point(x, y),
                    area: self.image.bounds(),
                });
            }
            Some(Target::PieceHandle(handle)) => self.begin_scale(handle, x, y),
            Some(Target::Field(index)) => {
                // An arrow at the end of a size steps it once. A press on its
                // words is the shared field input's, which has placed the
                // caret before the window hears of it.
                let part = self.size_places(index).and_then(|places| places.hit(x, y));
                let stepped = match (part, self.size_mut(index)) {
                    (Some(part), Some(number)) => number.press(part),
                    _ => false,
                };
                if stepped {
                    self.follow_proportions(index);
                }
                self.buttons.press(target);
            }
            other => {
                self.press_secondary = secondary;
                // A press on a failed export's Retry or Dismiss counts only
                // when it began after the button had settled.
                self.export_guard.press(other.as_ref(), Instant::now());
                self.buttons.press(other);
            }
        }
    }

    /// `time` is the release's own moment in milliseconds, which the file
    /// panel needs to tell one click from two. Paint's own drawing has no use
    /// for it.
    pub fn pointer_released(&mut self, x: f64, y: f64, time: u32) {
        if self.document.standing() {
            self.document_pointer_moved(x, y);
            if let Some(step) = self.document.release(time) {
                self.carry_out(step);
            }
            return;
        }
        if self.column_scroll.release() {
            self.redraw = true;
            return;
        }
        self.pointer = Some((x, y));
        if let Some(picking) = self.picking.as_mut() {
            if picking.dragging.take().is_some() {
                self.redraw = true;
                return;
            }
        }
        let target = self.target_at(x, y);
        self.hover = target;
        self.redraw = true;
        if self.drag.is_some() {
            self.finish_drag(x, y);
            return;
        }
        if let Some(activated) = self.buttons.release(target.as_ref()) {
            self.activate(activated);
        }
    }

    pub fn state(&self, target: &Target, enabled: bool) -> seeddesk_ui::ButtonState {
        self.buttons.state(target, self.hover.as_ref(), enabled)
    }

    /// Whether the Retry or the Dismiss beside a failed export takes a press
    /// now: not in the moment after a failure put it under the pointer, and
    /// Retry only while the picture is still the one that was not written.
    pub fn export_button_enabled(&self, target: Target) -> bool {
        let settled = self.export_guard.enabled(&target, Instant::now());
        match target {
            Target::RetryExport(id) => settled && self.can_retry_jpeg_export(id),
            Target::DismissExport(_) => settled,
            _ => false,
        }
    }

    /// Update the status line for JPEG export results; arm the accidental-click guard on
    /// Retry/Dismiss only when an async failure appears.
    pub fn follow_exports(&mut self) {
        let now = Instant::now();
        let newest = self
            .jpeg_export
            .outcomes()
            .map(|outcome| outcome.id)
            .max()
            .unwrap_or(0);
        if newest > self.export_heard {
            self.export_heard = newest;
            if let crate::exports::State::Written(path) = &self.jpeg_export.state {
                let name = crate::view::file_name(path);
                self.report(crate::messages::notice(
                    "Wrote a JPEG copy to {name}",
                    &[("name", &name)],
                ));
            }
        }
        let shown = crate::view::shown_export_failure(self).map(|(failure, _)| failure.id);
        if self.export_shown != Some(shown) {
            self.export_shown = Some(shown);
            let buttons = crate::view::export_buttons(self, &self.layout());
            self.export_guard.observe(shown, buttons, now);
            self.redraw = true;
        }
        self.redraw |= self.export_guard.expire(now);
    }

    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        if self.document.standing() {
            return self.document.hovered_button_state();
        }
        let target = self.hover?;
        if !target.is_button() {
            return None;
        }
        let enabled = match target {
            Target::Command(command) => self.enabled(command),
            Target::RetryExport(_) | Target::DismissExport(_) => self.export_button_enabled(target),
            _ => true,
        };
        Some(self.state(&target, enabled))
    }

    pub fn opening(&self) -> bool {
        self.reads
            .current
            .as_ref()
            .is_some_and(|(job, _)| self.document.read_is_current(&job.receipt))
    }

    pub fn region_busy(&self, tool: Tool) -> bool {
        self.region_cancel.is_some()
            && (tool == self.tool || (tool == Tool::Select && self.shape_wait.is_some()))
    }

    pub fn save_waiting(&self) -> bool {
        self.document.saving()
            || self.save_after_refresh.is_some()
            || self
                .whole_transform
                .as_ref()
                .is_some_and(|transform| transform.save.is_some())
            || self
                .after_region
                .iter()
                .any(|action| matches!(action, AfterRegion::Save(_)))
            || self.floating_scale.as_ref().is_some_and(|scale| {
                scale
                    .after
                    .iter()
                    .any(|action| matches!(action, AfterScale::Save(_)))
            })
    }

    pub fn picture_io_pending(&self) -> bool {
        self.opening()
            || self.image_work.busy()
            || self.region_work.busy()
            || self.copy_work.busy()
            || self.paste_work.busy()
            || self.recovery_work.busy()
            || self.refresh_work.busy()
            || self.document.saves_pending()
            || self.jpeg_export.busy()
    }

    /// Return whether background work without a window wakeup channel is active, requiring polling
    /// every [`WORK_POLL`].
    fn looking_in_on_work(&self) -> bool {
        self.picture_io_pending()
            || self.reads.current.is_some()
            || self.qr_busy()
            || self.refresh_wanted
            || self.save_after_refresh.is_some()
            || self.close_after_export
    }

    /// Whether work the window will draw is under way, for a recording to
    /// wait for (`seeddesk_app_window::footage`).
    pub fn recording_waits(&self) -> bool {
        self.picture_io_pending() || self.reads.current.is_some() || self.qr_busy()
    }

    /// Return duration until next scheduled work on [`App::tick`]'s ms clock, or None so an idle
    /// window sleeps without waking.
    #[must_use]
    pub fn wait(&self, now: u64) -> Option<std::time::Duration> {
        let since_open = std::time::Duration::from_millis(now);
        seeddesk_app_widgets::animation::next_frame([
            self.looking_in_on_work().then_some(WORK_POLL),
            self.copy_receipt_until.map(|_| WORK_POLL),
            self.document.wait(Instant::now()),
            self.tip.wait(since_open),
            self.export_guard.wait(Instant::now()),
        ])
    }

    pub fn tick(&mut self, now: u64) {
        self.refresh_language();
        self.poll_region_work();
        self.poll_image_work();
        self.poll_copy_work();
        self.poll_paste_work();
        self.poll_recovery_work();
        self.poll_refresh_work();
        self.poll_qr();
        self.redraw |= !self.jpeg_export.poll().is_empty();
        while let Some(failure) = self.jpeg_export.take_failure_notice() {
            self.report_export_failure(&failure);
        }
        if self.close_after_export && !self.jpeg_export.busy() {
            self.close_after_export = false;
            self.request_close();
        }
        if self.picture_io_pending() {
            self.work_phase = (now % 1000) as f64 / 1000.0;
            self.redraw = true;
        }
        self.poll_reads();
        #[cfg(test)]
        self.pump_test_saves();
        self.poll_saves();

        let defer_recovery = self.defer_startup_recovery && self.opening();
        self.defer_startup_recovery = defer_recovery;
        if let Some((changed, step)) = self.document.poll_with_recovery_deferred(defer_recovery) {
            self.redraw |= changed;
            self.carry_out(step);
        }
        if let Some(notice) = self.document.take_recent_notice() {
            self.report_trouble(notice);
        }
        // Why File Explorer could not be asked which file, or gave no answer.
        if let Some(trouble) = self.document.take_trouble() {
            self.report_trouble(trouble);
        }
        if self.keep_copy_if_due(Instant::now()) {
            self.copy_receipt_until = Some(now.saturating_add(COPY_RECEIPT_WINDOW_MS));
        }
        if self.copy_receipt_until.is_some_and(|until| now >= until) {
            self.copy_receipt_until = None;
        }
        self.report_recovery_trouble();
        self.follow_document();
        self.start_refresh();
        let now = std::time::Duration::from_millis(now);
        let candidate = self.tip_candidate();
        self.redraw |= self.tip.pointer_over(candidate, now);
        self.redraw |= self.tip.tick(now);
    }

    fn poll_reads(&mut self) {
        if let Some((job, read)) = self.reads.poll() {
            if self.document.read_is_current(&job.receipt) {
                match read {
                    Ok(read) => self.settle_read(read),
                    Err(reason) => {
                        self.report_trouble(reason);
                        let step = self
                            .document
                            .open_failed_for(&job.receipt, &job.path, false)
                            .unwrap_or(document::Step::Nothing);
                        self.carry_out(step);
                    }
                }
            }
        }
    }

    fn poll_saves(&mut self) {
        while let Some(saved) = self.document.poll_save() {
            self.report_save(saved);
        }
    }

    /// Say how a finished save went, and carry on with what waited for it.
    fn report_save(&mut self, saved: document::SaveCompletion<FileChoice>) {
        if saved.current {
            match saved.result {
                document::SaveResult::Written => {
                    self.report(crate::messages::notice_or_detail(
                        "Saved as {path}",
                        &[("path", &(saved.path.display()).to_string())],
                        "The picture was saved.",
                        (saved.path.display()).to_string(),
                    ))
                }
                document::SaveResult::Failed(reason) => self.report_trouble(
                    saved
                        .failure_message
                        .map(crate::messages::Notice::from)
                        .unwrap_or_else(|| {
                            crate::messages::notice_or_detail(
                                "{path} could not be written: {error}",
                                &[
                                    ("path", &saved.path.display().to_string()),
                                    ("error", &reason),
                                ],
                                "The picture file could not be written.",
                                format!("{}\n{reason}", saved.path.display()),
                            )
                        }),
                ),
                // Only another window can replace the latest save of this
                // one: it saved the same file later, and that save stays.
                // This picture keeps its changes and its recovery copy.
                document::SaveResult::Superseded => {
                    self.report_trouble(crate::messages::notice_or_detail(
                        "Another window saved {path} later, so this picture was not saved over it. Save again to replace it, or use Save as… to keep both.",
                        &[("path", &saved.path.display().to_string())],
                        "Another window saved this file later, so this picture was not saved over it. Save again to replace it, or use Save as… to keep both.",
                        saved.path.display().to_string(),
                    ))
                }
            }
            self.carry_out(saved.step);
        }
    }
    #[cfg(test)]
    fn pump_test_saves(&mut self) {
        let Some(script) = self.save_script.clone() else {
            return;
        };
        loop {
            let mut moved = false;
            while let Some(resolve) = script.take_resolution() {
                let path = resolve.path.clone();
                resolve.finish(Ok(path));
                moved = true;
            }
            self.poll_saves();
            while let Some(write) = script.take_write() {
                write.finish();
                moved = true;
            }
            self.poll_saves();
            if !moved {
                break;
            }
        }
    }

    /// Returns the tooltip target under the pointer; suppressed while a panel, dialog, or drag is
    /// active so mid-action pointers stay quiet.
    fn tip_candidate(&self) -> Option<Target> {
        if self.choosing() || self.dialog.is_some() || self.drag.is_some() {
            return None;
        }
        if self.buttons.armed().is_some() {
            return None;
        }
        let target = self.hover?;
        (target.is_column_control()
            || matches!(
                target,
                Target::Command(_) | Target::RetryExport(_) | Target::DismissExport(_)
            ))
        .then_some(target)
    }

    /// What the window is saying about the control under the pointer, once it
    /// has rested there long enough to be asking.
    pub fn tip(&self) -> Option<Tip> {
        let target = *self.tip.shown()?;
        let anchor = match target {
            Target::RetryExport(_) | Target::DismissExport(_) => {
                crate::view::export_buttons(self, &self.layout())
                    .into_iter()
                    .find(|(shown, _)| *shown == target)?
                    .1
            }
            _ => self.layout().area_of(target)?,
        };
        let (name, detail) = match target {
            Target::RetryExport(id) => (
                messages::text("Try the export again").to_owned(),
                messages::text(if self.can_retry_jpeg_export(id) {
                    "Write the picture to the same JPEG file again"
                } else {
                    "The picture has changed since, or is still being worked on. Choose Export as JPEG… to write it as it is now."
                }),
            ),
            Target::DismissExport(_) => (
                messages::text("Dismiss").to_owned(),
                messages::text(
                    "Take this failed export off the status line. Nothing is written.",
                ),
            ),
            Target::Command(command) => (self.command_table().get(command)?.caption(), command.hint()),
            Target::Tool(tool) => (
                self.window_commands()
                    .get(100 + Tool::ALL.iter().position(|t| *t == tool)? as u32)?
                    .caption(),
                tool.hint(),
            ),
            Target::Size(size) => (
                messages::plural("brush.width", size as u64, &[("size", &regional::integer(size))]),
                messages::text("How wide the brush, eraser, line, and shape tools draw"),
            ),
            Target::Tolerance(tolerance) => {
                let percent = regional::integer(tolerance_percent(tolerance));
                if self.tool == Tool::Select {
                    (
                        messages::format("Choose within {percent}%", &[("percent", &percent)]),
                        messages::text(
                            "How far from the colour clicked a shape the select tool chooses may stray",
                        ),
                    )
                } else {
                    (
                        messages::format("Fill within {percent}%", &[("percent", &percent)]),
                        messages::text("How far from the colour it was started on a fill may stray"),
                    )
                }
            }
            Target::Selecting(selecting) => (
                selecting.caption().to_owned(),
                messages::text("How the select tool chooses: a box dragged across the picture, or the whole shape of alike colour one click lands on, soft edges and all, which then copies and moves without what was round it"),
            ),
            Target::Opacity(opacity) => (
                messages::format("Opacity {opacity}%", &[("opacity", &regional::integer(opacity))]),
                messages::text("How much of the colour is laid down: below 100% what is underneath shows through"),
            ),
            Target::StarPoints(points) => (
                messages::format("{points} points", &[("points", &regional::integer(points))]),
                messages::text("How many points the star tool draws a star with"),
            ),
            Target::SprayAmount(amount) => (
                crate::tool::spray_caption(amount).to_owned(),
                messages::text("How thickly the spray scatters its dots over the ground it sweeps"),
            ),
            Target::Tilt(tilt) => (
                if tilt == 0 {
                    messages::text("Upright").to_owned()
                } else {
                    messages::format("Tilted {angle}", &[("angle", &tilt_name(tilt))])
                },
                messages::text("How far the box, the oval and the glow are turned about their middle, clockwise"),
            ),
            Target::Edge(edge) => (
                edge.caption().to_owned(),
                messages::text("How the brush's strokes and the lines meet the picture round them: sharply, fading over their outer half, hazy all the way from their middle, or as a highlighter that tints what they cross and leaves writing readable"),
            ),
            Target::Dashes(dashes) => (
                dashes.caption().to_owned(),
                messages::text("How the line, the polygon and the curve are laid: in one piece, in dashes, as a row of dots, fading from the whole colour where they begin to nothing where they end — filled, outward from the first corner clicked — or as an arrow pointing where they end"),
            ),
            Target::TextSize(size) => (
                messages::format("Letters {size} pixels tall", &[("size", &regional::integer(size))]),
                messages::text("How tall the text tool letters the words typed onto the picture"),
            ),
            Target::Filled => {
                if self.settings.filled {
                    (
                        messages::text("Filled").to_owned(),
                        messages::text("Shapes are filled in — click to draw them as outlines"),
                    )
                } else {
                    (
                        messages::text("Outline").to_owned(),
                        messages::text("Shapes are drawn as outlines — click to fill them in"),
                    )
                }
            }
            _ => return None,
        };
        Some(Tip {
            name,
            detail,
            anchor,
        })
    }

    pub const COMMAND_ACTION_SOURCE: WidgetSource = widget_source!(Action);

    fn report_colour(&mut self, secondary: bool, colour: u32) {
        let key = if secondary {
            "Second colour is {colour}"
        } else {
            "Drawing in {colour}"
        };
        self.report(messages::notice(key, &[("colour", &colour_name(colour))]));
    }

    fn activate(&mut self, target: Target) {
        let before = (self.settings, self.secondary);
        match target {
            Target::Command(command) => self.run(command),
            Target::Tool(tool) => self.choose_tool(tool),
            Target::Size(size) => {
                self.settings.size = size;
                self.report(messages::notice(
                    "Drawing {size} pixels wide",
                    &[("size", &regional::integer(size))],
                ));
            }
            Target::Tolerance(tolerance) => {
                self.settings.tolerance = tolerance;
                self.report(messages::notice(
                    if self.tool == Tool::Select {
                        "Selecting colours within {percent}% of the one clicked"
                    } else {
                        "Filling colours within {percent}% of the one clicked"
                    },
                    &[("percent", &regional::integer(tolerance_percent(tolerance)))],
                ));
            }
            Target::Selecting(selecting) => {
                self.settings.selecting = selecting;
                self.report(messages::plain(match selecting {
                    Selecting::Box => "Selecting boxes: drag across the picture",
                    Selecting::Shape => "Selecting shapes: click one",
                }));
            }
            Target::Opacity(opacity) => {
                self.settings.opacity = opacity;
                self.report(messages::notice(
                    "Drawing at {opacity}% opacity",
                    &[("opacity", &regional::integer(opacity))],
                ));
            }
            Target::StarPoints(points) => {
                self.settings.star_points = points;
                self.report(messages::notice(
                    "Drawing stars with {points} points",
                    &[("points", &regional::integer(points))],
                ));
            }
            Target::Tilt(tilt) => {
                self.settings.tilt = tilt;
                self.report(if tilt == 0 {
                    messages::plain("Drawing shapes upright")
                } else {
                    messages::notice(
                        "Drawing shapes tilted {angle}",
                        &[("angle", &tilt_name(tilt))],
                    )
                });
            }
            Target::TextSize(size) => {
                self.settings.text_size = size;
                self.report(messages::notice(
                    "Lettering {size} pixels tall",
                    &[("size", &regional::integer(size))],
                ));
            }
            Target::Edge(edge) => {
                self.settings.edge = edge;
                self.report(edge.drawing_notice(self.tool == Tool::Line));
            }
            Target::Dashes(dashes) => {
                self.settings.dashes = dashes;
                self.report(dashes.drawing_notice());
            }
            Target::SprayAmount(amount) => {
                self.settings.spray_amount = amount;
                self.report(crate::tool::spray_notice(amount));
            }
            Target::Filled => {
                self.settings.filled = !self.settings.filled;
                self.report(messages::plain(if self.settings.filled {
                    "Shapes are filled (x)"
                } else {
                    "Shapes are outlined (x)"
                }));
            }
            Target::Swatch(index) | Target::Recent(index) => {
                let colour = match target {
                    Target::Swatch(_) => PALETTE.get(index).copied(),
                    _ => self.recent.get(index).copied(),
                };
                if let Some(colour) = colour {
                    if self.press_secondary {
                        self.secondary = colour;
                    } else {
                        self.settings.colour = colour;
                    }
                    self.report_colour(self.press_secondary, colour);
                }
            }
            Target::Primary => self.open_picker(Choosing::First),
            Target::Secondary => self.open_picker(Choosing::Second),
            Target::Keep => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.keep = !dialog.keep;
                }
            }
            Target::Scale(percent) => self.scale_fields(percent),
            // Both act on the one failure whose buttons were pressed, by its
            // number: a failure dismissed or written since meanwhile is left
            // alone, and Retry only writes a picture that has not changed.
            Target::RetryExport(id) => {
                if self.export_guard.release(&target, Instant::now())
                    && self.can_retry_jpeg_export(id)
                {
                    self.retry_jpeg_export(id);
                }
            }
            Target::DismissExport(id) => {
                if self.export_guard.release(&target, Instant::now()) {
                    self.jpeg_export.acknowledge_failure(id);
                }
            }
            Target::Confirm => self.confirm_dialog(),
            Target::Cancel => {
                self.dialog = None;
                self.report("");
            }
            // A press on a field is the shared field input's, which places
            // the caret where it landed before the window hears of it.
            Target::Picture
            | Target::Canvas
            | Target::Handle(_)
            | Target::PieceHandle(_)
            | Target::Field(_)
            | Target::ColumnScroll => {}
        }
        // Words still being typed are laid again in whatever was just chosen
        // for them: another colour, a share of it, another size.
        self.redraw_lettering();
        if before != (self.settings, self.secondary) {
            self.draft_changed();
        }
        self.reveal_column(target);
        self.redraw = true;
    }

    pub const TOOL_ACTION_SOURCE: WidgetSource = widget_source!(Action);

    pub fn choose_tool(&mut self, tool: Tool) {
        self.finish_pen();
        if tool != Tool::Select {
            self.after_region
                .retain(|action| !matches!(action, AfterRegion::Shape(..)));
        }
        if tool != self.tool && !self.region_accepted {
            self.abandon_region();
        }
        // Another tool acts on the picture, so it waits while the piece above
        // cannot be put down; the reason stays on the status line.
        if tool != Tool::Select && self.settle_floating().is_err() {
            return;
        }
        if tool != self.tool {
            self.finish_polygon(false);
            self.finish_lettering();
        }
        self.tool = tool;
        self.column_scroll.clamp(self.layout().column_extent);
        self.reveal_column(Target::Tool(tool));
        self.report(messages::plain(tool.hint_key()));
    }

    pub(crate) fn clamp_column(&mut self) {
        self.column_scroll.clamp(self.layout().column_extent);
    }
    fn reveal_column(&mut self, target: Target) {
        if !target.is_column_control() {
            return;
        }
        self.clamp_column();
        let layout = self.layout();
        if let Some(area) = layout.unclipped_area_of(target) {
            let top = (i64::from(area.y) - i64::from(layout.column_view.y))
                + i64::try_from(self.column_scroll.offset()).unwrap_or(i64::MAX);
            let start = usize::try_from(top.max(0)).unwrap_or(0);
            self.column_scroll.reveal(
                start,
                usize::try_from(area.height).unwrap_or(0),
                layout.column_extent,
            );
        }
    }

    pub const DRAW_ACTION_SOURCE: WidgetSource = widget_source!(Action);

    fn draw_settings(&self, secondary: bool) -> Settings {
        Settings {
            colour: if secondary {
                self.secondary
            } else {
                self.settings.colour
            },
            ..self.settings
        }
    }

    fn defer_gesture(&mut self, x: f64, y: f64, secondary: bool) -> DeferredGesture {
        let gesture = self.deferred_gesture(x, y, secondary);
        self.drag = Some(Drag::Deferred(gesture.clone()));
        gesture
    }

    fn begin_picture_drag(&mut self, x: f64, y: f64, secondary: bool) {
        if self.region_accepted && matches!(self.tool, Tool::Fill | Tool::Gradient) {
            let gesture = self.defer_gesture(x, y, secondary);
            self.after_region.push_back(AfterRegion::Gesture(gesture));
            return;
        }
        if self.floating_scale.as_ref().is_some_and(|scale| {
            scale.released
                && scale
                    .after
                    .iter()
                    .any(|action| matches!(action, AfterScale::Land))
        }) && self.tool != Tool::Select
        {
            let gesture = self.defer_gesture(x, y, secondary);
            self.defer_scale_action(AfterScale::Gesture(gesture));
            return;
        }
        if !self.region_accepted {
            self.abandon_region();
        }
        let placement = self.placement();
        let pixel = placement.pixel(x, y);
        if let Some(floating) = &self.floating {
            if floating.bounds().holds_pixel(pixel.0, pixel.1) {
                self.drag = Some(Drag::Move {
                    grab: (
                        pixel.0.saturating_sub(floating.x),
                        pixel.1.saturating_sub(floating.y),
                    ),
                    lift: None,
                });
                return;
            }
            if self.settle_floating().is_err() {
                return;
            }
            if self.floating.is_some() {
                let gesture = self.defer_gesture(x, y, secondary);
                self.defer_scale_action(AfterScale::Gesture(gesture));
                return;
            }
        }
        // A polygon begins on the picture, but once begun its corners may go
        // anywhere round it: a shape running off the edge is cut there, like
        // any other.
        if self.tool.takes_points()
            && (self.polygon.is_some() || self.image.bounds().holds_pixel(pixel.0, pixel.1))
        {
            self.abandon_region();
            self.polygon_press(pixel, (x, y), secondary);
            return;
        }
        // The room around the picture is for pushing it about, whatever tool
        // is chosen: the view takes hold of it with the button pressed.
        if !self.image.bounds().holds_pixel(pixel.0, pixel.1) {
            let button = if secondary { BTN_RIGHT } else { BTN_LEFT };
            let placed = self.placed();
            self.view.start_pan(&placed, button, (x, y), 0.0);
            return;
        }
        let settings = self.draw_settings(secondary);
        match self.tool {
            Tool::Select => {
                // Pressing inside what is already chosen takes hold of it:
                // dragging from there carries that part of the picture about,
                // while a press that never moves leaves the selection alone.
                if let Some(selection) = self.selection.filter(|_| self.chosen_holds(pixel)) {
                    self.drag = Some(Drag::Move {
                        grab: (
                            pixel.0.saturating_sub(selection.x),
                            pixel.1.saturating_sub(selection.y),
                        ),
                        lift: Some(selection),
                    });
                    return;
                }
                self.qr_source_changed();
                self.selection = None;
                self.shape = None;
                if self.settings.selecting == Selecting::Shape {
                    if self.region_accepted {
                        self.after_region.push_back(AfterRegion::Shape(
                            pixel,
                            self.settings.tolerance,
                            ShapeWait {
                                at: (x, y),
                                released: false,
                            },
                        ));
                        self.drag = Some(Drag::Choosing);
                        return;
                    }
                    self.choose_shape(pixel);
                    return;
                }
                self.drag = Some(Drag::Select { start: pixel });
            }
            Tool::Text => {
                self.abandon_region();
                self.begin_lettering(pixel, secondary);
            }
            Tool::Fill => {
                if settings.ink() >> 24 == 0
                    || (settings.tolerance == 0
                        && image::blend(self.image.pixel(pixel.0, pixel.1), settings.ink(), 1.0)
                            == self.image.pixel(pixel.0, pixel.1))
                {
                    return;
                }
                self.begin_region();
                self.document.set_external_unsaved(true);
                self.queue_region(
                    self.image.clone(),
                    RegionOperation::Fill {
                        point: pixel,
                        colour: settings.ink(),
                        tolerance: settings.tolerance,
                    },
                    self.region_area.clone(),
                );
            }
            Tool::Picker => {
                if let Ok(Some(colour)) = self.tool.click(&mut self.image, pixel, settings) {
                    if secondary {
                        self.secondary = colour;
                    } else {
                        self.settings.colour = colour;
                    }
                    self.keep_recent(colour);
                    self.report(messages::notice(
                        "Took {colour}",
                        &[("colour", &colour_name(colour))],
                    ));
                }
            }
            Tool::Gradient => {
                let colours = self.gradient_colours(secondary);
                if colours.0 >> 24 == 0 && colours.1 >> 24 == 0 {
                    return;
                }
                self.begin_region();
                self.document.set_external_unsaved(true);
                self.region_original = Some(self.image.clone());
                let from = placement.image_point(x, y);
                let base = self.image.clone();
                let area = self.region_area.clone();
                self.drag = Some(Drag::Gradient {
                    from,
                    area: area.clone(),
                    base: base.clone(),
                    secondary,
                });
                self.queue_region(
                    base,
                    RegionOperation::Gradient {
                        from,
                        to: from,
                        colours,
                        tolerance: settings.tolerance,
                        finished: false,
                    },
                    area,
                );
                self.report(messages::plain(
                    "Drag the way the colour should change, then let go",
                ));
            }
            tool if tool.is_shape() => {
                self.abandon_region();
                self.drag = Some(Drag::Shape {
                    start: pixel,
                    base: self.image.clone(),
                    settings,
                });
                self.touched();
            }
            tool => {
                self.abandon_region();
                match Stroke::begin(&mut self.image, pixel, tool, settings) {
                    Ok(stroke) => {
                        self.drag = Some(Drag::Freehand(Box::new(stroke)));
                        self.touched();
                    }
                    Err(trouble) => self.report_trouble(trouble),
                }
            }
        }
    }

    fn gradient_colours(&self, secondary: bool) -> (u32, u32) {
        let opacity = self.settings.opacity;
        let (start, end) = if secondary {
            (self.secondary, self.settings.colour)
        } else {
            (self.settings.colour, self.secondary)
        };
        (with_opacity(start, opacity), with_opacity(end, opacity))
    }

    /// Adds a custom colour to the recent row without reordering existing slots (FIFO replacement
    /// when full) so swatches keep stable positions.
    fn keep_recent(&mut self, colour: u32) {
        if PALETTE.contains(&colour) || self.recent.contains(&colour) {
            return;
        }
        if self.recent.len() < RECENT_COLOURS {
            self.recent.push(colour);
        } else {
            let place = self.recent_next % RECENT_COLOURS;
            self.recent[place] = colour;
            self.recent_next = place + 1;
        }
        self.redraw = true;
    }

    fn put_down_drafts(&mut self) {
        self.finish_pen();
        if let Some((x, y)) = self.pointer {
            self.finish_drag(x, y);
        }
        self.view.drop_hold();
        self.finish_polygon(false);
        self.finish_lettering();
    }

    /// Handles a polygon click: clicking the first corner closes it; right-clicking or re-clicking
    /// the last corner (double-click) finishes an open polyline.
    fn polygon_press(&mut self, pixel: (i32, i32), point: (f64, f64), secondary: bool) {
        let placement = self.placement();
        let Some(draft) = self.polygon.as_mut() else {
            self.polygon = Some(PolygonDraft {
                base: self.image.clone(),
                corners: vec![pixel],
                secondary,
                smooth: self.tool == Tool::Curve,
            });
            self.redraw_polygon(Some(point));
            self.draft_changed();
            self.report(messages::plain(
                "Click the next corner — Escape takes the polygon back",
            ));
            return;
        };
        if draft.closes_at(&placement, point) {
            self.finish_polygon(true);
            return;
        }
        if secondary || draft.corners.last() == Some(&pixel) {
            self.finish_polygon(false);
            return;
        }
        draft.corners.push(pixel);
        let count = draft.corners.len();
        self.redraw_polygon(Some(point));
        self.draft_changed();
        self.report(messages::plain(if count >= 3 {
            "Click the next corner, the first one to close the shape, or press Enter to end it here"
        } else {
            "Click the next corner, or press Enter to end the line here"
        }));
    }

    /// Redraws the in-progress polygon preview with a rubber-band edge to `pointer`, previewing
    /// closure when hovering the first corner.
    fn redraw_polygon(&mut self, pointer: Option<(f64, f64)>) {
        let Some(draft) = self.polygon.as_ref() else {
            return;
        };
        let placement = self.placement();
        let closing = pointer.is_some_and(|point| draft.closes_at(&placement, point));
        let mut corners = draft.corners.clone();
        if let Some((x, y)) = pointer.filter(|_| !closing) {
            let pixel = placement.pixel(x, y);
            if corners.last() != Some(&pixel) {
                corners.push(pixel);
            }
        }
        let settings = self.draw_settings(draft.secondary);
        let mut image = draft.base.clone();
        match Tool::polygon(&mut image, &corners, settings, draft.smooth, closing) {
            Ok(()) => self.image = image,
            Err(trouble) => self.report_trouble(trouble),
        }
        self.redraw = true;
    }

    /// Commits the polygon as one undo step (closed loop if `closed`, open polyline otherwise);
    /// discards a single-corner draft with no history entry.
    fn finish_polygon(&mut self, closed: bool) {
        let Some(draft) = self.polygon.take() else {
            return;
        };
        self.redraw = true;
        let count = draft.corners.len();
        if count < 2 {
            self.image = draft.base;
            self.draft_cancelled();
            self.report("");
            return;
        }
        let settings = self.draw_settings(draft.secondary);
        let mut image = draft.base.clone();
        if let Err(trouble) =
            Tool::polygon(&mut image, &draft.corners, settings, draft.smooth, closed)
        {
            // The polygon stays begun, to be finished once there is room.
            self.polygon = Some(draft);
            self.report_trouble(trouble);
            return;
        }
        self.image = image;
        self.remember(draft.base);
        self.touched();
        let open = !Tool::closes(settings, count, closed);
        let key = match (draft.smooth, open) {
            (true, true) => "Drew an open curve through {count} points",
            (true, false) => "Drew a curve through {count} points",
            (false, true) => "Drew a line through {count} points",
            (false, false) => "Drew a polygon with {count} corners",
        };
        self.report(messages::plural_notice(
            key,
            count as u64,
            &[("count", &regional::integer(count))],
        ));
    }

    fn cancel_polygon(&mut self) {
        if let Some(draft) = self.polygon.take() {
            self.image = draft.base;
            self.report(messages::plain("Took the polygon back"));
            self.draft_cancelled();
            self.redraw = true;
        }
    }

    /// Take back the last corner clicked, and the whole polygon with its only
    /// one.
    fn drop_last_corner(&mut self) {
        let Some(draft) = self.polygon.as_mut() else {
            return;
        };
        draft.corners.pop();
        if draft.corners.is_empty() {
            self.cancel_polygon();
            return;
        }
        self.redraw_polygon(self.pointer);
        self.draft_changed();
    }

    fn begin_lettering(&mut self, at: (i32, i32), secondary: bool) {
        self.finish_lettering();
        self.lettering = Some(Lettering {
            base: self.image.clone(),
            at,
            field: Field::new("").with_limit(usize::MAX),
            secondary,
            measure: OnPicture {
                text: Rc::clone(&self.text),
                zoom: Cell::new(self.placement().zoom()),
            },
        });
        self.draft_changed();
        self.report(messages::plain(
            "Type the words, then press Enter to put them down",
        ));
    }

    fn redraw_lettering(&mut self) {
        let Some(lettering) = self.lettering.as_ref() else {
            return;
        };
        let settings = self.draw_settings(lettering.secondary);
        let mut image = lettering.base.clone();
        let laid = crate::tool::letter(
            &mut image,
            &self.text,
            lettering.baseline(settings.text_size),
            lettering.field.text(),
            settings,
        );
        match laid {
            Ok(()) => self.image = image,
            Err(trouble) => self.report_trouble(trouble),
        }
        self.redraw = true;
    }

    /// Put the words down as they stand, as one step of the history. Nothing
    /// typed leaves nothing, and no step.
    fn finish_lettering(&mut self) {
        self.redraw_lettering();
        let Some(lettering) = self.lettering.take() else {
            return;
        };
        self.redraw = true;
        let words = lettering.field.text().to_owned();
        if words.trim().is_empty() {
            self.image = lettering.base;
            self.draft_cancelled();
            self.report("");
            return;
        }
        self.remember(lettering.base);
        self.touched();
        self.report(messages::detail("lettered.heading", &[], words));
    }

    fn cancel_lettering(&mut self) {
        if let Some(lettering) = self.lettering.take() {
            self.image = lettering.base;
            self.report(messages::plain("Took the words back"));
            self.draft_cancelled();
            self.redraw = true;
        }
    }

    /// The words being typed as the shared field sees them: where they stand
    /// in the window and how wide each of them is there, which is where its
    /// caret is drawn and where a press inside them puts it.
    pub fn lettering_view(&self) -> Option<View<'_>> {
        let lettering = self.lettering.as_ref()?;
        let placement = self.placement();
        let zoom = placement.zoom();
        lettering.measure.zoom.set(zoom);
        let size = self.settings.text_size;
        let (x, y) = lettering.baseline(size);
        let (left, baseline) = placement.window_point(f64::from(x), f64::from(y));
        let size = size as f32;
        let ascent = f64::from(size) * LETTER_ASCENT * zoom;
        let descent = f64::from(size) * LETTER_DESCENT * zoom;
        // Pad box by 3px to match Field's internal caret inset.
        let top = (baseline - ascent).floor() as i32 - 3;
        let bottom = (baseline + descent).ceil() as i32 + 3;
        let mut view = View {
            field: &lettering.field,
            text: &lettering.measure,
            area: Rect::new(
                left.round() as i32,
                top,
                self.layout().canvas.width,
                bottom - top,
            ),
            size,
        };
        // A prior exact width keeps the box steady while new geometry is
        // prepared. It is only for sizing: input still needs the current line.
        if let Some(width) = view.retained_width() {
            view.area.width = width.saturating_add(16);
        }
        Some(view)
    }

    pub fn picking(&self) -> Option<&Picking> {
        self.picking.as_ref()
    }

    /// Set the public hue through the same shared picker as pointer input.
    pub fn set_picker_hue(&mut self, hue: f64) -> bool {
        if !hue.is_finite() || !(0.0..=360.0).contains(&hue) {
            return false;
        }
        let Some(picking) = self.picking.as_mut() else {
            return false;
        };
        picking.picker.set_hue(hue);
        self.take_picked(false);
        true
    }

    fn colour_of(&self, choosing: Choosing) -> u32 {
        match choosing {
            Choosing::First => self.settings.colour,
            Choosing::Second => self.secondary,
        }
    }

    fn set_colour_of(&mut self, choosing: Choosing, colour: u32) {
        let previous = self.colour_of(choosing);
        match choosing {
            Choosing::First => self.settings.colour = colour,
            Choosing::Second => self.secondary = colour,
        }
        // Words still being typed follow the colour as it is picked.
        self.redraw_lettering();
        if previous != colour {
            self.draft_changed();
        }
    }

    /// Opens the colour picker for `choosing`, or closes it (keeping the picked colour) if already
    /// open for that slot.
    fn open_picker(&mut self, choosing: Choosing) {
        if let Some(open) = self.picking.as_ref().map(|picking| picking.choosing) {
            self.close_picker();
            if open == choosing {
                return;
            }
        }
        let colour = self.colour_of(choosing);
        let [_, red, green, blue] = colour.to_be_bytes();
        let rgb = [red, green, blue];
        let mut digits = Field::new(hex_rgb(rgb));
        digits.select_all();
        self.picking = Some(Picking {
            picker: Picker::new(rgb),
            digits,
            choosing,
            dragging: None,
            before: colour,
        });
        self.report(messages::plain(match choosing {
            Choosing::First => "Pick the colour to draw with — Enter keeps it, Escape puts it back",
            Choosing::Second => "Pick the second colour — Enter keeps it, Escape puts it back",
        }));
        self.redraw = true;
    }

    /// Make the colour the picker stands on the colour it is open over.
    /// `typed` says the digits moved the picker, so they are left as they
    /// were typed.
    fn take_picked(&mut self, typed: bool) {
        let Some(picking) = self.picking.as_mut() else {
            return;
        };
        let rgb = picking.picker.rgb();
        if !typed {
            picking.digits.set(hex_rgb(rgb));
            picking.digits.select_all();
        }
        let choosing = picking.choosing;
        self.set_colour_of(choosing, opaque(rgb));
        self.redraw = true;
    }

    /// The digits were edited. Once they are a colour the picker moves to
    /// it; half-typed digits change nothing, because they are on their way to
    /// being one.
    fn picker_digits_changed(&mut self) {
        let Some(picking) = self.picking.as_mut() else {
            return;
        };
        let Ok(rgb) = parse_rgb(picking.digits.text()) else {
            return;
        };
        picking.picker.set_rgb(rgb);
        self.take_picked(true);
    }

    fn close_picker(&mut self) {
        if let Some(picking) = self.picking.take() {
            let colour = self.colour_of(picking.choosing);
            if colour != picking.before {
                self.keep_recent(colour);
            }
            self.report_colour(picking.choosing == Choosing::Second, colour);
            self.redraw = true;
        }
    }

    fn report_invalid_hex(&mut self) {
        self.report_trouble(messages::plain(
            "Type the colour as six hexadecimal digits, such as #f4a6bb.", // theme-ratchet: content
        ));
    }

    /// Enter: close the picker keeping what it picked — unless the digits
    /// typed into it are not a colour yet, which is said, and left to be put
    /// right.
    fn keep_picked(&mut self) {
        let Some(picking) = self.picking.as_ref() else {
            return;
        };
        if parse_rgb(picking.digits.text()).is_err() {
            self.report_invalid_hex();
            return;
        }
        self.close_picker();
    }

    fn give_up_picking(&mut self) {
        if let Some(picking) = self.picking.take() {
            self.set_colour_of(picking.choosing, picking.before);
            self.report(messages::plain("Put the colour back"));
            self.redraw = true;
        }
    }

    /// Handles a pointer press while the picker is open, returning whether it consumed the press.
    /// Off-panel clicks close and pass through, except on the active swatch (consumed so it does
    /// not re-open).
    fn press_on_the_picker(&mut self, x: f64, y: f64) -> bool {
        use seeddesk_app_widgets::colour_picker::panel::Part;
        use seeddesk_app_widgets::popover::{self, Press};
        let layout = self.layout();
        let Some((picking, places)) = self.picking.as_mut().and_then(|picking| {
            let places = layout.picker(picking.choosing)?;
            Some((picking, places))
        }) else {
            return false;
        };
        let part = match popover::press(&places.frame, x, y) {
            Press::On => match places.part_at(x, y) {
                Some(Part::Square) => PickerPart::Square,
                Some(Part::Strip) => PickerPart::Strip,
                Some(Part::Digits) | None => return true,
            },
            Press::Away => {
                self.close_picker();
                return true;
            }
            Press::Lands => {
                self.close_picker();
                return false;
            }
        };
        picking.dragging = Some(part);
        self.picker_follows(x, y);
        true
    }

    /// The pointer moved while the picker is open: a held part of it picks
    /// the colour under the pointer, and over the panel nothing behind it is
    /// under the pointer. Says whether the picker took the motion.
    fn picker_follows(&mut self, x: f64, y: f64) -> bool {
        let Some(choosing) = self.picking.as_ref().map(|picking| picking.choosing) else {
            return false;
        };
        let Some(places) = self.layout().picker(choosing) else {
            return false;
        };
        let Some(picking) = self.picking.as_mut() else {
            return false;
        };
        match picking.dragging {
            Some(PickerPart::Square) => picking.picker.aim_square(places.square, x, y),
            Some(PickerPart::Strip) => picking.picker.aim_strip(places.strip, y),
            None => return places.holds(x, y),
        }
        self.take_picked(false);
        true
    }

    /// Records undo history on lift rather than drag end so Escape and undo revert the move in one
    /// step.
    fn lift_selection(&mut self, area: Rect) -> bool {
        self.lift_selection_as(area, Ok)
    }

    /// Lifts the selection and transforms it with `make` (e.g. flip); all fallible allocations run
    /// before mutating state so OOM leaves the picture unchanged.
    fn lift_selection_as(
        &mut self,
        area: Rect,
        make: impl FnOnce(Image) -> Result<Image, crate::messages::Notice>,
    ) -> bool {
        let piece = match self.chosen_shape() {
            Some(shape) => self.image.cut_out(shape),
            None => self.image.cropped(area),
        };
        let Ok(piece) = piece else {
            return false;
        };
        let made = make(piece).and_then(|piece| self.cleared(area).map(|cleared| (piece, cleared)));
        let (piece, cleared) = match made {
            Ok(made) => made,
            Err(trouble) => {
                self.report_trouble(trouble);
                return false;
            }
        };
        self.remember_now();
        self.image = cleared;
        self.qr_source_changed();
        self.floating = Some(Floating {
            image: piece,
            x: area.x,
            y: area.y,
            lifted: Some(area),
            origin: self
                .history
                .newest()
                .map(|step| (std::sync::Arc::new(step.image.clone()), area)),
        });
        self.qr_source_changed();
        self.selection = None;
        self.touched();
        self.report(messages::plain(
            "Moving the selection — drop it, or press Escape to put it back",
        ));
        true
    }

    /// The box the handles that pull a piece larger or smaller stand round: a
    /// picture waiting to be put down, or else the selection while the select
    /// tool is in hand and the selection is not still being pulled out.
    pub fn piece(&self) -> Option<Rect> {
        if let Some(floating) = &self.floating {
            return Some(floating.bounds());
        }
        if self.tool != Tool::Select
            || self.polygon.is_some()
            || self.lettering.is_some()
            || matches!(self.drag, Some(Drag::Select { .. }))
        {
            return None;
        }
        self.selection
    }

    pub const SCALE_ACTION_SOURCE: WidgetSource = widget_source!(Action);

    /// Starts resizing a floating piece or selection; a non-floating selection is not lifted off
    /// the canvas until the handle actually moves.
    fn begin_scale(&mut self, handle: Handle, x: f64, y: f64) {
        let (from, original) = match (&self.floating, self.piece()) {
            (Some(floating), _) => (floating.bounds(), Some(floating.image.clone())),
            (None, Some(selection)) => (selection, None),
            (None, None) => return,
        };
        self.drag = Some(Drag::Scale {
            handle,
            grab: self.placement().image_point(x, y),
            from,
            original,
        });
    }

    fn take_up_piece(&mut self, from: Rect) -> Option<Image> {
        if self.floating.is_none() && !self.lift_selection(from) {
            return None;
        }
        self.floating
            .as_ref()
            .map(|floating| floating.image.clone())
    }

    /// Scales the floating piece from `original` into `area`, returning false if Escape already
    /// dropped it mid-drag. Uses fast nearest-neighbor sampling while dragging (`!finished`) on
    /// large pieces and full resampling on release.
    fn scale_floating(&mut self, original: &Image, from: Rect, area: Rect, finished: bool) -> bool {
        if self.floating.is_none() {
            return false;
        }
        let quick =
            !finished && i64::from(area.width) * i64::from(area.height) > LIVE_RESAMPLE_PIXELS;
        self.floating_scale = Some(FloatingScale {
            id: self.image_work_id.wrapping_add(1),
            released: finished,
            moved: false,
            after: Default::default(),
        });
        if let Some(floating) = &mut self.floating {
            floating.x = area.x;
            floating.y = area.y;
        }
        self.queue_image_work(
            original.clone(),
            ImageOperation::Floating { from, area, quick },
        );
        true
    }

    pub fn chosen_shape(&self) -> Option<&FloodArea> {
        self.shape
            .as_deref()
            .filter(|shape| self.selection == Some(shape.bounds()) && shape.fits(&self.image))
    }

    fn chosen_holds(&self, pixel: (i32, i32)) -> bool {
        match (self.chosen_shape(), self.selection) {
            (Some(shape), _) => shape.share(pixel.0, pixel.1) > 0,
            (None, Some(selection)) => selection.holds_pixel(pixel.0, pixel.1),
            (None, None) => false,
        }
    }

    /// Choose the shape of alike colour one press lands on, and take hold of
    /// it, so that a press and a drag on a shape carries it straight off.
    fn choose_shape(&mut self, pixel: (i32, i32)) {
        let at = self
            .placement()
            .window_point(f64::from(pixel.0) + 0.5, f64::from(pixel.1) + 0.5);
        self.choose_shape_waiting(
            pixel,
            self.settings.tolerance,
            ShapeWait {
                at,
                released: false,
            },
        );
    }
    fn choose_shape_waiting(&mut self, pixel: (i32, i32), tolerance: u32, waiting: ShapeWait) {
        self.begin_region();
        self.shape_wait = Some(waiting);
        self.drag = Some(Drag::Choosing);
        self.queue_region(
            self.image.clone(),
            RegionOperation::Choose {
                point: pixel,
                tolerance,
            },
            self.region_area.clone(),
        );
    }

    /// Returns a copy of the image with the selection cleared to the secondary colour (blending
    /// antialiased shape borders so no fringe remains); non-mutating so OOM leaves state unchanged.
    fn cleared(&self, area: Rect) -> Result<Image, crate::messages::Notice> {
        let secondary = self.secondary;
        let mut image = self.image.clone();
        match self.chosen_shape() {
            Some(shape) => {
                image.paint_area(shape, image::Paint::Replace, |_, _| secondary)?;
            }
            None => image.fill(area, secondary, image::Paint::Replace)?,
        }
        Ok(image)
    }

    /// Restores a lifted selection and the hole it left behind as a single operation (used by both
    /// Escape and Undo).
    fn put_lifted_back(&mut self) -> bool {
        if !self
            .floating
            .as_ref()
            .is_some_and(|floating| floating.lifted.is_some())
        {
            return false;
        }
        let floating = self.floating.take().expect("a lifted piece");
        let step = self.history.retract();
        self.qr_source_changed();
        self.shape = step.as_ref().and_then(|step| step.shape.clone());
        if let Some((original, area)) = floating.origin {
            self.image = original.as_ref().clone();
            self.qr_source_changed();
            self.selection = Some(area.intersect(self.image.bounds()));
        } else if let Some(step) = step {
            self.image = step.image;
            self.qr_source_changed();
            self.selection = floating
                .lifted
                .map(|area| area.intersect(self.image.bounds()));
        }
        self.touched();
        self.after_picture_changed();
        true
    }

    /// A freehand stroke that could not be drawn further ends where the last
    /// step that could be drawn left it, as one step to undo, and says why.
    fn stop_stroke(&mut self, stroke: Stroke, trouble: crate::messages::Notice) {
        let base = stroke.into_base();
        if self.image != base {
            self.remember(base);
            self.touched();
        }
        self.redraw = true;
        self.report_trouble(trouble);
    }

    fn pending_shape_wait_mut(&mut self) -> Option<&mut ShapeWait> {
        self.shape_wait.as_mut().or_else(|| {
            self.after_region
                .iter_mut()
                .rev()
                .find_map(|action| match action {
                    AfterRegion::Shape(_, _, waiting) => Some(waiting),
                    _ => None,
                })
        })
    }

    fn continue_drag(&mut self, x: f64, y: f64) {
        let placement = self.placement();
        let pixel = placement.pixel(x, y);
        let Some(drag) = self.drag.take() else {
            return;
        };
        self.drag = Some(match drag {
            Drag::Deferred(gesture) => {
                gesture.borrow_mut().record_point(x, y);
                Drag::Deferred(gesture)
            }
            Drag::Freehand(mut stroke) => {
                if let Err(trouble) = stroke.moved_to(&mut self.image, pixel) {
                    self.stop_stroke(*stroke, trouble);
                    return;
                }
                Drag::Freehand(stroke)
            }
            Drag::Shape {
                start,
                base,
                settings,
            } => {
                self.image.clone_from(&base);
                // The shape is drawn again from the picture before it on the
                // next step, when there may be room for it.
                if let Err(trouble) = self.tool.shape(&mut self.image, start, pixel, settings) {
                    self.report_trouble(trouble);
                }
                Drag::Shape {
                    start,
                    base,
                    settings,
                }
            }
            Drag::Select { start } => {
                let area = Rect::covering(start, pixel).intersect(self.image.bounds());
                self.qr_source_changed();
                self.selection = (!area.is_empty()).then_some(area);
                Drag::Select { start }
            }
            Drag::Move { grab, mut lift } => {
                let corner = (
                    pixel.0.saturating_sub(grab.0),
                    pixel.1.saturating_sub(grab.1),
                );
                // A selection is only taken off the picture once the drag
                // really carries it somewhere, so that a click inside one is
                // not a hole in the picture.
                if let Some(area) = lift {
                    if (area.x, area.y) != corner && self.lift_selection(area) {
                        lift = None;
                    }
                }
                if let Some(floating) = &mut self.floating {
                    floating.x = corner
                        .0
                        .clamp(-image::MAX_DIMENSION, i32::MAX - floating.image.width());
                    floating.y = corner
                        .1
                        .clamp(-image::MAX_DIMENSION, i32::MAX - floating.image.height());
                    if let Some(scale) = self.floating_scale.as_mut().filter(|scale| scale.released)
                    {
                        scale.moved = true;
                    } else {
                        self.touched();
                    }
                }
                Drag::Move { grab, lift }
            }
            Drag::Choosing => {
                if let Some(waiting) = self.pending_shape_wait_mut() {
                    waiting.at = (x, y);
                }
                Drag::Choosing
            }
            Drag::Gradient {
                from,
                area,
                base,
                secondary,
            } => {
                self.queue_region(
                    base.clone(),
                    RegionOperation::Gradient {
                        from,
                        to: placement.image_point(x, y),
                        colours: self.gradient_colours(secondary),
                        tolerance: self.settings.tolerance,
                        finished: false,
                    },
                    area.clone(),
                );
                Drag::Gradient {
                    from,
                    area,
                    base,
                    secondary,
                }
            }
            Drag::Resize { handle, grab, .. } => {
                let point = placement.image_point(x, y);
                Drag::Resize {
                    handle,
                    grab,
                    area: self.pulled_canvas(handle, (point.0 - grab.0, point.1 - grab.1)),
                }
            }
            Drag::Scale {
                handle,
                grab,
                from,
                mut original,
            } => {
                let point = placement.image_point(x, y);
                let area = pulled_piece(handle, from, (point.0 - grab.0, point.1 - grab.1));
                if area != from && original.is_none() {
                    original = self.take_up_piece(from);
                }
                if let Some(original) = &original {
                    if self.scale_floating(original, from, area, false) {
                        self.report(messages::size_notice(
                            "Resizing it to {width} × {height}",
                            area.width,
                            area.height,
                        ));
                    }
                }
                Drag::Scale {
                    handle,
                    grab,
                    from,
                    original,
                }
            }
        });
        self.redraw = true;
    }

    fn finish_drag(&mut self, x: f64, y: f64) {
        let placement = self.placement();
        let pixel = placement.pixel(x, y);
        let Some(drag) = self.drag.take() else {
            return;
        };
        match drag {
            Drag::Deferred(gesture) => {
                let mut gesture = gesture.borrow_mut();
                gesture.record_point(x, y);
                gesture.released = true;
            }
            Drag::Freehand(mut stroke) => {
                if let Err(trouble) = stroke.end(&mut self.image) {
                    self.stop_stroke(*stroke, trouble);
                    return;
                }
                self.remember(stroke.into_base());
                self.touched();
            }
            Drag::Shape { base, .. } => {
                self.remember(base);
                self.touched();
            }
            Drag::Choosing => {
                if let Some(waiting) = self.pending_shape_wait_mut() {
                    waiting.at = (x, y);
                    waiting.released = true;
                }
            }
            Drag::Gradient {
                from,
                area,
                base,
                secondary,
            } => {
                self.queue_region(
                    base,
                    RegionOperation::Gradient {
                        from,
                        to: placement.image_point(x, y),
                        colours: self.gradient_colours(secondary),
                        tolerance: self.settings.tolerance,
                        finished: true,
                    },
                    area,
                );
            }
            Drag::Select { start } => {
                // A drag that never left one pixel is a click: it chooses
                // nothing, which is how somebody drops a selection.
                let area = Rect::covering(start, pixel).intersect(self.image.bounds());
                self.qr_source_changed();
                self.selection =
                    (!area.is_empty() && (area.width > 1 || area.height > 1)).then_some(area);
                match self.selection {
                    Some(selection) => self.report(messages::size_notice(
                        "Selected {width} × {height} — crop, copy, or clear it",
                        selection.width,
                        selection.height,
                    )),
                    None => self.report(""),
                }
            }
            Drag::Move { .. } => {}
            Drag::Resize { area, .. } => self.recanvas_to(area),
            Drag::Scale {
                handle,
                grab,
                from,
                original,
            } => {
                // A handle clicked and never carried anywhere lifted nothing
                // and changes nothing.
                let point = placement.image_point(x, y);
                let area = pulled_piece(handle, from, (point.0 - grab.0, point.1 - grab.1));
                if original.is_some_and(|original| self.scale_floating(&original, from, area, true))
                {
                    self.report(messages::size_notice(
                        "Resized it to {width} × {height} — drag it into place, then click away or press Enter",
                        area.width,
                        area.height,
                    ));
                }
            }
        }
        self.redraw = true;
    }

    /// A turn of the wheel over one of the resize panel's sizes steps that
    /// size, a notch away from the person raising it, and is the panel's
    /// rather than the view's behind it.
    fn size_wheel(&mut self, (x, y): (f64, f64), notches: f64) -> bool {
        if self.document.standing() {
            return false;
        }
        let sizes = self.dialog.as_ref().map_or(0, |dialog| dialog.fields.len());
        let Some(index) = (0..sizes).find(|index| {
            self.size_places(*index)
                .is_some_and(|places| places.frame.holds(x, y))
        }) else {
            return false;
        };
        if self
            .size_mut(index)
            .is_some_and(|number| number.wheel(notches.round() as i32))
        {
            self.follow_proportions(index);
            self.redraw = true;
        }
        true
    }

    /// Forwards wheel `notches` to the active document panel or modal prompt (scrolling the file
    /// list or absorbing input so the canvas behind does not zoom).
    fn document_wheel(&mut self, notches: f64) {
        if let Some(changed) = self.document.scroll(notches) {
            self.redraw |= changed;
        }
    }

    /// Computes the canvas rect from dragging `handle` by `moved` pixels, keeping opposite edges
    /// fixed and clamping dimensions to `1..=image::MAX_DIMENSION`; zero movement returns exact
    /// current bounds so a click adds no undo step.
    fn pulled_canvas(&self, handle: Handle, moved: (f64, f64)) -> Rect {
        let bounds = self.image.bounds();
        let (across, down) = handle.pull();
        let max = i64::from(image::MAX_DIMENSION);
        let pull_axis = |pull: i32, near: i32, far: i32, delta: f64| {
            let step = delta.round().clamp(-max as f64, max as f64) as i64;
            match pull {
                -1 => (
                    (i64::from(near) + step).clamp(i64::from(far) - max, i64::from(far) - 1) as i32,
                    far,
                ),
                1 => (
                    near,
                    (i64::from(far) + step).clamp(i64::from(near) + 1, i64::from(near) + max)
                        as i32,
                ),
                _ => (near, far),
            }
        };
        let (left, right) = pull_axis(across, bounds.x, bounds.right(), moved.0);
        let (top, bottom) = pull_axis(down, bounds.y, bounds.bottom(), moved.1);
        Rect::new(left, top, right - left, bottom - top)
    }

    pub const HANDLE_ACTION_SOURCE: WidgetSource = widget_source!(Action);

    /// Changes canvas bounds to `area` (in picture pixels) without resampling: expands with white
    /// and crops outside `area`.
    fn recanvas_to(&mut self, area: Rect) {
        if area == self.image.bounds() {
            self.cancel_whole_transform();
            return;
        }
        self.queue_image_work(self.image.clone(), ImageOperation::Canvas(area));
    }

    fn resize_to(&mut self, width: i32, height: i32) {
        if (width, height) == (self.image.width(), self.image.height()) {
            self.cancel_whole_transform();
            return;
        }
        self.queue_image_work(self.image.clone(), ImageOperation::Resize(width, height));
    }

    pub fn resizing_picture(&self) -> bool {
        self.image_work.busy()
    }

    fn cancel_whole_transform(&mut self) -> bool {
        let Some(transform) = self.whole_transform.take() else {
            return false;
        };
        if let Some((path, _)) = transform.export {
            self.cancel_deferred_export(path);
        }
        if let Some(cancel) = &self.image_work_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.image_work.discard_pending();
        self.document.cancel_pending_leave();
        self.redraw = true;
        true
    }

    fn queue_image_work(&mut self, base: Image, operation: ImageOperation) {
        self.abandon_region();
        if let Some(cancel) = self.image_work_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.image_work_id = self.image_work_id.wrapping_add(1);
        if matches!(operation, ImageOperation::Floating { .. }) {
            self.cancel_whole_transform();
        } else {
            self.document.cancel_pending_leave();
            let transform = self.whole_transform.get_or_insert_with(Default::default);
            transform.id = self.image_work_id;
        }
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.image_work_cancel = Some(cancel.clone());
        self.image_work.submit(ImageJob {
            context: self.document_context,
            revision: self.document.revision(),
            id: self.image_work_id,
            base,
            operation,
            cancel,
        });
        self.redraw = true;
        self.poll_image_work();
    }

    fn cancel_region(&mut self) {
        let after = std::mem::take(&mut self.after_region);
        if after
            .iter()
            .any(|action| matches!(action, AfterRegion::Save(_)))
        {
            self.document.cancel_pending_leave();
        }
        if let Some(cancel) = self.region_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.region_original = None;
        self.region_area = Arc::new(std::sync::Mutex::new(None));
        self.shape_wait = None;
        if matches!(self.drag, Some(Drag::Choosing)) {
            self.drag = None;
        }
        self.document.set_external_unsaved(false);
        self.region_accepted = false;
        for action in after {
            match action {
                AfterRegion::Save(pending) => self.resume_save(pending),
                AfterRegion::Export(path, _) => self.cancel_deferred_export(path),
                AfterRegion::Paste(picture) => self.place_pasted(picture),
                _ => {}
            }
        }
    }

    fn abandon_region(&mut self) {
        if let Some(base) = self.region_original.take() {
            self.image = base;
        }
        if matches!(self.drag, Some(Drag::Gradient { .. })) {
            self.drag = None;
        }
        self.cancel_region();
    }

    fn begin_region(&mut self) {
        self.abandon_region();
        self.region_cancel = Some(Arc::new(std::sync::atomic::AtomicBool::new(false)));
        self.region_area = Arc::new(std::sync::Mutex::new(None));
    }

    fn queue_region(&mut self, base: Image, operation: RegionOperation, area: AreaCache) {
        let Some(cancel) = self.region_cancel.clone() else {
            self.region_accepted = false;
            return;
        };
        self.region_accepted = matches!(
            operation,
            RegionOperation::Fill { .. } | RegionOperation::Gradient { finished: true, .. }
        );
        self.region_id = self.region_id.wrapping_add(1);
        self.region_work.submit(RegionJob {
            context: self.document_context,
            revision: self.document.revision(),
            id: self.region_id,
            base,
            operation,
            area,
            cancel,
        });
        self.redraw = true;
        self.poll_region_work();
    }

    fn poll_region_work(&mut self) {
        if self.polling_regions {
            return;
        }
        self.polling_regions = true;
        // Each entry present at admission gets at most one turn in this poll;
        // a callback that requeues it without starting work waits for another.
        let mut dispatches_left = self.after_region.len();
        loop {
            while let Some((job, reply)) = self.region_work.poll() {
                if job.id != self.region_id
                    || job.context != self.document_context
                    || job.revision != self.document.revision()
                    || job.cancel.load(std::sync::atomic::Ordering::Relaxed)
                {
                    if job.id == self.region_id && self.region_cancel.is_some() {
                        self.abandon_region();
                        if matches!(self.drag, Some(Drag::Gradient { .. })) {
                            self.drag = None;
                        }
                    }
                    continue;
                }
                let reply = reply.and_then(|result| result);
                let reply = match reply {
                    Ok(reply) => reply,
                    Err(reason) => {
                        self.abandon_region();
                        self.report_trouble(reason);
                        continue;
                    }
                };
                match job.operation {
                    RegionOperation::Choose { point, .. } => {
                        let waiting = self.shape_wait.take();
                        let after = std::mem::take(&mut self.after_region);
                        self.cancel_region();
                        self.after_region = after;
                        let Some(area) = reply.area else {
                            self.drag = None;
                            continue;
                        };
                        let bounds = area.bounds();
                        self.qr_source_changed();
                        self.selection = Some(bounds);
                        self.shape = Some(area);
                        self.report(messages::size_notice(
                            "Chose a shape {width} × {height} — drag it to move it, or copy it",
                            bounds.width,
                            bounds.height,
                        ));
                        if let Some(ShapeWait { at, released }) = waiting {
                            self.drag = Some(Drag::Move {
                                grab: (
                                    point.0.saturating_sub(bounds.x),
                                    point.1.saturating_sub(bounds.y),
                                ),
                                lift: Some(bounds),
                            });
                            self.continue_drag(at.0, at.1);
                            if released {
                                self.finish_drag(at.0, at.1);
                            }
                        }
                    }
                    RegionOperation::Fill { .. } => {
                        let after = std::mem::take(&mut self.after_region);
                        self.cancel_region();
                        if reply.changed {
                            self.remember(job.base);
                            self.image = reply.image.expect("changed fill output");
                            self.touched();
                            self.report(messages::plain("Filled"));
                        }
                        self.after_region = after;
                    }
                    RegionOperation::Gradient { finished, .. } => {
                        if finished {
                            let after = std::mem::take(&mut self.after_region);
                            self.cancel_region();
                            if reply.changed {
                                self.remember(job.base);
                                self.image = reply.image.expect("changed gradient output");
                                self.touched();
                                self.report(messages::plain("Drew a gradient"));
                            } else {
                                self.image = job.base;
                            }
                            self.after_region = after;
                        } else if let Some(image) = reply.image {
                            self.image = image;
                        }
                    }
                }
                self.redraw = true;
            }
            if self.region_cancel.is_some() || dispatches_left == 0 {
                break;
            }
            dispatches_left -= 1;
            let mut after = std::mem::take(&mut self.after_region);
            let Some(action) = after.pop_front() else {
                break;
            };
            match action {
                AfterRegion::Save(pending) => self.resume_save(pending),
                AfterRegion::Export(path, quality) => self.continue_jpeg_export(path, quality),
                AfterRegion::Paste(picture) => self.place_pasted(picture),
                AfterRegion::Gesture(gesture) => self.replay_gesture(gesture),
                AfterRegion::Shape(point, tolerance, waiting) => {
                    self.choose_shape_waiting(point, tolerance, waiting)
                }
            }
            after.append(&mut self.after_region);
            self.after_region = after;
        }
        self.polling_regions = false;
    }

    fn poll_image_work(&mut self) {
        while let Some((job, reply)) = self.image_work.poll() {
            if job.id != self.image_work_id
                || job.context != self.document_context
                || job.revision != self.document.revision()
                || job.cancel.load(std::sync::atomic::Ordering::Relaxed)
            {
                if job.id == self.image_work_id
                    && job.context == self.document_context
                    && self
                        .floating_scale
                        .as_ref()
                        .is_some_and(|scale| scale.id == job.id)
                {
                    let scale = self.floating_scale.take().unwrap();
                    self.continue_cancelled_scale(scale.after, true);
                }
                continue;
            }
            let whole = if self
                .whole_transform
                .as_ref()
                .is_some_and(|t| t.id == job.id)
            {
                self.whole_transform.take()
            } else {
                None
            };
            let result = reply.and_then(|reply| reply);
            let replacement = match result {
                Ok(image) => image,
                Err(reason) => {
                    let scale = self.floating_scale.take();
                    if let Some((path, _)) = whole.as_ref().and_then(|whole| whole.export.as_ref())
                    {
                        self.jpeg_export.fail(path.clone(), reason.clone());
                    }
                    let save_failed = whole.as_ref().is_some_and(|t| t.save.is_some())
                        || scale.as_ref().is_some_and(|scale| {
                            scale
                                .after
                                .iter()
                                .any(|action| matches!(action, AfterScale::Save(_)))
                        });
                    if whole.is_some() || save_failed {
                        self.document.cancel_pending_leave();
                    }
                    if let Some(scale) = scale {
                        self.continue_cancelled_scale(scale.after, false);
                    }
                    if save_failed {
                        self.report_trouble(crate::messages::context(
                            "The picture was not saved because resizing failed: {reason}",
                            &[],
                            "reason",
                            reason.clone(),
                            "The picture was not saved because resizing failed.",
                        ));
                    } else {
                        self.report_trouble(reason);
                    }
                    continue;
                }
            };
            match job.operation {
                ImageOperation::Rotate(turns) => {
                    self.replace_picture(replacement, false);
                    self.report(messages::plain(match turns {
                        1 => "Turned the picture clockwise",
                        2 => "Turned the picture halfway around",
                        _ => "Turned the picture counterclockwise",
                    }));
                }
                ImageOperation::Resize(width, height) => {
                    self.replace_picture(replacement, false);
                    self.report(messages::size_notice(
                        "Resized to {width} × {height}",
                        width,
                        height,
                    ));
                }
                ImageOperation::Canvas(area) => {
                    self.remember_now();
                    self.image = replacement;
                    self.qr_source_changed();
                    self.selection = self.selection.map(|rect| rect.offset(-area.x, -area.y));
                    if let Some(floating) = &mut self.floating {
                        floating.x = floating.x.saturating_sub(area.x);
                        floating.y = floating.y.saturating_sub(area.y);
                        floating.lifted = floating
                            .lifted
                            .map(|lifted| lifted.offset(-area.x, -area.y));
                    }
                    if !self.view.follows() {
                        let placed = self.placed();
                        let zoom = placed.scale().0;
                        self.view.pan_by(
                            &placed,
                            f64::from(area.x) * zoom,
                            f64::from(area.y) * zoom,
                        );
                    }
                    self.touched();
                    self.after_picture_changed();
                    self.report(messages::size_notice(
                        "Canvas is now {width} × {height}",
                        self.image.width(),
                        self.image.height(),
                    ));
                }
                ImageOperation::Floating { from, area, .. } => {
                    let scale = self
                        .floating_scale
                        .take()
                        .filter(|scale| scale.id == job.id);
                    if let Some(floating) = &mut self.floating {
                        floating.image = replacement;
                        if !scale.as_ref().is_some_and(|scale| scale.moved) {
                            floating.x = area.x;
                            floating.y = area.y;
                        }
                        if (area.width, area.height) != (from.width, from.height) {
                            self.qr_source_changed();
                            self.shape = None;
                        }
                        self.touched();
                    }
                    if let Some(scale) = scale {
                        for action in scale.after {
                            match action {
                                // Each action queued after it lands the
                                // piece again first, so a refusal here
                                // stops them one by one.
                                AfterScale::Land => {
                                    let _ = self.settle_floating();
                                }
                                AfterScale::Save(pending) => self.resume_save(pending),
                                AfterScale::Export(path, quality) => {
                                    self.continue_jpeg_export(path, quality)
                                }
                                AfterScale::Rotate(clockwise) => self.rotate_picture(clockwise),
                                AfterScale::Paste(picture) => self.place_pasted(picture),
                                AfterScale::Copy(clear) => self.copy(clear),
                                AfterScale::Flip(flip) => self.flip(flip),
                                AfterScale::Gesture(gesture) => self.replay_gesture(gesture),
                            }
                        }
                    }
                }
            }
            if let Some(mut whole) = whole {
                if whole.follow_turns != 0 {
                    let turns = whole.follow_turns;
                    whole.follow_turns = 0;
                    self.whole_transform = Some(whole);
                    self.queue_image_work(self.image.clone(), ImageOperation::Rotate(turns));
                    continue;
                }
                if let Some((path, quality)) = whole.export {
                    self.continue_jpeg_export(path, quality);
                }
                if let Some(pending) = whole.save {
                    self.resume_save(pending);
                }
                match whole.leave {
                    Some(AfterTransform::Command(command)) => self.run(command),
                    Some(AfterTransform::Close) => self.request_close(),
                    Some(AfterTransform::Open(path)) => self.open_path(&path),
                    None => {}
                }
            }
            self.redraw = true;
        }
    }

    fn scale_fields(&mut self, percent: i32) {
        let (width, height) = (self.image.width(), self.image.height());
        let scaled = |value: i32| {
            ((i64::from(value) * i64::from(percent) + 50) / 100)
                .clamp(1, i64::from(image::MAX_DIMENSION)) as i32
        };
        if let Some(dialog) = &mut self.dialog {
            dialog.fields[0].set_value(f64::from(scaled(width)));
            dialog.fields[1].set_value(f64::from(scaled(height)));
        }
    }

    fn size_places(&self, index: usize) -> Option<number_field::Layout> {
        let dialog = self.dialog.as_ref()?;
        let number = dialog.fields.get(index)?;
        let entry = self
            .layout()
            .dialog(dialog, &self.text)
            .field_entry(index)?;
        Some(crate::view::size_layout(entry, number, &self.text))
    }

    fn size_mut(&mut self, index: usize) -> Option<&mut NumberField> {
        self.dialog.as_mut()?.fields.get_mut(index)
    }

    fn focused_size(&mut self) -> Option<&mut NumberField> {
        let dialog = self.dialog.as_mut()?;
        dialog.fields.get_mut(dialog.focus)
    }

    fn document_pointer_moved(&mut self, x: f64, y: f64) {
        let at = Some((
            seeddesk_app_drawing::geom::whole_pixel(x),
            seeddesk_app_drawing::geom::whole_pixel(y),
        ));
        self.redraw |= self.document.pointer_moved(at).unwrap_or(false);
    }

    /// Whether File Explorer is asking which file for this window, which
    /// waits for its answer meanwhile.
    #[must_use]
    pub fn choosing(&self) -> bool {
        self.document.asking()
    }

    /// One key press, while the document's question stands, or File Explorer
    /// asks which file: Paint is not listening for its own shortcuts while it
    /// is waiting for an answer.
    fn document_key(&mut self, press: &KeyPress) {
        let (key, typed) = press.typing();
        if let Some(step) = self.document.key(key, press.modifiers, typed) {
            self.carry_out(step);
        }
    }

    fn confirm_dialog(&mut self) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let Panel::Resize = dialog.panel;
        match (dialog.number(0), dialog.number(1)) {
            (Some(width), Some(height)) => self.resize_to(width, height),
            _ => {
                self.report_trouble(messages::plain(
                    "A picture needs a width and a height, both above zero.",
                ));
                self.dialog = Some(dialog);
            }
        }
        self.redraw = true;
    }

    fn follow_proportions(&mut self, edited: usize) {
        let (width, height) = (self.image.width(), self.image.height());
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let Panel::Resize = dialog.panel;
        if !dialog.keep || width <= 0 || height <= 0 {
            return;
        }
        let Some(typed) = dialog.number(edited) else {
            return;
        };
        let other = if edited == 0 {
            (i64::from(typed) * i64::from(height) + i64::from(width) / 2) / i64::from(width)
        } else {
            (i64::from(typed) * i64::from(width) + i64::from(height) / 2) / i64::from(height)
        };
        let other = other.clamp(1, i64::from(image::MAX_DIMENSION)) as i32;
        // Written over the other size only where it says something else, so
        // its own caret and selection stay where they are otherwise.
        if let Some(number) = dialog.fields.get_mut(1 - edited) {
            number.set_value(f64::from(other));
        }
    }

    /// Handles a key press after the shared field input (via `FieldHost`) has had first refusal on
    /// it.
    pub fn key(&mut self, press: &KeyPress) {
        if self.document.standing() {
            self.document_key(press);
            return;
        }
        if let Some(entry) = self.window_commands().matching_press(press) {
            if entry.enabled {
                self.run_window_command(entry.action);
            }
            return;
        }
        if self.dialog.is_some() {
            self.dialog_key(press);
            return;
        }
        if let Some(key @ (Key::Left | Key::Right | Key::Up | Key::Down)) = press.named {
            self.nudge(key, press.modifiers.shift);
        }
    }

    fn nudge(&mut self, key: Key, shift: bool) {
        if self.selection.is_some() || self.floating.is_some() {
            self.qr_source_changed();
        }
        let step = if shift { 10 } else { 1 };
        let (dx, dy) = match key {
            Key::Left => (-step, 0),
            Key::Right => (step, 0),
            Key::Up => (0, -step),
            _ => (0, step),
        };
        if let Some(floating) = &mut self.floating {
            floating.x += dx;
            floating.y += dy;
            self.touched();
        } else if let Some(selection) = &mut self.selection {
            *selection = selection.offset(dx, dy).intersect(self.image.bounds());
        } else {
            let placed = self.placed();
            self.view
                .pan_by(&placed, -f64::from(dx) * 16.0, -f64::from(dy) * 16.0);
        }
        self.redraw = true;
    }

    fn swap_colours(&mut self) {
        self.close_picker();
        std::mem::swap(&mut self.settings.colour, &mut self.secondary);
        self.draft_changed();
        self.redraw_lettering();
        self.report(messages::plain("Swapped the two colours (W)"));
        self.redraw = true;
    }

    fn step_size(&mut self, direction: i32) {
        let current = SIZES
            .iter()
            .position(|size| *size == self.settings.size)
            .unwrap_or(0);
        let next = (current as i32 + direction).clamp(0, SIZES.len() as i32 - 1) as usize;
        let changed = self.settings.size != SIZES[next];
        self.settings.size = SIZES[next];
        if changed {
            self.draft_changed();
        }
        self.reveal_column(Target::Size(self.settings.size));
        self.report(messages::notice(
            "Drawing {size} pixels wide",
            &[("size", &regional::integer(self.settings.size))],
        ));
        self.redraw = true;
    }

    /// Handles panel keys after shared field input consumes typing/editing keys, leaving only
    /// confirm, cancel, or navigation keys.
    fn dialog_key(&mut self, press: &KeyPress) {
        let focus = self.dialog.as_ref().map_or(0, |dialog| dialog.focus);
        match press.named {
            Some(key @ (Key::Up | Key::Down | Key::PageUp | Key::PageDown)) => {
                if self
                    .focused_size()
                    .and_then(|number| number.key(key))
                    .is_none()
                {
                    return;
                }
                self.follow_proportions(focus);
            }
            Some(Key::Tab) => {
                if let Some(number) = self.focused_size() {
                    number.commit();
                }
                self.follow_proportions(focus);
                if let Some(dialog) = &mut self.dialog {
                    let count = dialog.fields.len();
                    dialog.focus = (dialog.focus + 1) % count.max(1);
                    if let Some(number) = dialog.fields.get_mut(dialog.focus) {
                        number.field_mut().select_all();
                    }
                }
            }
            _ => return,
        }
        self.redraw = true;
    }
}

/// Adapts the window for `seeddesk_app_widgets::field_input`, supplying active field focus/geometry
/// plus Paint's pixel-size filtering and proportional-resize coupling.
pub(crate) struct FieldHost<'a> {
    pub app: &'a mut App,
    pub text: &'a crate::text::Text,
}

impl FieldHost<'_> {
    fn blocked(&self) -> bool {
        self.app.document.standing() || self.app.qr_open()
    }
}

impl Host for FieldHost<'_> {
    fn text_field(&self) -> Option<View<'_>> {
        // Modal prompts (document question or File Explorer) have no text field and block
        // background fields from receiving input.
        if self.blocked() {
            return None;
        }
        if let Some((picking, places)) = self.app.picking.as_ref().and_then(|picking| {
            let places = self.app.layout().picker(picking.choosing)?;
            Some((picking, places))
        }) {
            return Some(View {
                field: &picking.digits,
                text: self.text,
                area: places.digits_text,
                size: theme::text_size(),
            });
        }
        if let Some(view) = self.app.lettering_view() {
            return Some(view);
        }
        let dialog = self.app.dialog.as_ref()?;
        let number = dialog.fields.get(dialog.focus)?;
        let entry = self
            .app
            .layout()
            .dialog(dialog, &self.app.text)
            .field_entry(dialog.focus)?;
        Some(View {
            field: number.field(),
            text: self.text,
            area: crate::view::size_layout(entry, number, self.text).content,
            size: crate::view::size_style().field.size,
        })
    }

    fn text_field_mut(&mut self) -> Option<&mut Field> {
        // Each answer is asked for only once it is known to be the one, so no
        // borrow handed out on one path is still held on the next.
        if self.blocked() {
            return None;
        }
        if self.app.picking.is_some() {
            return self.app.picking.as_mut().map(|picking| &mut picking.digits);
        }
        if self.app.lettering.is_some() {
            return self
                .app
                .lettering
                .as_mut()
                .map(|lettering| &mut lettering.field);
        }
        self.app.focused_size().map(NumberField::field_mut)
    }

    fn insert_field_text(&mut self, text: &str) -> bool {
        if self.blocked() {
            return false;
        }
        let kept: String = if self.app.picking.is_some() {
            text.chars()
                .filter(|letter| letter.is_ascii_hexdigit() || *letter == '#')
                .collect()
        } else if self.app.lettering.is_some() {
            // Words are lettered as one line, so a pasted line break or tab
            // is left out rather than drawn as the box a face has for it.
            text.chars().filter(|letter| !letter.is_control()).collect()
        } else if let Some(number) = self.app.focused_size() {
            return number.insert(text);
        } else {
            text.to_owned()
        };
        self.text_field_mut()
            .is_some_and(|field| field.insert(&kept))
    }

    fn paste_field_text(&mut self, text: &str) -> bool {
        if self.app.picking.is_some() {
            if parse_rgb(text).is_err() {
                self.app.report_invalid_hex();
                return false;
            }
            return self
                .text_field_mut()
                .is_some_and(|field| field.insert(text));
        }
        self.insert_field_text(text)
    }

    fn text_field_changed(&mut self) {
        if self.blocked() {
        } else if self.app.picking.is_some() {
            self.app.picker_digits_changed();
        } else if self.app.lettering.is_some() {
            self.app.redraw_lettering();
            self.app.draft_changed();
        } else if let Some(edited) = self.app.dialog.as_ref().map(|dialog| dialog.focus) {
            self.app.follow_proportions(edited);
        }
        self.app.redraw = true;
    }

    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.blocked() {
            return false;
        }
        if let Some(picking) = &self.app.picking {
            return self
                .app
                .layout()
                .picker(picking.choosing)
                .is_some_and(|places| places.digits.holds(x, y));
        }
        if let Some(view) = self.app.lettering_view() {
            return view.area.holds(x, y);
        }
        let Some(places) = self
            .app
            .dialog
            .as_ref()
            .map(|dialog| self.app.layout().dialog(dialog, &self.app.text))
        else {
            return false;
        };
        let Some((index, _, entry)) = places
            .fields
            .into_iter()
            .find(|(_, _, entry)| entry.holds(x, y))
        else {
            return false;
        };
        // The arrows at the end of a size are the window's, which steps the
        // size with them; only a press on its line is the field input's.
        let on_line = self
            .app
            .dialog
            .as_ref()
            .and_then(|dialog| dialog.fields.get(index))
            .is_some_and(|number| {
                crate::view::size_layout(entry, number, self.text).hit(x, y)
                    == Some(number_field::Part::Text)
            });
        let Some(dialog) = self.app.dialog.as_mut().filter(|_| on_line) else {
            return false;
        };
        let left = dialog.focus;
        if index != left {
            dialog.focus = index;
            if let Some(number) = dialog.fields.get_mut(left) {
                number.commit();
            }
            self.app.follow_proportions(left);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        at, chose_file as chose, finish_scripted_save, hold_work, moved, named,
        offered_clipboard_image as offered, plain_floating, plain_recovery_copy, publish_external,
        started_app, AppearanceGuard, HeldWork, BLUE, RED,
    };
    use seeddesk_app_services::file_question;
    use seeddesk_app_storage::test_support::Directory;
    use seeddesk_app_widgets::field_input::Input;
    use seeddesk_app_window::shell::{CursorShape, BTN_MIDDLE};
    use seeddesk_ui::TextFieldModifiers;

    const TIP_DELAY_MS: u64 = tooltip::DELAY.as_millis() as u64;

    #[track_caller]
    pub(super) fn app() -> App {
        let mut app = started_app();
        app.save_script = Some(app.document.script_saves_for_test());
        app.region_work.executor = Box::new(|job| {
            let (send, receive) = std::sync::mpsc::channel();
            send.send(work_region(job)).unwrap();
            receive
        });
        app.image_work.executor = Box::new(|job| {
            let (send, receive) = std::sync::mpsc::channel();
            send.send(work_image(job)).unwrap();
            receive
        });
        app.reads.executor =
            Box::new(|job| seeddesk_app_storage::saved::ReadTask::ready(Ok(read_picture(job))));
        app
    }

    #[test]
    fn a_delayed_save_keeps_new_edits_and_cannot_close_the_later_picture() {
        let scratch = Directory::new("paint-delayed-save");
        let path = scratch.path.join("kept.png");
        let mut app = app();
        let script = app.save_script.take().unwrap();
        app.document.opened(&path);
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        let first = app.image.clone();
        app.run(Command::Save);
        let resolve = script.take_resolution().unwrap();
        resolve.finish(Ok(path.clone()));
        app.tick(0);
        let write = script.take_write().unwrap();
        app.settings.colour = BLUE;
        click(&mut app, 80, 80);
        let latest = app.image.clone();
        app.request_close();
        app.key(&named(Key::Enter));
        assert!(
            script.take_write().is_none(),
            "one destination has one writer"
        );
        write.finish();
        app.tick(0);
        assert!(app.document.unsaved());
        assert!(!app.effects.contains(&Effect::Exit));
        assert_eq!(formats::read(&path).unwrap(), first);
        if let Some(resolve) = script.take_resolution() {
            resolve.finish(Ok(path.clone()));
            app.tick(0);
        }
        let write = script.take_write().unwrap();
        write.finish();
        app.tick(0);
        assert_eq!(formats::read(&path).unwrap(), latest);
        assert_eq!(app.effects, [Effect::Exit]);
        assert!(!app.document.unsaved());
    }
    #[test]
    fn a_later_save_from_another_window_stays_and_this_picture_stays_unsaved() {
        use seeddesk_app_documents::document::save_order::{Owner, Service};
        let scratch = Directory::new("paint-superseded-save");
        let owner = Owner::open(&scratch.path.join("order")).unwrap();
        let path = scratch.path.join("picture.png");
        let mut app = app();
        app.document =
            Flow::new(document_kind()).with_save_order(Service::from_owner(owner.clone()));
        app.save_script = None;
        app.document.opened(&path);
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        // The picture is still being resized when Save is chosen, so its
        // snapshot is written only after the other window has published.
        let held = hold_work(&mut app.image_work);
        app.resize_to(40, 30);
        assert!(!app.save_waiting());
        app.run(Command::Save);
        assert!(!app.document.saving());
        assert!(
            app.save_waiting(),
            "Save shows it is busy behind the resize"
        );
        let newer = Image::new(2, 1, BLUE).unwrap();
        publish_external(&owner, &path, &formats::encode(&newer).unwrap());
        let (job, send) = held.borrow_mut().remove(0);
        send.send(work_image(job)).unwrap();
        app.tick(0);
        for saved in app.document.finish_saves_for_test() {
            app.report_save(saved);
        }
        assert_eq!(formats::read(&path).unwrap(), newer);
        assert!(!app.save_waiting());
        assert!(app.document.unsaved() && app.has_unsaved_work());
        assert!(app.status.is_trouble());
        assert!(
            app.status.text().contains("Another window saved"),
            "{}",
            app.status.text()
        );
        // Saving again is a later save, and replaces the other window's.
        let mine = app.image.clone();
        app.run(Command::Save);
        for saved in app.document.finish_saves_for_test() {
            app.report_save(saved);
        }
        assert_eq!(formats::read(&path).unwrap(), mine);
        assert!(!app.document.unsaved());
        assert!(!app.status.is_trouble());
    }

    #[test]
    fn a_recovery_copy_that_cannot_be_written_is_said_and_not_hidden() {
        let scratch = Directory::new("paint-recovery-trouble");
        // Copies are kept below a file, where no directory can be made.
        let blocked = scratch.path.join("a-file");
        seeddesk_atomic_file::write(&blocked, b"kept").unwrap();
        let mut app = app();
        app.document = Flow::keeping(
            document_kind(),
            document::Recent::unkept(),
            document::Autosave::in_directory(Some(blocked.join("unsaved"))),
        );
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        let drawn = app.image.clone();
        app.keep_copy_if_due(Instant::now() + std::time::Duration::from_secs(60));
        app.document.flush();
        // Something said on the same turn does not hide it.
        app.report("Pasted a picture");
        app.tick(0);
        assert!(app.status.is_trouble(), "{}", app.status.text());
        assert!(!app.status.text().is_empty());
        assert!(app.image == drawn && app.document.unsaved());
        assert_eq!(std::fs::read(&blocked).unwrap(), b"kept");
        let retry = Command::RetryRecovery as u32;
        assert!(app.window_commands().get(retry).is_some_and(|c| c.enabled));
        assert!(app.run_window_command(retry));
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        assert!(!app.enabled(Command::RetryRecovery));
        app.document.flush();
        app.tick(0);
        assert!(app.status.is_trouble(), "{}", app.status.text());
        assert!(app.enabled(Command::RetryRecovery));
        app.document.set_unsaved(false, Instant::now());
        app.run(Command::New);
        assert!(!app.enabled(Command::RetryRecovery));
    }

    #[test]
    fn an_open_reads_what_its_storage_reached_and_a_superseded_one_stops() {
        let scratch = Directory::new("paint-read-reached");
        let reached = scratch.path.join("reached.png");
        let picture = Image::new(3, 2, RED).unwrap();
        seeddesk_atomic_file::write(&reached, formats::encode(&picture).unwrap()).unwrap();
        let chosen = scratch.path.join("chosen.png");
        let mut app = app();
        let job = |app: &mut App, path: &Path| ReadJob {
            path: path.to_owned(),
            receipt: app.document.begin_read(),
        };
        // The bytes come from what was reached; the name stays the chosen one.
        let read = read_picture_at(job(&mut app, &chosen), &reached, || false);
        assert!(read.result.unwrap() == picture);
        assert_eq!(read.path, chosen);
        // A failure names the person's file, never the name admission held.
        let read = read_picture_at(job(&mut app, &chosen), &scratch.path, || false);
        assert!(read.result.unwrap_err().render().contains("chosen.png"));
        // A read the window moved on from reads nothing and asks nothing.
        let gone = scratch.path.join("gone.png");
        let read = read_picture_at(job(&mut app, &gone), &reached, || true);
        assert!(read.result.is_err());
        assert!(!read.missing);
        let read = read_picture_at(job(&mut app, &gone), &gone, || false);
        assert!(
            read.missing,
            "a current failure still says the file is gone"
        );
        // Whether it is missing is asked only of what was reached: a chosen
        // name that now stands for nothing, or for something else, is not
        // looked at.
        let read = read_picture_at(job(&mut app, &gone), &scratch.path, || false);
        assert!(read.result.is_err());
        assert!(!read.missing, "the chosen path was never probed");
        let read = read_picture_at(job(&mut app, &reached), &gone, || false);
        assert!(read.missing, "only the reached name decides");
        // Moving on while the picture is being read stops it there.
        let asked = std::cell::Cell::new(0);
        let read = read_picture_at(job(&mut app, &chosen), &reached, || {
            asked.set(asked.get() + 1);
            asked.get() > 1
        });
        assert!(read.result.is_err());
        assert!(!read.missing);
        assert!(asked.get() >= 2, "the read itself asked again");
    }

    fn following(scratch: &Directory, first: &Image) -> (App, PathBuf, u64) {
        let path = scratch.path.join("shared.png");
        seeddesk_atomic_file::write(&path, formats::encode(first).unwrap()).unwrap();
        let mut app = app();
        app.image = first.clone();
        app.document.opened(&path);
        app.tick(0);
        let (followed, generation) = app.take_follow_request().unwrap();
        assert_eq!(followed.as_deref(), Some(path.as_path()));
        (app, path, generation)
    }

    #[test]
    fn a_clean_window_shows_what_another_program_saved_and_keeps_its_view() {
        use crate::follow::Heard;
        let scratch = Directory::new("paint-refresh");
        let first = Image::new(6, 4, RED).unwrap();
        let (mut app, path, generation) = following(&scratch, &first);
        app.image.set(0, 0, BLUE);
        app.image.set(1, 0, BLUE);
        app.image.set(0, 1, BLUE);
        app.choose_tool(Tool::Select);
        app.settings.selecting = Selecting::Shape;
        click(&mut app, 0, 0);
        let mask = app.shape.clone().expect("a shape is chosen");
        let selection = app.selection;
        app.image = first.clone();
        let newer = Image::new(6, 4, BLUE).unwrap();
        seeddesk_atomic_file::write(&path, formats::encode(&newer).unwrap()).unwrap();
        app.file_heard(Heard::Changed {
            generation: generation.wrapping_sub(1),
        });
        assert!(app.image == first, "a file followed before says nothing");
        app.file_heard(Heard::Changed { generation });
        assert!(app.image == newer);
        assert!(!app.document.unsaved());
        assert_eq!(app.selection, selection);
        assert!(Arc::ptr_eq(app.shape.as_ref().unwrap(), &mask));
        // The same pixels again, as a window's own save sounds, change nothing.
        let steps = app.history.undo_steps();
        app.file_heard(Heard::Changed { generation });
        assert_eq!(app.history.undo_steps(), steps);
        app.choose_tool(Tool::Brush);
        app.settings.colour = RED;
        click(&mut app, 2, 2);
        let drawn = app.image.clone();
        seeddesk_atomic_file::write(&path, formats::encode(&first).unwrap()).unwrap();
        app.file_heard(Heard::Changed { generation });
        assert!(app.image == drawn);
        app.file_heard(Heard::Trouble {
            generation,
            reason: "no watches left".into(),
        });
        assert!(app.status.is_trouble());
    }

    #[test]
    fn a_reread_held_while_an_edit_begins_cannot_replace_it() {
        use crate::follow::Heard;
        let scratch = Directory::new("paint-refresh-held");
        let first = Image::new(6, 4, RED).unwrap();
        let (mut app, path, generation) = following(&scratch, &first);
        let held = hold_work(&mut app.refresh_work);
        seeddesk_atomic_file::write(
            &path,
            formats::encode(&Image::new(6, 4, BLUE).unwrap()).unwrap(),
        )
        .unwrap();
        app.file_heard(Heard::Changed { generation });
        app.settings.colour = BLUE;
        click(&mut app, 2, 2);
        let drawn = app.image.clone();
        let (job, send) = held.borrow_mut().remove(0);
        send.send(work_refresh(job)).unwrap();
        app.tick(0);
        assert!(app.image == drawn);
        assert!(app.document.unsaved());
    }

    #[test]
    fn a_clean_save_reads_its_file_first_and_never_writes_older_pixels() {
        let scratch = Directory::new("paint-clean-save");
        let first = Image::new(6, 4, RED).unwrap();
        // Nobody heard of the other window's save yet.
        let (mut app, path, _) = following(&scratch, &first);
        let newer = Image::new(6, 4, BLUE).unwrap();
        seeddesk_atomic_file::write(&path, formats::encode(&newer).unwrap()).unwrap();
        app.run(Command::Save);
        app.tick(0);
        assert!(app.image == newer);
        assert_eq!(formats::read(&path).unwrap(), newer);
        assert!(!app.document.unsaved());
        seeddesk_atomic_file::write(&path, b"not a picture").unwrap();
        app.run(Command::Save);
        app.tick(0);
        assert!(app.status.is_trouble());
        assert_eq!(std::fs::read(&path).unwrap(), b"not a picture");
        std::fs::remove_file(&path).unwrap();
        app.run(Command::Save);
        app.tick(0);
        assert_eq!(formats::read(&path).unwrap(), newer);
        // An edit made while the file is read is what gets saved.
        let held = hold_work(&mut app.refresh_work);
        app.run(Command::Save);
        assert!(app.save_waiting());
        app.settings.colour = RED;
        click(&mut app, 2, 2);
        let drawn = app.image.clone();
        let (job, send) = held.borrow_mut().remove(0);
        send.send(work_refresh(job)).unwrap();
        app.tick(0);
        assert_eq!(formats::read(&path).unwrap(), drawn);
        assert!(!app.save_waiting());
    }

    #[test]
    fn a_failed_save_keeps_the_picture_and_retry_writes_the_latest_snapshot() {
        let scratch = Directory::new("paint-failed-save");
        let path = scratch.path.join("kept.png");
        let mut app = app();
        let script = app.save_script.take().unwrap();
        app.document.opened(&path);
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        app.run(Command::Save);
        let resolve = script.take_resolution().unwrap();
        resolve.finish(Ok(path.clone()));
        app.tick(0);
        script
            .take_write()
            .unwrap()
            .finish_with(Err("storage unavailable".into()));
        app.tick(0);
        assert!(app.document.unsaved());
        assert!(app.status.text().contains("storage unavailable"));
        app.settings.colour = BLUE;
        click(&mut app, 60, 60);
        let latest = app.image.clone();
        app.run(Command::Save);
        finish_scripted_save(&script, &mut app, &path);
        assert_eq!(formats::read(&path).unwrap(), latest);
        assert!(!app.document.unsaved());
    }

    pub(super) fn file_explorer() -> (
        Rc<std::cell::RefCell<Vec<file_question::Question>>>,
        file_question::stand_in::Guard,
    ) {
        let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let kept = Rc::clone(&asked);
        let guard = file_question::stand_in::answering(move |question| {
            kept.borrow_mut().push(question.clone());
            None
        });
        (asked, guard)
    }

    fn answer(app: &mut App, answer: file_question::Answer) {
        assert!(
            file_question::stand_in::answer_waiting(answer),
            "File Explorer was asked"
        );
        app.tick(0);
    }

    #[test]
    fn regional_zoom_notice_keeps_the_picture_and_scale() {
        use seeddesk_app_services::regional::{self, Preferences, Region};
        for (region, shown) in [
            (Region::Germany, "Showing at 1.800%"),
            (Region::UnitedStates, "Showing at 1,800%"),
        ] {
            regional::with_preferences(
                &Preferences {
                    region: Some(region),
                    ..Preferences::default()
                },
                || {
                    let mut app = app();
                    let size = (app.image.width(), app.image.height());
                    app.show_at(15.0);
                    app.run(Command::ZoomIn);
                    assert_eq!(app.status.text(), shown);
                    assert_eq!(app.placement().percent(), 1800);
                    assert_eq!((app.image.width(), app.image.height()), size);
                },
            );
        }
    }

    fn middle(app: &App) -> (f64, f64) {
        let placement = app.placement();
        placement.window_point(
            f64::from(app.image.width()) / 2.0,
            f64::from(app.image.height()) / 2.0,
        )
    }

    fn motion() -> PointerEventKind {
        PointerEventKind::Motion { time: 0 }
    }

    fn button_down(button: u32) -> PointerEventKind {
        PointerEventKind::Press {
            time: 0,
            button,
            serial: 0,
        }
    }

    fn button_up(button: u32) -> PointerEventKind {
        PointerEventKind::Release {
            time: 0,
            button,
            serial: 0,
        }
    }

    fn wheel(across: i32, down: i32) -> PointerEventKind {
        let mut kind = PointerEventKind::Axis {
            time: 0,
            horizontal: Default::default(),
            vertical: Default::default(),
            source: None,
        };
        if let PointerEventKind::Axis {
            horizontal,
            vertical,
            ..
        } = &mut kind
        {
            horizontal.discrete = across;
            vertical.discrete = down;
        }
        kind
    }

    fn fingers(across: f64, down: f64) -> PointerEventKind {
        let mut kind = wheel(0, 0);
        if let PointerEventKind::Axis {
            horizontal,
            vertical,
            ..
        } = &mut kind
        {
            horizontal.absolute = across;
            vertical.absolute = down;
        }
        kind
    }

    fn no_modifiers() -> TextFieldModifiers {
        TextFieldModifiers::default()
    }

    fn with_control() -> TextFieldModifiers {
        TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        }
    }

    fn event_at(app: &mut App, point: (f64, f64), kind: &PointerEventKind) {
        app.pointer_event(point, kind, no_modifiers());
    }

    fn press_at(app: &mut App, point: (f64, f64)) {
        event_at(app, point, &motion());
        event_at(app, point, &button_down(BTN_LEFT));
    }

    fn release_at(app: &mut App, point: (f64, f64)) {
        event_at(app, point, &motion());
        event_at(app, point, &button_up(BTN_LEFT));
    }

    fn click_at(app: &mut App, point: (f64, f64)) {
        press_at(app, point);
        release_at(app, point);
    }

    fn press(app: &mut App, x: i32, y: i32) {
        let point = at(app, x, y);
        press_at(app, point);
    }

    fn release(app: &mut App, x: i32, y: i32) {
        let point = at(app, x, y);
        release_at(app, point);
    }

    fn click(app: &mut App, x: i32, y: i32) {
        press(app, x, y);
        release(app, x, y);
    }

    fn key(letter: char, control: bool) -> KeyPress {
        KeyPress {
            letter: Some(letter),
            text: Some(letter.to_string()),
            modifiers: TextFieldModifiers {
                control,
                ..TextFieldModifiers::default()
            },
            ..KeyPress::default()
        }
    }

    /// Test keyboard routing keys through shared field `Input` before passing unhandled keys to
    /// `App`, matching shell routing.
    struct Keyboard {
        fields: Input,
        text: crate::text::Text,
    }

    impl Keyboard {
        fn new(app: &mut App) -> Self {
            let text = crate::text::Text::new().expect("a font");
            let mut fields = Input::new(seeddesk_app_widgets::field_input::Clipboard::default());
            fields.focus(&mut FieldHost { app, text: &text }, true);
            Self { fields, text }
        }

        fn press(&mut self, app: &mut App, keysym: u32, typed: Option<&str>, control: bool) {
            let modifiers = TextFieldModifiers {
                control,
                ..TextFieldModifiers::default()
            };
            let host = &mut FieldHost {
                app: &mut *app,
                text: &self.text,
            };
            if !self.fields.key(host, keysym, typed, modifiers) {
                app.key(&KeyPress::read(keysym, typed, modifiers));
            }
        }

        fn type_in(&mut self, app: &mut App, words: &str) {
            for typed in words.chars() {
                let typed = typed.to_string();
                let keysym = Key::Character.keysym(Some(&typed));
                self.press(app, keysym, Some(&typed), false);
            }
        }
    }

    const BACKSPACE: u32 = 0xff08;
    const ENTER: u32 = 0xff0d;
    const TAB: u32 = 0xff09;
    const ESCAPE: u32 = 0xff1b;

    #[test]
    fn a_new_window_holds_an_empty_picture_and_says_so() {
        let app = app();
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
        assert_eq!(app.image.pixel(10, 10), image::WHITE);
        assert!(!app.has_unsaved_work() && !app.can_undo() && !app.can_redo());
        assert_eq!(app.window_title(), "Untitled \u{2014} Paint");
        assert_eq!(app.tool, Tool::Brush);
    }

    #[test]
    fn document_confirmation_commands_follow_the_shared_question() {
        use seeddesk_app_documents::commands::DOCUMENT_COMMAND_START;
        let (_, _explorer) = file_explorer();
        let mut app = app();
        click(&mut app, 30, 30);
        let changed = app.image.clone();
        app.request_close();
        let enter = named(Key::Enter);
        let action = app.window_commands().matching_press(&enter).unwrap().action;
        assert_eq!(action, DOCUMENT_COMMAND_START + 2);
        assert_eq!(app.window_commands().get(action).unwrap().name, "Save");
        assert!(app.run_window_command(action));
        assert!(app.choosing(), "File Explorer asks where");
        assert_eq!(app.image, changed);
        assert!(!app.effects.contains(&Effect::Exit));
        answer(&mut app, file_question::Answer::Cancelled);
        assert!(!app.document.standing());
        app.request_close();
        assert!(app.run_window_command(DOCUMENT_COMMAND_START));
        assert!(app.effects.contains(&Effect::Exit));
    }

    #[test]
    fn dragging_with_the_brush_draws_and_one_undo_takes_the_whole_stroke_back() {
        let mut app = app();
        app.settings.colour = RED;
        let before = app.image.clone();
        press(&mut app, 100, 100);
        moved(&mut app, 150, 100);
        release(&mut app, 200, 100);
        assert_ne!(app.image.pixel(150, 100), image::WHITE, "nothing was drawn");
        assert_ne!(
            app.image.pixel(199, 100),
            image::WHITE,
            "the end is missing"
        );
        assert!(app.has_unsaved_work() && app.can_undo());
        assert_eq!(app.window_title(), "\u{2022} Untitled \u{2014} Paint");
        app.run(Command::Undo);
        assert_eq!(app.image, before, "one undo takes back one whole stroke");
        assert!(app.can_redo());
        app.run(Command::Redo);
        assert_ne!(app.image.pixel(150, 100), image::WHITE);
    }

    fn asked(app: &App) -> Option<(String, Vec<String>)> {
        app.document.question().map(|(title, answers)| {
            (
                title.to_owned(),
                answers.into_iter().map(str::to_owned).collect(),
            )
        })
    }

    #[test]
    fn closing_a_changed_picture_asks_whether_to_save_it_first() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        let changed = app.image.clone();

        app.request_close();
        let (title, answers) = asked(&app).expect("Save changes?");
        assert_eq!(title, "Save changes to \u{201c}Untitled\u{201d}?");
        assert_eq!(answers, ["Don't save", "Cancel", "Save"]);
        assert!(!app.effects.contains(&Effect::Exit));
        assert_eq!(app.image, changed, "the close request changed the picture");

        app.key(&named(Key::Escape));
        assert!(asked(&app).is_none());
        assert!(!app.effects.contains(&Effect::Exit));
        assert_eq!(app.image, changed, "keeping the picture lost the edit");

        app.request_close();
        let step = app.document.answer(document::Unsaved::Discard);
        app.carry_out(step);
        assert!(app.effects.contains(&Effect::Exit));
    }

    #[test]
    fn saving_on_the_way_out_writes_the_picture_before_the_window_closes() {
        let scratch = Directory::new("paint");
        let path = scratch.path.join("kept.png");
        let mut app = app();
        app.document.opened(&path);
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        app.request_close();
        app.key(&named(Key::Enter));
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        assert!(formats::decode(&std::fs::read(&path).expect("written")).is_ok());
        assert_eq!(app.effects, [Effect::Exit]);
    }

    #[test]
    fn a_clean_picture_closes_without_a_question() {
        let mut app = app();
        app.request_close();
        assert!(asked(&app).is_none());
        assert_eq!(app.effects, [Effect::Exit]);
    }

    pub(super) fn start_draft(app: &mut App, tool: Tool, marked: bool) {
        app.choose_tool(tool);
        app.settings.colour = RED;
        click(app, 100, 100);
        if marked {
            match tool {
                Tool::Polygon => click(app, 200, 200),
                Tool::Text => Keyboard::new(app).type_in(app, "Keep these words"),
                _ => unreachable!(),
            }
        }
        if tool == Tool::Polygon {
            // The pointer's prospective corner must not become a saved mark.
            moved(app, 300, 100);
        }
        assert!(!app.document.unsaved());
        assert!(!app.can_undo());
    }

    #[test]
    fn closing_finishes_a_polygon_or_text_and_cancel_keeps_one_undoable_mark() {
        for tool in [Tool::Polygon, Tool::Text] {
            let mut app = app();
            let before = app.image.clone();
            start_draft(&mut app, tool, true);
            app.request_close();
            assert!(asked(&app).is_some(), "{tool:?}");
            assert!(!app.effects.contains(&Effect::Exit));
            assert!(app.polygon.is_none() && app.lettering.is_none());
            let finished = app.image.clone();
            assert_ne!(finished, before);
            if tool == Tool::Polygon {
                assert_eq!(app.image.pixel(250, 150), image::WHITE);
                assert_eq!(app.image.pixel(150, 150), RED);
            }
            app.key(&named(Key::Escape));
            assert!(asked(&app).is_none());
            assert_eq!(app.image, finished);
            app.run(Command::Undo);
            assert_eq!(app.image, before);
            assert!(!app.can_undo(), "the draft was one history step");
        }
    }

    #[test]
    fn a_single_corner_or_empty_text_closes_without_a_question_or_history_step() {
        for tool in [Tool::Polygon, Tool::Text] {
            let mut app = app();
            let before = app.image.clone();
            start_draft(&mut app, tool, false);
            app.request_close();
            assert!(asked(&app).is_none(), "{tool:?}");
            assert_eq!(app.effects, [Effect::Exit]);
            assert_eq!(app.image, before);
            assert!(!app.can_undo());
            assert!(app.polygon.is_none() && app.lettering.is_none());
        }
    }

    #[test]
    fn opening_with_a_draft_keeps_the_new_pixels_through_pointer_motion_and_save() {
        let scratch = Directory::new("paint-draft-open");
        let path = scratch.path.join("other.png");
        let other = Image::new(16, 12, BLUE).expect("another picture");
        for tool in [Tool::Polygon, Tool::Text] {
            for marked in [false, true] {
                seeddesk_atomic_file::write(&path, formats::encode(&other).expect("encoded"))
                    .expect("written");
                let mut app = app();
                start_draft(&mut app, tool, marked);
                app.open_path(&path);
                app.tick(0);
                assert_eq!(asked(&app).is_some(), marked, "{tool:?}");
                assert!(app.polygon.is_none() && app.lettering.is_none());
                if marked {
                    let step = app.document.answer(document::Unsaved::Discard);
                    app.carry_out(step);
                }
                assert_eq!(app.document.path(), Some(path.as_path()));
                assert_eq!(app.image, other);
                moved(&mut app, 8, 6);
                assert_eq!(app.image, other, "pointer motion restored the old picture");
                app.run(Command::Save);
                assert!(!app.status.is_trouble(), "{}", app.status.text());
                assert_eq!(
                    formats::decode(&std::fs::read(&path).expect("saved")).unwrap(),
                    other
                );
            }
        }
    }

    #[test]
    fn opening_a_malformed_file_keeps_the_picture_and_a_long_picture_opens() {
        let scratch = Directory::new("paint-file-size");
        let huge = scratch.path.join("broken.png");
        seeddesk_atomic_file::write(&huge, b"not a picture").unwrap();
        let mut app = app();
        let before = app.image.clone();
        app.open_path(&huge);
        app.tick(0);
        assert!(app.status.is_trouble());
        assert_eq!(app.image, before);
        assert_eq!(app.document.path(), None);
        assert!(!app.can_undo() && !app.has_unsaved_work());

        let path = scratch.path.join("picture.png");
        let picture = Image::new(8193, 1, BLUE).expect("a long picture");
        seeddesk_atomic_file::write(&path, formats::encode(&picture).expect("encoded"))
            .expect("written");
        app.open_path(&path);
        app.tick(0);
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        assert_eq!(app.image, picture);
        assert_eq!(app.document.path(), Some(path.as_path()));
    }

    #[test]
    fn a_floating_paste_is_asked_about_before_the_window_closes() {
        let mut app = app();
        app.document.opened(Path::new("/tmp/somewhere.png"));
        let pasted = Image::new(20, 20, BLUE).expect("a picture");
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        assert!(app.floating.is_some());
        app.request_close();
        assert!(asked(&app).is_some());
        assert!(app.floating.is_some(), "the paste is where it was");
    }

    #[test]
    fn starting_over_does_not_replace_a_changed_picture_without_confirmation() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        let changed = app.image.clone();

        app.run(Command::New);
        assert!(asked(&app).is_some());
        assert_eq!(app.image, changed);

        app.key(&named(Key::Escape));
        assert_eq!(app.image, changed, "keeping the picture lost the edit");
        app.run(Command::New);
        let step = app.document.answer(document::Unsaved::Discard);
        app.carry_out(step);
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
        assert_eq!(app.image.pixel(30, 30), image::WHITE);
        assert!(!app.has_unsaved_work());
    }

    #[test]
    fn a_nonregular_open_keeps_the_unsaved_picture_and_document_path() {
        let mut app = app();
        app.image
            .fill(Rect::new(0, 0, 1, 1), RED, image::Paint::Replace)
            .unwrap();
        app.touched();
        let image = app.image.clone();
        let path = app.document.path().map(std::path::Path::to_path_buf);
        assert_eq!(
            app.open_file_now(std::path::Path::new("/dev/zero")),
            document::Step::Nothing
        );
        assert_eq!(app.image, image);
        assert_eq!(app.document.path(), path.as_deref());
        assert!(app.document.unsaved());
    }

    #[test]
    fn opening_another_file_does_not_replace_a_changed_picture_without_confirmation() {
        let scratch = Directory::new("paint");
        let path = scratch.path.join("other.png");
        let other = Image::new(16, 12, BLUE).expect("another picture");
        seeddesk_atomic_file::write(&path, formats::encode(&other).expect("encoded"))
            .expect("written");

        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        let changed = app.image.clone();
        app.open_path(&path);
        app.tick(0);
        assert!(asked(&app).is_some());
        assert_eq!(app.image, changed);

        let step = app.document.answer(document::Unsaved::Discard);
        app.carry_out(step);
        assert_eq!(app.image, other);
        assert_eq!(app.document.path(), Some(path.as_path()));
        assert!(!app.has_unsaved_work());
    }

    #[test]
    fn the_right_button_draws_in_the_second_colour() {
        let mut app = app();
        app.settings.colour = RED;
        app.secondary = BLUE;
        let point = at(&app, 40, 40);
        app.pointer_moved(point.0, point.1);
        app.pointer_pressed(point.0, point.1, true);
        app.pointer_released(point.0, point.1, 0);
        assert_eq!(app.image.pixel(40, 40), BLUE);
    }

    #[test]
    fn a_shape_follows_the_pointer_and_only_the_last_one_is_kept() {
        let mut app = app();
        app.choose_tool(Tool::Rectangle);
        app.settings.colour = RED;
        press(&mut app, 10, 10);
        moved(&mut app, 300, 200);
        assert_ne!(app.image.pixel(300, 100), image::WHITE, "the first shape");
        release(&mut app, 100, 100);
        assert_eq!(
            app.image.pixel(300, 100),
            image::WHITE,
            "the shape it was pulled through is not left behind"
        );
        assert_ne!(app.image.pixel(100, 50), image::WHITE, "and the last is");
    }

    #[test]
    fn choosing_things_beside_the_picture_changes_what_is_drawn() {
        let mut app = app();
        let layout = app.layout();
        let (tool, area) = layout
            .tools
            .iter()
            .find(|(tool, _)| *tool == Tool::Line)
            .expect("the line tool has a button");
        click_at(&mut app, (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0));
        assert_eq!(app.tool, *tool);

        let (size, area) = layout
            .sizes
            .iter()
            .find(|(size, _)| *size == 16)
            .expect("sixteen is one of the sizes");
        click_at(&mut app, (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0));
        assert_eq!(app.settings.size, *size);

        let (index, area) = layout.swatches[5];
        click_at(&mut app, (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0));
        assert_eq!(app.settings.colour, PALETTE[index]);

        click_at(
            &mut app,
            (
                f64::from(layout.filled.x) + 2.0,
                f64::from(layout.filled.y) + 2.0,
            ),
        );
        assert!(app.settings.filled);
    }

    #[test]
    fn the_two_colours_swap_on_the_w_key() {
        let mut app = app();
        app.settings.colour = RED;
        app.secondary = BLUE;
        app.key(&key('w', false));
        assert_eq!((app.settings.colour, app.secondary), (BLUE, RED));
        app.key(&key('w', false));
        assert_eq!((app.settings.colour, app.secondary), (RED, BLUE));
    }

    fn centre_of(area: Rect) -> (f64, f64) {
        (
            f64::from(area.x) + f64::from(area.width) / 2.0,
            f64::from(area.y) + f64::from(area.height) / 2.0,
        )
    }

    #[test]
    fn a_colour_in_use_opens_the_picker_which_picks_any_colour_at_all() {
        let mut app = app();
        app.settings.colour = RED;
        let layout = app.layout();
        click_at(&mut app, centre_of(layout.primary));
        let places = layout
            .picker(Choosing::First)
            .expect("the window holds the picker");
        assert_eq!(
            app.picking().map(|picking| picking.choosing),
            Some(Choosing::First)
        );
        let far = at(&app, 700, 100);
        click_at(&mut app, far);
        assert!(app.picking().is_none(), "a press off the panel closes it");
        app.run(Command::Undo);

        click_at(&mut app, centre_of(layout.primary));
        press_at(
            &mut app,
            (
                f64::from(places.square.centre_x()),
                f64::from(places.square.bottom() - 1),
            ),
        );
        let channels = app.settings.colour.to_be_bytes();
        assert!(
            channels[1..].iter().all(|channel| *channel < 4),
            "{:08x}",
            app.settings.colour
        );
        let past = (
            f64::from(places.square.x) - 40.0,
            f64::from(places.square.y) - 40.0,
        );
        release_at(&mut app, past);
        assert_eq!(app.settings.colour, 0xffff_ffff, "the white corner");
        assert!(app.drag.is_none(), "nothing behind the picker was pressed");
        click_at(
            &mut app,
            (
                f64::from(places.square.right() - 1),
                f64::from(places.square.y),
            ),
        );
        let third = places.strip.y + places.strip.height / 3;
        click_at(
            &mut app,
            (f64::from(places.strip.centre_x()), f64::from(third)),
        );
        let [_, red, green, blue] = app.settings.colour.to_be_bytes();
        assert!(
            green > 240 && red < 20 && blue < 20,
            "{:08x}",
            app.settings.colour
        );
        app.key(&named(Key::Enter));
        assert!(app.picking().is_none());
        assert!(app.settings.colour >> 8 & 0xff > 240);
    }

    #[test]
    fn the_picker_takes_typed_digits_and_escape_puts_the_colour_back() {
        let mut app = app();
        let mut keyboard = Keyboard::new(&mut app);
        app.secondary = BLUE;
        let layout = app.layout();
        click_at(&mut app, centre_of(layout.secondary));
        assert_eq!(
            app.picking().map(|picking| picking.choosing),
            Some(Choosing::Second)
        );
        keyboard.type_in(&mut app, "#3a7");
        assert_eq!(app.secondary, BLUE, "half typed digits change nothing");
        keyboard.type_in(&mut app, "c4z0");
        assert_eq!(app.secondary, 0xff3a_7c40, "and a stray letter is not kept");
        assert_eq!(
            app.picking()
                .map(|picking| picking.digits.text().to_owned()),
            Some("#3a7c40".to_owned())
        );
        keyboard.press(&mut app, ENTER, None, false);
        assert!(app.picking().is_none());
        assert_eq!(app.secondary, 0xff3a_7c40);
        // Escape puts back what was there before the picker opened.
        click_at(&mut app, centre_of(layout.secondary));
        keyboard.type_in(&mut app, "ffffff");
        assert_eq!(app.secondary, 0xffff_ffff);
        keyboard.press(&mut app, 0xff1b, None, false);
        assert!(app.picking().is_none());
        assert_eq!(app.secondary, 0xff3a_7c40);
        click_at(&mut app, centre_of(layout.secondary));
        keyboard.press(&mut app, BACKSPACE, None, false);
        keyboard.press(&mut app, ENTER, None, false);
        assert!(app.picking().is_some());
        assert!(app.status.is_trouble());
        click_at(&mut app, centre_of(layout.secondary));
        assert!(app.picking().is_none());
    }

    #[test]
    fn a_polygon_is_clicked_corner_by_corner_and_closes_on_its_first() {
        let mut app = app();
        app.choose_tool(Tool::Polygon);
        app.settings.colour = RED;
        app.settings.filled = true;
        click(&mut app, 100, 300);
        click(&mut app, 200, 100);
        assert_eq!(
            app.polygon.as_ref().map(|draft| draft.corners.len()),
            Some(2)
        );
        moved(&mut app, 300, 300);
        assert_eq!(app.image.pixel(200, 250), RED, "the triangle is shown");
        click(&mut app, 300, 300);
        assert!(!app.can_undo(), "nothing is kept until it is closed");
        // A click near the first corner closes it there rather than adding a
        // fourth beside it.
        click(&mut app, 98, 303);
        assert!(app.polygon.is_none());
        assert_eq!(app.image.pixel(200, 250), RED, "filled inside");
        assert_eq!(app.image.pixel(120, 120), image::WHITE, "and nowhere else");
        assert_eq!(
            app.image.pixel(98, 303),
            image::WHITE,
            "nor where it closed"
        );
        assert!(app.has_unsaved_work());
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(200, 250), image::WHITE);
        assert!(!app.can_undo());
    }

    #[test]
    fn a_filled_polygon_is_closed_however_it_is_ended() {
        let corners = [(50, 50), (250, 60), (150, 220)];
        let inside = (150, 100);
        let close: [&dyn Fn(&mut App); 3] = [
            &|app| app.key(&named(Key::Enter)),
            &|app| click(app, 150, 220),
            &|app| {
                let point = at(app, 300, 300);
                app.pointer_pressed(point.0, point.1, true);
                app.pointer_released(point.0, point.1, 0);
            },
        ];
        for close in close {
            let mut app = app();
            app.choose_tool(Tool::Polygon);
            app.settings.filled = true;
            for (x, y) in corners {
                click(&mut app, x, y);
            }
            close(&mut app);
            assert!(app.polygon.is_none());
            assert_eq!(app.image.pixel(inside.0, inside.1), app.settings.colour);
            assert_eq!(app.image.pixel(300, 300), image::WHITE);
        }
    }

    #[test]
    fn an_outline_ended_where_it_stands_is_left_open_unless_closed_on_its_first_corner() {
        let corners = [(50, 50), (250, 50), (250, 250)];
        let closing_side = (150, 150);
        let ends: [&dyn Fn(&mut App); 3] = [
            &|app| app.key(&named(Key::Enter)),
            &|app| click(app, 250, 250),
            &|app| {
                let point = at(app, 400, 400);
                app.pointer_pressed(point.0, point.1, true);
                app.pointer_released(point.0, point.1, 0);
            },
        ];
        for end in ends {
            let mut app = app();
            app.choose_tool(Tool::Polygon);
            app.settings.size = 4;
            for (x, y) in corners {
                click(&mut app, x, y);
            }
            end(&mut app);
            assert!(app.polygon.is_none());
            assert_ne!(app.image.pixel(150, 50), image::WHITE, "the first side");
            assert_ne!(app.image.pixel(250, 150), image::WHITE, "and the second");
            assert_eq!(
                app.image.pixel(closing_side.0, closing_side.1),
                image::WHITE,
                "but no side back to the first"
            );
            assert!(app.status.text().contains("line"), "{}", app.status.text());
        }
        let mut drawing = app();
        drawing.choose_tool(Tool::Polygon);
        drawing.settings.size = 4;
        for (x, y) in corners {
            click(&mut drawing, x, y);
        }
        moved(&mut drawing, 51, 49);
        assert_ne!(
            drawing.image.pixel(closing_side.0, closing_side.1),
            image::WHITE,
            "the closing side is shown"
        );
        moved(&mut drawing, 300, 300);
        assert_eq!(
            drawing.image.pixel(closing_side.0, closing_side.1),
            image::WHITE,
            "and taken away again"
        );
        click(&mut drawing, 51, 49);
        assert!(drawing.polygon.is_none());
        assert_ne!(
            drawing.image.pixel(closing_side.0, closing_side.1),
            image::WHITE
        );
        assert!(
            drawing.status.text().contains("polygon"),
            "{}",
            drawing.status.text()
        );
        let mut curving = app();
        curving.choose_tool(Tool::Curve);
        curving.settings.size = 4;
        for (x, y) in corners {
            click(&mut curving, x, y);
        }
        curving.key(&named(Key::Enter));
        assert!(
            curving.status.text().contains("open curve"),
            "{}",
            curving.status.text()
        );
        assert_ne!(curving.image.pixel(250, 250), image::WHITE);
        assert_eq!(
            curving.image.pixel(closing_side.0, closing_side.1),
            image::WHITE
        );
        curving.run(Command::Undo);
        assert_eq!(curving.image.pixel(250, 250), image::WHITE);
    }

    #[test]
    fn escape_takes_a_polygon_back_and_backspace_its_last_corner() {
        let mut app = app();
        app.choose_tool(Tool::Polygon);
        app.settings.size = 4;
        click(&mut app, 50, 50);
        click(&mut app, 250, 50);
        click(&mut app, 250, 250);
        app.key(&named(Key::Backspace));
        assert_eq!(
            app.polygon.as_ref().map(|draft| draft.corners.len()),
            Some(2)
        );
        app.key(&named(Key::Escape));
        assert!(app.polygon.is_none());
        assert!(
            (0..app.image.height())
                .all(|y| (0..app.image.width()).all(|x| app.image.pixel(x, y) == image::WHITE)),
            "the picture is as it was"
        );
        // Undo does the same while the corners are being clicked, rather than
        // taking back whatever came before the polygon.
        click(&mut app, 50, 50);
        click(&mut app, 250, 50);
        assert!(app.enabled(Command::Undo));
        app.run(Command::Undo);
        assert!(app.polygon.is_none());
        assert_eq!(app.image.pixel(150, 50), image::WHITE);
        // Choosing another tool finishes a polygon that has corners enough to
        // draw, and an outline stays hollow.
        click(&mut app, 50, 50);
        click(&mut app, 250, 50);
        click(&mut app, 150, 250);
        app.choose_tool(Tool::Brush);
        assert!(app.polygon.is_none());
        assert_ne!(app.image.pixel(150, 50), image::WHITE, "a side is drawn");
        assert_eq!(app.image.pixel(150, 100), image::WHITE, "and it is hollow");
    }

    #[test]
    fn a_gradient_runs_from_the_first_colour_to_the_second_across_one_area() {
        let mut app = app();
        app.image
            .fill(
                Rect::new(400, 0, 4, 600),
                0xff00_0000,
                image::Paint::Replace,
            )
            .unwrap();
        app.settings.colour = RED;
        app.secondary = BLUE;
        app.settings.tolerance = 0;
        app.choose_tool(Tool::Gradient);
        press(&mut app, 0, 300);
        moved(&mut app, 200, 300);
        release(&mut app, 399, 300);
        assert_eq!(
            app.image.pixel(0, 100),
            RED,
            "the first colour where it began"
        );
        assert_eq!(app.image.pixel(399, 500), BLUE, "the second where it ended");
        let [_, red, _, blue] = app.image.pixel(200, 10).to_be_bytes();
        assert!(
            (100..=155).contains(&red) && (100..=155).contains(&blue),
            "half way along is half of each: {:08x}",
            app.image.pixel(200, 10)
        );
        assert_eq!(
            app.image.pixel(200, 10),
            app.image.pixel(200, 590),
            "and the same all the way across"
        );
        assert_eq!(app.image.pixel(402, 300), 0xff00_0000, "the wall is kept");
        assert_eq!(app.image.pixel(500, 300), image::WHITE, "and the far side");
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(0, 100), image::WHITE);
    }

    #[test]
    fn a_curve_is_clicked_like_a_polygon_and_drawn_round_its_points() {
        let mut app = app();
        app.choose_tool(Tool::Curve);
        app.settings.filled = true;
        app.settings.colour = BLUE;
        for (x, y) in [(100, 100), (300, 100), (300, 300), (100, 300)] {
            click(&mut app, x, y);
        }
        app.key(&named(Key::Enter));
        assert!(app.polygon.is_none());
        assert_eq!(app.image.pixel(200, 200), BLUE);
        assert_eq!(app.image.pixel(200, 95), BLUE, "it bulges past the side");
        assert_eq!(app.image.pixel(310, 310), image::WHITE);
        assert!(app.status.text().contains("curve"), "{}", app.status.text());
        // Changing tool in the middle finishes the shape that was being
        // clicked, as the tool it was begun with.
        app.choose_tool(Tool::Curve);
        click(&mut app, 500, 100);
        click(&mut app, 600, 100);
        click(&mut app, 550, 200);
        app.choose_tool(Tool::Polygon);
        assert!(app.polygon.is_none(), "another tool finishes it");
        assert_ne!(app.image.pixel(550, 130), image::WHITE);
    }

    #[test]
    fn a_colour_mixed_or_picked_is_kept_beside_the_palette() {
        let mut app = app();
        let mut keyboard = Keyboard::new(&mut app);
        let layout = app.layout();
        assert!(app.recent.is_empty());
        click_at(&mut app, centre_of(layout.primary));
        keyboard.type_in(&mut app, "#3a7c40");
        keyboard.press(&mut app, ENTER, None, false);
        assert_eq!(app.recent, vec![0xff3a_7c40]);
        app.image
            .fill(Rect::new(0, 0, 20, 20), 0xff12_3456, image::Paint::Replace)
            .unwrap();
        app.image
            .fill(Rect::new(20, 0, 20, 20), RED, image::Paint::Replace)
            .unwrap();
        app.choose_tool(Tool::Picker);
        click(&mut app, 5, 5);
        click(&mut app, 25, 5);
        assert_eq!(app.recent, vec![0xff3a_7c40, 0xff12_3456]);
        let (index, area) = layout.recent[0];
        click_at(&mut app, centre_of(area));
        assert_eq!(app.settings.colour, app.recent[index]);
        let point = centre_of(layout.recent[1].1);
        app.pointer_moved(point.0, point.1);
        app.pointer_pressed(point.0, point.1, true);
        app.pointer_released(point.0, point.1, 0);
        assert_eq!(app.secondary, 0xff12_3456);
        // Recent colours stay in-place without reordering on duplicate adds; once full, new colours
        // evict the oldest entry.
        for value in 0..6_u32 {
            app.keep_recent(0xff00_0100 + value);
        }
        assert_eq!(app.recent[0], 0xff3a_7c40, "the first is where it was");
        app.keep_recent(0xff12_3456);
        assert_eq!(app.recent.len(), RECENT_COLOURS);
        assert_eq!(app.recent[1], 0xff12_3456);
        app.keep_recent(0xff00_0200);
        assert_eq!(app.recent[0], 0xff00_0200, "the oldest place is taken");
        assert_eq!(app.recent[1], 0xff12_3456, "and nothing else moves");
        app.keep_recent(0xff00_0201);
        assert_eq!(app.recent[1], 0xff00_0201);
        assert_eq!(app.recent.len(), RECENT_COLOURS);
        let mut fresh = self::app();
        let before = fresh.settings.colour;
        click_at(&mut fresh, centre_of(layout.recent[3].1));
        assert_eq!(fresh.settings.colour, before);
    }

    #[test]
    fn the_opacity_chosen_beside_the_tools_is_what_every_tool_lays_down() {
        let mut app = app();
        let layout = app.layout();
        let (opacity, area) = *layout
            .opacities
            .iter()
            .find(|(opacity, _)| *opacity == 25)
            .expect("a quarter is offered");
        click_at(&mut app, centre_of(area));
        assert_eq!(app.settings.opacity, opacity);
        app.settings.colour = BLUE;
        app.choose_tool(Tool::Rectangle);
        app.settings.filled = true;
        press(&mut app, 10, 10);
        release(&mut app, 50, 50);
        let [alpha, red, _, blue] = app.image.pixel(30, 30).to_be_bytes();
        assert_eq!(alpha, 255, "the picture stays solid");
        assert!(
            (180..=200).contains(&red) && blue == 255,
            "a quarter of blue on white"
        );
        app.secondary = RED;
        app.choose_tool(Tool::Gradient);
        press(&mut app, 100, 300);
        release(&mut app, 700, 300);
        let [_, red, green, blue] = app.image.pixel(100, 300).to_be_bytes();
        assert!(
            green > 180 && blue == 255 && red > 180,
            "{red} {green} {blue}"
        );
        app.run(Command::Undo);
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(30, 30), image::WHITE);
    }

    #[test]
    fn a_star_is_dragged_out_with_the_points_chosen_beside_the_tools() {
        let mut app = app();
        assert!(app.layout().star_points.is_empty());
        let star = app
            .layout()
            .area_of(Target::Tool(Tool::Star))
            .expect("a star button");
        click_at(&mut app, centre_of(star));
        assert_eq!(app.tool, Tool::Star);
        let (points, area) = *app
            .layout()
            .star_points
            .iter()
            .find(|(points, _)| *points == 4)
            .expect("a sparkle is offered");
        click_at(&mut app, centre_of(area));
        assert_eq!(app.settings.star_points, points);
        assert!(
            app.status.text().contains("4 points"),
            "{}",
            app.status.text()
        );
        app.settings.colour = BLUE;
        app.settings.filled = true;
        press(&mut app, 100, 100);
        moved(&mut app, 150, 150);
        release(&mut app, 199, 199);
        assert_eq!(app.image.pixel(150, 150), BLUE);
        for (x, y) in [(150, 104), (195, 150), (150, 195), (104, 150)] {
            assert_eq!(app.image.pixel(x, y), BLUE, "the arm at {x},{y}");
        }
        for (x, y) in [(110, 110), (190, 110), (190, 190), (110, 190)] {
            assert_eq!(app.image.pixel(x, y), image::WHITE, "the corner at {x},{y}");
        }
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(150, 150), image::WHITE);
    }

    #[test]
    fn a_spray_scatters_as_thickly_as_the_amount_chosen_beside_the_tools() {
        let mut app = app();
        assert!(app.layout().spray_amounts.is_empty());
        let spray = app
            .layout()
            .area_of(Target::Tool(Tool::Spray))
            .expect("a spray button");
        click_at(&mut app, centre_of(spray));
        assert_eq!(app.tool, Tool::Spray);
        assert_eq!(
            app.layout().spray_amounts.len(),
            crate::tool::SPRAY_AMOUNTS.len()
        );
        let (amount, area) = *app
            .layout()
            .spray_amounts
            .iter()
            .find(|(amount, _)| spray_amount_name(*amount) == "Few")
            .expect("a few dots are offered");
        click_at(&mut app, centre_of(area));
        assert_eq!(app.settings.spray_amount, amount);
        assert!(
            app.status.text().contains("few dots"),
            "{}",
            app.status.text()
        );
        let inked = |app: &App| {
            let (width, height) = (app.image.width(), app.image.height());
            (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .filter(|(x, y)| app.image.pixel(*x, *y) != image::WHITE)
                .count()
        };
        app.settings.colour = BLUE;
        app.settings.size = 32;
        press(&mut app, 20, 100);
        moved(&mut app, 100, 100);
        release(&mut app, 180, 100);
        assert!(inked(&app) > 0, "the sweep left nothing");
        app.run(Command::Undo);
        assert_eq!(inked(&app), 0);
    }

    #[test]
    fn the_brush_strokes_with_the_edge_chosen_beside_the_tools() {
        let mut app = app();
        for tool in Tool::ALL {
            app.choose_tool(tool);
            assert_eq!(
                app.layout().edges.is_empty(),
                !tool.reads_edge(),
                "{tool:?}"
            );
        }
        app.choose_tool(Tool::Brush);
        let (edge, area) = *app
            .layout()
            .edges
            .iter()
            .find(|(edge, _)| *edge == Edge::Hazy)
            .expect("a hazy edge is offered");
        click_at(&mut app, centre_of(area));
        assert_eq!(app.settings.edge, edge);
        assert!(
            app.status.text().contains("hazy edges"),
            "{}",
            app.status.text()
        );
        app.settings.colour = BLUE;
        app.settings.size = 16;
        press(&mut app, 20, 100);
        moved(&mut app, 100, 100);
        release(&mut app, 180, 100);
        assert_eq!(app.image.pixel(100, 100), BLUE);
        let side = app.image.pixel(100, 105);
        assert!(side != BLUE && side != image::WHITE, "{side:08x}");
        assert_eq!(app.image.pixel(100, 110), image::WHITE);
    }

    #[test]
    fn a_box_an_oval_and_a_glow_are_drawn_turned_as_far_as_the_tilt_chosen() {
        let mut app = app();
        for tool in Tool::ALL {
            app.choose_tool(tool);
            assert_eq!(
                app.layout().tilts.is_empty(),
                !tool.reads_tilt(),
                "{tool:?}"
            );
        }
        assert!(Tool::Ellipse.reads_tilt() && Tool::Rectangle.reads_tilt());
        assert!(Tool::Glow.reads_tilt() && !Tool::Star.reads_tilt());
        let oval = app
            .layout()
            .area_of(Target::Tool(Tool::Ellipse))
            .expect("an oval button");
        click_at(&mut app, centre_of(oval));
        let (tilt, area) = *app
            .layout()
            .tilts
            .iter()
            .find(|(tilt, _)| *tilt == 45)
            .expect("a tilt of 45° is offered");
        click_at(&mut app, centre_of(area));
        assert_eq!(app.settings.tilt, tilt);
        assert!(
            app.status.text().contains("tilted 45°"),
            "{}",
            app.status.text()
        );
        app.settings.colour = BLUE;
        app.settings.filled = true;
        press(&mut app, 50, 94);
        moved(&mut app, 100, 100);
        release(&mut app, 150, 106);
        for (x, y) in [(100, 100), (125, 125), (75, 75)] {
            assert_eq!(app.image.pixel(x, y), BLUE, "the slant at {x},{y}");
        }
        for (x, y) in [(140, 100), (60, 100), (125, 75)] {
            assert_eq!(
                app.image.pixel(x, y),
                image::WHITE,
                "off the slant at {x},{y}"
            );
        }
        let (_, upright) = *app
            .layout()
            .tilts
            .iter()
            .find(|(tilt, _)| *tilt == 0)
            .expect("upright is offered");
        click_at(&mut app, centre_of(upright));
        assert_eq!(app.settings.tilt, 0);
        assert!(
            app.status.text().contains("upright"),
            "{}",
            app.status.text()
        );
    }

    #[test]
    fn a_line_and_a_curve_are_laid_in_the_dashes_chosen_beside_the_tools() {
        let mut app = app();
        for tool in Tool::ALL {
            app.choose_tool(tool);
            assert_eq!(
                app.layout().dashes.is_empty(),
                !tool.reads_dashes(),
                "{tool:?}"
            );
        }
        let offered = |app: &App, wanted: Dashes| {
            app.layout()
                .dashes
                .iter()
                .find(|(dashes, _)| *dashes == wanted)
                .map(|(_, area)| *area)
                .expect("every way of laying a line is offered")
        };
        let curve = app
            .layout()
            .area_of(Target::Tool(Tool::Curve))
            .expect("a curve button");
        click_at(&mut app, centre_of(curve));
        let button = offered(&app, Dashes::Dotted);
        click_at(&mut app, centre_of(button));
        assert_eq!(app.settings.dashes, Dashes::Dotted);
        assert!(
            app.status.text().contains("dotted lines"),
            "{}",
            app.status.text()
        );
        // Dotted curve places dots at endpoints and every 2x stroke width with bare gaps between.
        app.settings.colour = BLUE;
        app.settings.size = 4;
        for (x, y) in [(100, 100), (200, 100), (300, 100)] {
            click(&mut app, x, y);
        }
        app.key(&named(Key::Enter));
        for x in [100, 108, 196, 292, 300] {
            assert_eq!(app.image.pixel(x, 100), BLUE, "a dot at {x}");
        }
        for x in [104, 200, 296] {
            assert_eq!(app.image.pixel(x, 100), image::WHITE, "a gap at {x}");
        }
        let line = app
            .layout()
            .area_of(Target::Tool(Tool::Line))
            .expect("a line button");
        click_at(&mut app, centre_of(line));
        let button = offered(&app, Dashes::Dashed);
        click_at(&mut app, centre_of(button));
        press(&mut app, 100, 200);
        moved(&mut app, 200, 200);
        release(&mut app, 300, 200);
        let bare = (100..=300)
            .filter(|x| app.image.pixel(*x, 200) == image::WHITE)
            .count();
        assert!((40..=120).contains(&bare), "{bare} bare pixels along it");
        let button = offered(&app, Dashes::Solid);
        click_at(&mut app, centre_of(button));
        assert!(
            app.status.text().contains("solid lines"),
            "{}",
            app.status.text()
        );
        press(&mut app, 100, 300);
        moved(&mut app, 200, 300);
        release(&mut app, 300, 300);
        assert!((100..=300).all(|x| app.image.pixel(x, 300) == BLUE));
    }

    #[test]
    fn a_line_fades_out_with_the_edge_chosen_under_its_dashes() {
        let mut app = app();
        let line = app
            .layout()
            .area_of(Target::Tool(Tool::Line))
            .expect("a line button");
        click_at(&mut app, centre_of(line));
        // The line's edges stand under its ways of laying a line, never on
        // top of them.
        let layout = app.layout();
        let lowest_dash = layout
            .dashes
            .iter()
            .map(|(_, area)| area.bottom())
            .max()
            .expect("dashes are offered for the line");
        assert_eq!(layout.edges.len(), Edge::ALL.len());
        assert!(layout.edges.iter().all(|(_, area)| area.y >= lowest_dash));
        let fading = layout
            .dashes
            .iter()
            .find(|(dashes, _)| *dashes == Dashes::Fading)
            .map(|(_, area)| *area)
            .expect("fading lines are offered");
        let hazy = layout
            .edges
            .iter()
            .find(|(edge, _)| *edge == Edge::Hazy)
            .map(|(_, area)| *area)
            .expect("a hazy edge is offered for the line");
        click_at(&mut app, centre_of(fading));
        assert_eq!(app.settings.dashes, Dashes::Fading);
        assert!(
            app.status.text().contains("fading lines"),
            "{}",
            app.status.text()
        );
        click_at(&mut app, centre_of(hazy));
        assert_eq!(app.settings.edge, Edge::Hazy);
        assert!(
            app.status.text().contains("lines with hazy edges"),
            "{}",
            app.status.text()
        );
        app.settings.colour = BLUE;
        app.settings.size = 16;
        press(&mut app, 100, 300);
        moved(&mut app, 100, 200);
        release(&mut app, 100, 100);
        let blue = |pixel: u32| 255 - ((pixel >> 16) & 0xff);
        assert!(blue(app.image.pixel(100, 298)) >= 240);
        let halfway = blue(app.image.pixel(100, 200));
        assert!((100..=155).contains(&halfway), "{halfway}");
        assert!(blue(app.image.pixel(100, 102)) <= 10);
        assert!(blue(app.image.pixel(104, 200)) < halfway);
        assert_eq!(app.image.pixel(109, 200), image::WHITE);
    }

    #[derive(Clone)]
    struct LetteringFallback;
    impl seeddesk_app_drawing::text::Fallback for LetteringFallback {
        fn glyph(&self, character: char, _: f32) -> Option<seeddesk_app_drawing::text::Glyph> {
            (character == '\u{10ffff}').then(|| seeddesk_app_drawing::text::Glyph {
                mask: vec![255; 35],
                width: 5,
                height: 7,
                left: 1,
                top: -7,
                advance: 7.25,
                color: None,
            })
        }
        fn snapshot(&self) -> Option<Arc<dyn seeddesk_app_drawing::text::Fallback + Sync>> {
            Some(Arc::new(self.clone()))
        }
    }

    #[test]
    fn lettering_metrics_follow_native_painted_pixels_carets_and_selection_at_every_zoom() {
        use seeddesk_ui::text_layout::Caret;
        let faces = [
            (Text::new().unwrap(), "HHH"),
            (Text::monospace().unwrap(), "HHH"),
            (
                Text::new().unwrap().with_fallback(LetteringFallback),
                "HH\u{10ffff}H",
            ),
        ];
        for (text, source) in faces {
            let text = Rc::new(text);
            let size = 24.0;
            let native = text.content_layout_line(source, size);
            let mut picture = Image::new(300, 90, image::WHITE).unwrap();
            crate::tool::letter(
                &mut picture,
                &text,
                (20, 60),
                source,
                Settings {
                    colour: BLUE,
                    text_size: 24,
                    ..Settings::default()
                },
            )
            .unwrap();
            let mut expected_ink = std::collections::BTreeSet::new();
            for glyph in &native.glyphs {
                let mask = text.glyph_mask(glyph, size, None, 1).unwrap();
                for (index, coverage) in mask.mask.iter().enumerate() {
                    if *coverage > 0 {
                        let x = 20
                            + glyph.x.round() as i32
                            + mask.left
                            + (index % mask.width as usize) as i32;
                        let y = 60
                            + glyph.y.round() as i32
                            + mask.top
                            + (index / mask.width as usize) as i32;
                        expected_ink.insert((x, y));
                    }
                }
            }
            let painted: std::collections::BTreeSet<_> = (0..picture.height())
                .flat_map(|y| (0..picture.width()).map(move |x| (x, y)))
                .filter(|(x, y)| picture.pixel(*x, *y) != image::WHITE)
                .collect();
            assert!(!painted.is_empty());
            assert_eq!(
                painted, expected_ink,
                "native masks round into the real picture"
            );
            for zoom in [0.625, 1.25, 4.0] {
                let metrics = OnPicture {
                    text: text.clone(),
                    zoom: Cell::new(zoom),
                };
                let mut field = Field::new(source);
                field.select_all();
                let view = View {
                    field: &field,
                    text: &metrics,
                    area: Rect::new(35, 10, metrics.measure(source, size) + 16, 100),
                    size,
                };
                assert_eq!(view.try_width(), Some(metrics.measure(source, size)));
                for glyph in &native.glyphs {
                    let span = view.try_span(glyph.source.start, glyph.source.end).unwrap();
                    let at = |byte| {
                        native
                            .caret_x(Caret {
                                byte,
                                ..Caret::default()
                            })
                            .unwrap()
                    };
                    assert_eq!(
                        span,
                        (
                            35 + (f64::from(at(glyph.source.start)) * zoom).round() as i32,
                            35 + (f64::from(at(glyph.source.end)) * zoom).round() as i32,
                        )
                    );
                    // The actual raster rounds the native pen before zooming.
                    // Selection/caret geometry rounds after zooming; the
                    // difference stays within half a picture pixel plus one
                    // window pixel, including at fractional and enlarged zoom.
                    let mask = text.glyph_mask(glyph, size, None, 1).unwrap();
                    let painted_left = 35.0 + f64::from(glyph.x.round() as i32 + mask.left) * zoom;
                    let bound = 0.5 * zoom + 1.0;
                    let geometric_left = 35.0 + f64::from(glyph.x) * zoom;
                    assert!(
                        (painted_left - f64::from(mask.left) * zoom - geometric_left).abs()
                            <= bound
                    );
                    let projected_right = painted_left + f64::from(mask.width) * zoom;
                    let overhang =
                        f64::from((mask.left + mask.width) as f32 - glyph.advance).max(0.0) * zoom;
                    assert!(painted_left >= f64::from(span.0) - bound);
                    assert!(projected_right <= f64::from(span.1) + overhang + bound);
                }
                let end = native
                    .caret_x(Caret {
                        byte: source.len(),
                        ..Caret::default()
                    })
                    .unwrap();
                assert_eq!(
                    view.cursor_rectangle().x,
                    35 + (f64::from(end) * zoom).round() as i32
                );
            }
        }
    }

    #[test]
    fn lettering_width_keeps_previous_display_size_without_accepting_stale_geometry() {
        use seeddesk_app_widgets::field_input::{test::Layouts, LayoutStatus};
        let layouts = Layouts::hold();
        let mut app = app();
        app.text = Rc::new(Text::new().unwrap().with_fallback(LetteringFallback));
        app.view = ZoomPan::new(PICTURE_VIEW).showing((1.25, 1.25), (0.0, 0.0));
        app.begin_lettering((20, 60), false);
        app.lettering.as_mut().unwrap().field.set("HH");
        let width = app.lettering_view().unwrap().area.width;
        let field = &mut app.lettering.as_mut().unwrap().field;
        field.select_all();
        assert!(field.insert(&"H\u{10ffff}".repeat(1100)));
        let pending = app.lettering_view().unwrap();
        assert_eq!(pending.area.width, width);
        assert_eq!(pending.layout_status(), LayoutStatus::Pending);
        assert_eq!(pending.try_width(), None);
        assert_eq!(pending.try_caret_at(50.0), None);
        // A new content revision retires the old request before it is run.
        let field = &mut app.lettering.as_mut().unwrap().field;
        field.select_all();
        assert!(field.insert(&"HH\u{10ffff}".repeat(1000)));
        assert_eq!(app.lettering_view().unwrap().try_width(), None);
        assert!(layouts.step());
        let ready = app.lettering_view().unwrap();
        assert_eq!(ready.layout_status(), LayoutStatus::Ready);
        assert_eq!(ready.area.width, ready.try_width().unwrap() + 16);
        assert_eq!(
            ready.try_width(),
            Some(ready.text.measure(ready.field.text(), ready.size))
        );
        // Zoom is part of the exact key even though the content revision is
        // unchanged. The prior width remains display-only until adoption.
        let old_width = ready.area.width;
        app.view = ZoomPan::new(PICTURE_VIEW).showing((4.0, 4.0), (0.0, 0.0));
        let pending = app.lettering_view().unwrap();
        assert_eq!(pending.area.width, old_width);
        assert_eq!(pending.try_span(0, 1), None);
        assert!(layouts.step());
        let ready = app.lettering_view().unwrap();
        assert_eq!(
            ready.try_width(),
            Some(ready.text.measure(ready.field.text(), ready.size))
        );
        assert!(ready.area.width > old_width);
        app.lettering.as_mut().unwrap().measure.text =
            Rc::new(Text::monospace().unwrap().with_fallback(LetteringFallback));
        assert_eq!(app.lettering_view().unwrap().try_width(), None);
        assert!(layouts.step());
        assert_eq!(
            app.lettering_view().unwrap().layout_status(),
            LayoutStatus::Ready
        );
    }

    #[test]
    fn lettering_metrics_identity_follows_content_face_fallback_and_zoom_only() {
        use seeddesk_ui::appearance::InterfaceFont;
        let appearance = AppearanceGuard::new();
        let mut metrics = OnPicture {
            text: Rc::new(Text::new().unwrap()),
            zoom: Cell::new(1.25),
        };
        let original = metrics.layout_key();
        metrics.text.set_scale(3);
        assert_eq!(metrics.layout_key(), original);
        appearance.adopt_with(|s| s.preferences.interface_font = InterfaceFont::Serif);
        assert_eq!(metrics.layout_key(), original);
        metrics.zoom.set(4.0);
        assert_ne!(metrics.layout_key(), original);
        metrics.zoom.set(1.25);
        metrics.text = Rc::new(Text::monospace().unwrap());
        assert_ne!(metrics.layout_key(), original);
        let mono = metrics.layout_key();
        metrics.text = Rc::new(Text::monospace().unwrap().with_fallback(LetteringFallback));
        assert_ne!(metrics.layout_key(), mono);
    }

    #[test]
    fn words_typed_with_the_text_tool_stand_where_it_was_clicked_until_enter_puts_them_down() {
        let mut app = app();
        for tool in Tool::ALL {
            app.choose_tool(tool);
            assert_eq!(
                app.layout().text_sizes.is_empty(),
                !tool.reads_text_size(),
                "{tool:?}"
            );
        }
        let text_tool = app
            .layout()
            .area_of(Target::Tool(Tool::Text))
            .expect("a text button");
        click_at(&mut app, centre_of(text_tool));
        assert_eq!(app.tool, Tool::Text);
        let (size, area) = *app
            .layout()
            .text_sizes
            .iter()
            .find(|(size, _)| *size == 48)
            .expect("letters 48 pixels tall are offered");
        click_at(&mut app, centre_of(area));
        assert_eq!(app.settings.text_size, size);
        assert!(app.status.text().contains("48"), "{}", app.status.text());
        app.settings.colour = BLUE;
        let mut keyboard = Keyboard::new(&mut app);
        let before = app.image.clone();
        click(&mut app, 100, 200);
        assert!(app.lettering.is_some());
        // The keys are the shared field's, typing rather than choosing tools:
        // an i is the picker's letter.
        keyboard.type_in(&mut app, "Hi");
        assert_eq!(app.tool, Tool::Text);
        let blue: Vec<(i32, i32)> = (0..app.image.height())
            .flat_map(|y| (0..app.image.width()).map(move |x| (x, y)))
            .filter(|(x, y)| app.image.pixel(*x, *y) == BLUE)
            .collect();
        let left = blue.iter().map(|point| point.0).min().expect("letters");
        let top = blue.iter().map(|point| point.1).min().expect("letters");
        let bottom = blue.iter().map(|point| point.1).max().expect("letters");
        // They begin at the click, half way up their capitals.
        assert!((100..110).contains(&left), "{left}");
        assert!(top < 200 && bottom > 200, "{top}..{bottom}");
        assert!(bottom - top > 30, "letters 48 pixels tall: {top}..{bottom}");
        let view = app.lettering_view().expect("the words have the keys");
        let (start, _) = app.placement().window_point(100.0, 200.0);
        assert_eq!(view.area.x, start.round() as i32);
        assert!(view.area.y < at(&app, 100, top).1 as i32);
        keyboard.press(&mut app, BACKSPACE, None, false);
        assert_eq!(
            app.lettering.as_ref().map(|words| words.field.text()),
            Some("H")
        );
        keyboard.type_in(&mut app, "i!");
        keyboard.press(&mut app, ENTER, None, false);
        assert!(app.lettering.is_none());
        assert!(app.status.text().contains("Hi!"), "{}", app.status.text());
        let lettered = app.image.clone();
        assert!(lettered != before);
        app.run(Command::Undo);
        assert!(app.image == before);
        app.run(Command::Redo);
        assert!(app.image == lettered);
        click(&mut app, 300, 300);
        keyboard.type_in(&mut app, "gone");
        assert!(app.image != lettered);
        keyboard.press(&mut app, ESCAPE, None, false);
        assert!(app.lettering.is_none());
        assert!(app.image == lettered);
        click(&mut app, 300, 300);
        app.choose_tool(Tool::Brush);
        assert!(app.lettering.is_none());
        assert!(app.image == lettered);
        app.choose_tool(Tool::Text);
        click(&mut app, 300, 300);
        keyboard.type_in(&mut app, "red");
        let swatch = app
            .layout()
            .swatches
            .iter()
            .find(|(index, _)| PALETTE[*index] == RED)
            .map(|(_, area)| *area)
            .expect("red is in the palette");
        click_at(&mut app, centre_of(swatch));
        assert!(
            app.lettering.is_some(),
            "a colour does not put the words down"
        );
        app.choose_tool(Tool::Brush);
        assert!(app.lettering.is_none());
        let red = (280..400)
            .flat_map(|x| (260..330).map(move |y| (x, y)))
            .filter(|(x, y)| app.image.pixel(*x, *y) == RED)
            .count();
        assert!(red > 20, "{red}");
    }

    #[test]
    fn the_undo_button_takes_back_a_first_text_draft_and_keeps_what_came_before() {
        for typed in ["", "Hi"] {
            for earlier in [false, true] {
                let mut app = app();
                if earlier {
                    app.settings.colour = RED;
                    click(&mut app, 10, 10);
                }
                let base = app.image.clone();
                let undoable = app.can_undo();
                app.choose_tool(Tool::Text);
                let mut keyboard = Keyboard::new(&mut app);
                click(&mut app, 100, 200);
                keyboard.type_in(&mut app, typed);
                assert!(app.lettering.is_some());
                app.run(Command::ZoomIn);
                assert!(app.lettering.is_some());
                // The toolbar and the palette read the same table.
                let undo = Command::Undo as u32;
                assert!(
                    app.window_commands().get(undo).is_some_and(|c| c.enabled),
                    "{typed:?} {earlier}"
                );
                assert!(app.run_window_command(undo));
                assert!(app.lettering.is_none());
                assert!(app.image == base, "{typed:?} {earlier}");
                assert_eq!(app.can_undo(), undoable, "no step was invented");
                assert!(!app.can_redo());
                if earlier {
                    assert!(app.run_window_command(undo));
                    assert_eq!(app.image.pixel(10, 10), image::WHITE);
                } else {
                    assert!(!app.enabled(Command::Undo));
                }
            }
        }
    }

    #[test]
    fn a_tiny_polygon_takes_a_click_near_its_first_corner_as_another_corner() {
        let mut app = app();
        app.choose_tool(Tool::Polygon);
        app.settings.filled = true;
        let corners = [
            (100, 91),
            (102, 98),
            (109, 100),
            (102, 102),
            (100, 109),
            (98, 102),
            (91, 100),
            (98, 98),
        ];
        for (x, y) in corners {
            click(&mut app, x, y);
        }
        assert_eq!(
            app.polygon.as_ref().map(|draft| draft.corners.len()),
            Some(corners.len()),
            "every corner was taken"
        );
        app.key(&named(Key::Enter));
        assert!(app.polygon.is_none());
    }

    #[test]
    fn a_polygon_may_reach_past_the_edge_of_the_picture() {
        let mut app = app();
        app.choose_tool(Tool::Polygon);
        app.settings.filled = true;
        app.settings.colour = BLUE;
        click(&mut app, 10, 10);
        // Off the picture, in the room round it: a corner, not a push.
        let outside = at(&app, -30, 300);
        click_at(&mut app, outside);
        click(&mut app, 200, 300);
        app.key(&named(Key::Enter));
        assert_eq!(app.image.pixel(1, 200), BLUE);
        assert!(app.drag.is_none());
    }

    #[test]
    fn a_selection_is_dragged_out_and_the_picture_is_cropped_to_it() {
        let mut app = app();
        app.choose_tool(Tool::Select);
        press(&mut app, 100, 50);
        release(&mut app, 299, 249);
        assert_eq!(app.selection, Some(Rect::new(100, 50, 200, 200)));
        // Deselect first: a drag begun inside an existing selection moves it instead of starting a
        // reverse selection.
        app.run(Command::Deselect);
        press(&mut app, 299, 249);
        release(&mut app, 100, 50);
        assert_eq!(app.selection, Some(Rect::new(100, 50, 200, 200)));
        app.run(Command::Crop);
        assert_eq!((app.image.width(), app.image.height()), (200, 200));
        assert_eq!(
            app.selection, None,
            "what was cropped to is no longer a part"
        );
        assert!(app.can_undo());
        app.run(Command::Undo);
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT),
            "and undoing a crop brings the whole picture back"
        );
    }

    #[test]
    fn enter_crops_to_the_selection_and_escape_drops_it() {
        let mut app = app();
        app.selection = Some(Rect::new(0, 0, 40, 30));
        app.key(&named(Key::Escape));
        assert_eq!(app.selection, None);
        app.selection = Some(Rect::new(0, 0, 40, 30));
        app.key(&named(Key::Enter));
        assert_eq!((app.image.width(), app.image.height()), (40, 30));
    }

    #[test]
    fn clearing_a_selection_takes_the_second_colour() {
        let mut app = app();
        app.secondary = BLUE;
        app.selection = Some(Rect::new(10, 10, 20, 20));
        app.run(Command::Delete);
        assert_eq!(app.image.pixel(15, 15), BLUE);
        assert_eq!(app.image.pixel(40, 40), image::WHITE);
        assert!(app.can_undo());
    }

    #[test]
    fn pixelating_a_selection_hides_it_under_blocks_and_undo_brings_it_back() {
        let mut app = app();
        assert!(
            !app.enabled(Command::Pixelate),
            "there is nothing chosen to pixelate"
        );
        for x in (20..80).step_by(3) {
            app.image
                .fill(Rect::new(x, 30, 1, 10), 0xff00_0000, image::Paint::Replace)
                .unwrap();
        }
        let before = app.image.clone();
        let selection = Rect::new(20, 30, 60, 12);
        app.selection = Some(selection);
        assert_eq!(pixelation_block(selection), PIXELATION_LEAST);
        app.run(Command::Pixelate);
        assert_ne!(app.image, before);
        for left in (20..80).step_by(PIXELATION_LEAST as usize) {
            let colour = app.image.pixel(left, 30);
            for y in 30..42 {
                for x in left..(left + PIXELATION_LEAST).min(80) {
                    assert_eq!(app.image.pixel(x, y), colour, "({x}, {y})");
                }
            }
        }
        assert_eq!(app.image.pixel(19, 35), before.pixel(19, 35));
        assert_eq!(app.image.pixel(20, 45), before.pixel(20, 45));
        app.run(Command::Undo);
        assert_eq!(app.image, before, "one undo takes the whole of it back");
    }

    #[test]
    fn pixelation_blocks_grow_with_the_selection_within_their_bounds() {
        assert_eq!(pixelation_block(Rect::new(0, 0, 30, 12)), PIXELATION_LEAST);
        assert_eq!(pixelation_block(Rect::new(0, 0, 120, 90)), 30);
        assert_eq!(pixelation_block(Rect::new(0, 0, 900, 600)), PIXELATION_MOST);
    }

    #[test]
    fn resizing_the_picture_keeps_what_is_on_it() {
        let mut app = app();
        app.image
            .fill(
                Rect::new(0, 0, DEFAULT_WIDTH / 2, DEFAULT_HEIGHT),
                RED,
                image::Paint::Replace,
            )
            .unwrap();
        app.resize_to(400, 300);
        assert_eq!((app.image.width(), app.image.height()), (400, 300));
        assert_eq!(app.image.pixel(50, 50), RED, "the red half is still red");
        assert_eq!(app.image.pixel(350, 50), image::WHITE);
        app.run(Command::Undo);
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
    }

    #[test]
    fn the_resize_panel_keeps_the_proportions_while_it_is_typed_into() {
        let mut app = app();
        app.run(Command::Resize);
        let mut keyboard = Keyboard::new(&mut app);
        let dialog = app.dialog.as_ref().expect("the panel opened");
        assert_eq!(dialog.fields[0].text(), DEFAULT_WIDTH.to_string());
        assert!(dialog.keep);
        keyboard.press(&mut app, BACKSPACE, None, true);
        keyboard.type_in(&mut app, "400");
        let dialog = app.dialog.as_ref().expect("still open");
        assert_eq!(dialog.fields[0].text(), "400");
        assert_eq!(dialog.fields[1].text(), "300", "the height followed it");
        keyboard.press(&mut app, ENTER, Some("\r"), false);
        assert!(app.dialog.is_none());
        assert_eq!((app.image.width(), app.image.height()), (400, 300));
    }

    #[test]
    fn a_size_keeps_numeric_grammar_and_filters_unit_letters() {
        let mut app = app();
        app.run(Command::Resize);
        let mut keyboard = Keyboard::new(&mut app);
        keyboard.press(&mut app, TAB, Some("\t"), false);
        assert_eq!(
            app.dialog.as_ref().map(|dialog| dialog.focus),
            Some(1),
            "Tab moved to the height, which is all selected"
        );
        keyboard.type_in(&mut app, "3x0");
        let dialog = app.dialog.as_ref().expect("still open");
        assert_eq!(
            dialog.fields[1].text(),
            "30",
            "a letter is not part of a size"
        );
        assert_eq!(dialog.fields[0].text(), "40", "and the width followed");
        // A paste reaches a field through the same door typing does, and the
        // shared number field keeps only what a size can hold of it.
        let mut host = FieldHost {
            app: &mut app,
            text: &keyboard.text,
        };
        assert!(host.insert_field_text("0px"), "the digit in it is kept");
        assert!(!host.insert_field_text("px"), "nothing in it was a size");
        let height = &app.dialog.as_ref().expect("still open").fields[1];
        assert_eq!(height.text(), "300");
        assert_eq!(height.typed(), Some(300.0));
    }

    #[test]
    fn pasted_sizes_keep_signs_and_decimal_marks_and_explain_settlement() {
        for (input, expected, adjusted) in [
            ("-640", 1, true),
            ("1024.0", 1024, false),
            ("1,024", 1, true),
        ] {
            let mut app = app();
            app.run(Command::Resize);
            app.dialog.as_mut().unwrap().keep = false;
            let mut keyboard = Keyboard::new(&mut app);
            keyboard.press(&mut app, BACKSPACE, None, true);
            let mut host = FieldHost {
                app: &mut app,
                text: &keyboard.text,
            };
            assert!(host.insert_field_text(input));
            host.text_field_changed();
            let number = &app.dialog.as_ref().unwrap().fields[0];
            assert_eq!(number.text(), input);
            assert_eq!(number.typed(), Some(f64::from(expected)));
            assert_eq!(number.adjustment_note().is_some(), adjusted);
            let tip = crate::view::number_adjustment_tip(&app, &app.layout(), &keyboard.text);
            assert_eq!(tip.is_some(), adjusted);
            keyboard.press(&mut app, ENTER, None, false);
            assert_eq!(app.image.width(), expected);
        }
    }

    #[test]
    fn a_size_steps_with_the_keys_the_wheel_and_its_arrows_and_stays_a_size() {
        const UP: u32 = 0xff52;
        const PAGE_DOWN: u32 = 0xff56;
        let mut app = app();
        app.run(Command::Resize);
        let mut keyboard = Keyboard::new(&mut app);
        let sizes = |app: &App| {
            let dialog = app.dialog.as_ref().expect("the panel is up");
            (
                dialog.fields[0].text().to_owned(),
                dialog.fields[1].text().to_owned(),
            )
        };
        let shown = |width: &str, height: &str| (width.to_owned(), height.to_owned());
        keyboard.press(&mut app, UP, None, false);
        assert_eq!(sizes(&app), shown("801", "601"), "the height followed");
        keyboard.press(&mut app, PAGE_DOWN, None, false);
        assert_eq!(sizes(&app), shown("791", "593"));

        let height = app.size_places(1).expect("the height is laid out");
        app.pointer_event(
            (
                f64::from(height.content.centre_x()),
                f64::from(height.content.centre_y()),
            ),
            &wheel(0, -1),
            no_modifiers(),
        );
        assert_eq!(sizes(&app), shown("792", "594"));
        assert_eq!(app.dialog.as_ref().map(|dialog| dialog.focus), Some(0));

        let width = app.size_places(0).expect("the width is laid out");
        let arrow = (
            f64::from(width.down.centre_x()),
            f64::from(width.down.centre_y()),
        );
        click_at(&mut app, arrow);
        assert_eq!(sizes(&app), shown("791", "593"));

        if let Some(dialog) = &mut app.dialog {
            dialog.keep = false;
        }
        keyboard.press(&mut app, 0x61, None, true);
        keyboard.type_in(&mut app, &(i64::from(image::MAX_DIMENSION) + 1).to_string());
        keyboard.press(&mut app, TAB, Some("\t"), false);
        assert_eq!(sizes(&app).0, image::MAX_DIMENSION.to_string());
        keyboard.press(&mut app, TAB, Some("\t"), false);
        keyboard.press(&mut app, UP, None, false);
        assert_eq!(sizes(&app).0, image::MAX_DIMENSION.to_string());
        keyboard.press(&mut app, 0x61, None, true);
        keyboard.type_in(&mut app, "0");
        keyboard.press(&mut app, PAGE_DOWN, None, false);
        assert_eq!(sizes(&app), shown("1", "593"));
        keyboard.press(&mut app, ENTER, Some("\r"), false);
        assert!(app.dialog.is_none());
        assert_eq!((app.image.width(), app.image.height()), (1, 593));
    }

    #[test]
    fn the_resize_panel_refuses_a_size_that_is_not_one() {
        let mut app = app();
        app.run(Command::Resize);
        if let Some(dialog) = &mut app.dialog {
            dialog.keep = false;
            dialog.fields[0].field_mut().set("nought");
        }
        app.key(&named(Key::Enter));
        let dialog = app
            .dialog
            .as_ref()
            .expect("the panel stays open to be fixed");
        assert!(
            dialog.fields[0].is_wrong(),
            "and what is typed is still there"
        );
        assert!(app.status.is_trouble());
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
        app.key(&named(Key::Escape));
        let dialog = app.dialog.as_ref().expect("the size was given back");
        assert_eq!(dialog.fields[0].text(), DEFAULT_WIDTH.to_string());
        app.key(&named(Key::Escape));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn a_percentage_button_fills_the_panel_in() {
        let mut app = app();
        app.run(Command::Resize);
        app.activate(Target::Scale(50));
        let dialog = app.dialog.as_ref().expect("still open");
        assert_eq!(dialog.fields[0].text(), (DEFAULT_WIDTH / 2).to_string());
        assert_eq!(dialog.fields[1].text(), (DEFAULT_HEIGHT / 2).to_string());
        assert_eq!(dialog.fields[0].value(), f64::from(DEFAULT_WIDTH / 2));
        assert_eq!(dialog.fields[1].value(), f64::from(DEFAULT_HEIGHT / 2));
    }

    #[test]
    fn a_paste_onto_an_untouched_picture_becomes_the_picture() {
        let mut app = app();
        let pasted = Image::new(320, 240, BLUE).expect("a picture");
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        assert_eq!((app.image.width(), app.image.height()), (320, 240));
        assert_eq!(app.image.pixel(1, 1), BLUE);
        assert!(app.floating.is_none(), "there is nothing left floating");
        assert!(
            app.has_unsaved_work(),
            "the pasted picture has not been saved"
        );
        assert!(!app.status.is_trouble());
    }

    #[test]
    fn a_paste_onto_a_drawn_picture_floats_until_it_is_put_down() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 10, 10);
        assert!(app.has_unsaved_work());
        let pasted = Image::new(100, 80, BLUE).expect("a picture");
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        let floating = app.floating.as_ref().expect("it floats");
        assert_eq!((floating.image.width(), floating.image.height()), (100, 80));
        assert_eq!(
            app.image.pixel(floating.x + 5, floating.y + 5),
            image::WHITE,
            "and has not landed on the picture yet"
        );
        let grab = (floating.x + 2, floating.y + 2);
        press(&mut app, grab.0, grab.1);
        release(&mut app, 200, 200);
        let floating = app.floating.as_ref().expect("still floating");
        assert_eq!((floating.x, floating.y), (198, 198));
        app.key(&named(Key::Enter));
        assert!(app.floating.is_none());
        assert_eq!(app.image.pixel(200, 200), BLUE);
        assert_eq!(app.selection, Some(Rect::new(198, 198, 100, 80)));
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(200, 200), image::WHITE);
    }

    #[test]
    fn a_paste_onto_a_picture_that_came_from_a_file_keeps_the_file_open() {
        // Replacing the whole picture is only right for the empty sheet a
        // window starts on. A picture somebody opened is one they are working
        // on, even before they have changed anything.
        let mut app = app();
        app.document.opened(Path::new("/tmp/somewhere.png"));
        assert!(!app.has_unsaved_work());
        let pasted = Image::new(60, 60, BLUE).expect("a picture");
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        assert!(app.floating.is_some(), "it floated instead of replacing");
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
    }

    #[test]
    fn the_right_button_on_a_colour_sets_the_second_one() {
        let mut app = app();
        let (index, area) = app.layout().swatches[16];
        let point = (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0);
        app.pointer_moved(point.0, point.1);
        app.pointer_pressed(point.0, point.1, true);
        app.pointer_released(point.0, point.1, 0);
        assert_eq!(app.secondary, PALETTE[index]);
        assert_ne!(
            app.settings.colour, PALETTE[index],
            "the first is untouched"
        );
        click_at(&mut app, point);
        assert_eq!(app.settings.colour, PALETTE[index]);
    }

    #[test]
    fn saving_asks_file_explorer_which_file() {
        let (asked, _explorer) = file_explorer();
        let mut app = app();
        app.run(Command::Save);
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        assert_eq!(
            question.purpose(),
            seeddesk_app_services::file_chooser::Purpose::Save
        );
        assert_eq!(
            question.filters()[0].extensions(),
            ["png"],
            "File Explorer ends the name the one way Paint can write"
        );
        assert!(app.dialog.is_none(), "the old typed-path panel is gone");
    }

    #[test]
    fn opening_a_picture_retires_a_stale_shape_drag() {
        let scratch = Directory::new("paint");
        let path = scratch.path.join("next.png");
        let picture = Image::new(30, 20, BLUE).expect("a picture");
        seeddesk_atomic_file::write(&path, formats::encode(&picture).expect("PNG")).expect("file");
        let mut app = app();
        app.choose_tool(Tool::Rectangle);
        press(&mut app, 100, 100);
        moved(&mut app, 140, 120);
        assert!(app.drag.is_some());
        app.open_file_now(&path);
        app.tick(0);
        assert!(app.drag.is_none());
        moved(&mut app, 160, 140);
        assert_eq!(app.image, picture);
    }

    #[test]
    fn a_pointer_that_leaves_in_the_middle_of_a_stroke_finishes_it() {
        let mut app = app();
        app.settings.colour = RED;
        press(&mut app, 100, 100);
        moved(&mut app, 140, 100);
        app.pointer_left();
        assert!(app.drag.is_none(), "the stroke is still being drawn");
        assert!(app.can_undo(), "and it cannot be taken back");
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(120, 100), image::WHITE);
    }

    #[test]
    fn a_paste_larger_than_the_picture_grows_it_rather_than_cutting_it_off() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 10, 10);
        let pasted = Image::new(1200, 900, BLUE).expect("a large picture");
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        assert_eq!((app.image.width(), app.image.height()), (1200, 900));
        let floating = app.floating.as_ref().expect("it floats");
        assert_eq!((floating.x, floating.y), (0, 0));
        app.settle_floating().expect("it lands");
        assert_eq!(app.image.pixel(1100, 800), BLUE);
    }

    #[test]
    fn undo_takes_back_a_paste_before_it_takes_back_anything_else() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 10, 10);
        let pasted = Image::new(40, 40, BLUE).expect("a picture");
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        assert!(app.floating.is_some());
        app.run(Command::Undo);
        assert!(app.floating.is_none(), "the paste went first");
        assert_ne!(
            app.image.pixel(10, 10),
            image::WHITE,
            "and the stroke stayed"
        );
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(10, 10), image::WHITE);
    }

    #[test]
    fn redo_brings_back_a_paste_undo_took_before_it_landed() {
        let scratch = Directory::new("paint-paste-redo");
        for earlier in [false, true] {
            let mut app = app();
            if earlier {
                app.settings.colour = RED;
                click(&mut app, 10, 10);
            } else {
                app.document.opened(&scratch.path.join("kept.png"));
            }
            let steps = app.history.undo_steps();
            let base = app.image.clone();
            let pasted = Image::new(40, 30, BLUE).expect("a picture");
            let bytes = formats::encode(&pasted).expect("it encodes");
            app.pasted_image(&bytes);
            let floating = app.floating.as_mut().expect("the paste floats");
            (floating.x, floating.y) = (25, 35);
            app.run(Command::Undo);
            assert!(app.floating.is_none());
            assert!(app.image == base, "{earlier}");
            assert_eq!(app.history.undo_steps(), steps, "older steps stay");
            assert!(app.enabled(Command::Redo));
            app.run(Command::Redo);
            let floating = app.floating.as_ref().expect("the paste is back");
            assert!(floating.image == pasted);
            assert_eq!((floating.x, floating.y), (25, 35));
            assert!(floating.lifted.is_none());
            assert!(app.image == base, "it is still not put down");
            app.run(Command::Undo);
            assert!(app.floating.is_none() && app.image == base);
            app.run(Command::Redo);
            assert!(app.floating.is_some());
            app.run_window_command(300);
            assert!(app.floating.is_none());
            assert_eq!(app.image.pixel(30, 40), BLUE);
            assert_eq!(app.history.undo_steps(), steps + 1);
            app.run(Command::Undo);
            assert!(app.image == base && app.floating.is_none());
            app.run(Command::Redo);
            assert_eq!(app.image.pixel(30, 40), BLUE);
            app.pasted_image(&bytes);
            app.run(Command::Undo);
            assert!(app.can_redo());
            app.choose_tool(Tool::Brush);
            app.settings.colour = RED;
            click(&mut app, 300, 300);
            assert!(!app.can_redo());
            // Escape gives a paste up without leaving anything to redo or
            // a step that changes nothing.
            let steps = app.history.undo_steps();
            app.pasted_image(&bytes);
            app.key(&named(Key::Escape));
            assert!(app.floating.is_none());
            assert!(!app.can_redo());
            assert_eq!(app.history.undo_steps(), steps);
        }
    }

    fn offers(app: &App) -> usize {
        app.effects
            .iter()
            .filter(|effect| matches!(effect, Effect::OfferClipboard(..)))
            .count()
    }

    #[test]
    fn copies_are_encoded_away_from_the_window_and_only_the_latest_is_offered() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 20, 20);
        let held = hold_work(&mut app.copy_work);
        let before = app.image.clone();
        app.selection = Some(Rect::new(10, 10, 30, 30));
        app.run(Command::Cut);
        assert_eq!(offers(&app), 0);
        assert!(app.image == before, "nothing is cut before it is offered");
        assert!(app.picture_io_pending());
        // Newer requests replace the one still waiting, never the one being
        // encoded, and only the last one asked for is offered.
        app.selection = Some(Rect::new(0, 0, 4, 3));
        app.run(Command::Copy);
        app.run(Command::Copy);
        assert_eq!(held.borrow().len(), 1);
        let (job, send) = held.borrow_mut().remove(0);
        send.send(work_copy(job)).unwrap();
        app.tick(0);
        assert_eq!(offers(&app), 0, "the cut was superseded");
        let (job, send) = held.borrow_mut().remove(0);
        assert_eq!(job.id, app.copy_id);
        send.send(work_copy(job)).unwrap();
        app.tick(0);
        assert_eq!(offers(&app), 1);
        assert_eq!(
            offered(&app),
            before.cropped(Rect::new(0, 0, 4, 3)).unwrap()
        );
        app.clipboard_offered(app.copy_id, true);
        assert!(app.image == before, "copying leaves the picture alone");
        assert!(!app.picture_io_pending());
    }

    #[test]
    fn a_paste_is_decoded_away_from_the_window_and_lands_only_on_its_document() {
        for replaced in [false, true] {
            let mut app = app();
            let held = hold_work(&mut app.paste_work);
            let pasted = Image::new(3, 2, BLUE).unwrap();
            app.pasted_image(&formats::encode(&pasted).unwrap());
            assert!(app.image != pasted);
            assert!(app.picture_io_pending());
            if replaced {
                app.run(Command::New);
            }
            let image = app.image.clone();
            let status = app.status.text().to_owned();
            let (job, send) = held.borrow_mut().remove(0);
            send.send(work_paste(job)).unwrap();
            app.tick(0);
            if replaced {
                assert!(app.image == image);
                assert_eq!(app.status.text(), status);
            } else {
                assert!(app.image == pasted);
            }
            assert!(!app.picture_io_pending());
        }
    }

    #[test]
    fn a_recovered_copy_is_read_away_from_the_window_and_waits_for_newer_work() {
        for edited in [false, true] {
            let scratch = Directory::new("paint-withheld-recovery");
            let unsaved = scratch.path.join("unsaved");
            let mut app = app();
            let held = hold_work(&mut app.recovery_work);
            let lost = Image::new(5, 4, RED).unwrap();
            let copy = plain_recovery_copy(lost.clone());
            // Accept an owned crash copy through the document flow, so its
            // recovery completion can adopt the copy and mark it unsaved.
            let mut crashed: Flow<FileChoice> = Flow::keeping(
                document_kind(),
                document::Recent::unkept(),
                document::Autosave::in_directory(Some(unsaved.clone())),
            );
            crashed.changed(Instant::now());
            crashed.keep_copy(copy.encode().unwrap());
            crashed.flush();
            crashed.finish_recovery_for_test();
            drop(crashed);
            app.document.look_in(&unsaved);
            app.document.flush_recovery_scan();
            assert_eq!(asked(&app).unwrap().0, "Recover unsaved work?");
            app.key(&named(Key::Enter));
            assert!(app.image != lost, "nothing is adopted before it is read");
            assert!(!app.document.unsaved(), "the held copy is not adopted");
            if edited {
                app.settings.colour = BLUE;
                click(&mut app, 30, 30);
            }
            let image = app.image.clone();
            let (job, send) = held.borrow_mut().remove(0);
            send.send(work_recovery(job)).unwrap();
            app.tick(0);
            if edited {
                assert!(app.image == image, "newer work is not replaced");
            } else {
                assert!(app.image == lost);
                assert!(app.document.unsaved());
            }
        }
    }

    #[test]
    fn what_the_clipboard_is_offered_is_the_selection_or_the_whole_picture() {
        let mut app = app();
        app.image
            .fill(Rect::new(0, 0, 50, 50), RED, image::Paint::Replace)
            .unwrap();
        app.selection = Some(Rect::new(0, 0, 20, 20));
        app.run(Command::Copy);
        let read = offered(&app);
        assert_eq!((read.width(), read.height()), (20, 20));
        assert_eq!(read.pixel(1, 1), RED);

        app.selection = None;
        app.run(Command::Copy);
        let read = offered(&app);
        assert_eq!(
            (read.width(), read.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
    }

    #[test]
    fn cutting_copies_and_then_clears() {
        let mut app = app();
        app.secondary = BLUE;
        app.image
            .fill(Rect::new(0, 0, 50, 50), RED, image::Paint::Replace)
            .unwrap();
        app.selection = Some(Rect::new(0, 0, 20, 20));
        app.run(Command::Cut);
        let read = offered(&app);
        app.clipboard_offered(app.copy_id, true);
        assert_eq!(read.pixel(1, 1), RED, "what was cut is on the clipboard");
        assert_eq!(app.image.pixel(1, 1), BLUE, "and gone from the picture");
    }

    #[test]
    fn a_clipboard_holding_nothing_useful_says_so_rather_than_failing_quietly() {
        let mut app = app();
        app.pasted_image(b"not a picture at all");
        assert!(app.status.is_trouble());
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
        app.paste_found_nothing();
        assert!(app.status.is_trouble());
    }

    #[test]
    fn a_picture_is_written_to_a_file_and_read_back_from_it() {
        let (asked, _explorer) = file_explorer();
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 30, 30);
        let scratch = Directory::new("paint");
        let directory = &scratch.path;
        let path = directory.join("picture.png");
        app.run(Command::Save);
        assert!(app.choosing(), "Save asks where");
        answer(&mut app, chose(&path));
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        assert_eq!(app.document.path(), Some(path.as_path()));
        assert!(
            !app.has_unsaved_work(),
            "a successful save is not still unsaved"
        );
        assert_eq!(app.window_title(), "picture.png \u{2014} Paint");
        click(&mut app, 60, 60);
        app.run(Command::Save);
        assert!(!app.choosing());
        assert_eq!(asked.borrow().len(), 1, "nothing asked the second time");
        assert!(!app.has_unsaved_work());
        app.request_close();
        assert!(app.dialog.is_none(), "a saved picture closes cleanly");
        assert!(app.effects.contains(&Effect::Exit));
        app.effects.clear();

        let mut second = app;
        second.run(Command::New);
        second.open_path(&path);
        second.tick(0);
        assert!(!second.status.is_trouble(), "{}", second.status.text());
        assert_ne!(
            second.image.pixel(30, 30),
            image::WHITE,
            "what was drawn came back"
        );
        assert!(
            !second.has_unsaved_work(),
            "an opened picture has not been drawn on yet"
        );

        second.open_path(&directory.join("nothing-here.png"));
        second.tick(0);
        assert!(
            second.status.is_trouble(),
            "a missing file is said out loud"
        );
    }

    /// A picture in a format Paint does not write opens like any other, and
    /// saving it offers a PNG of the same name rather than PNG bytes under
    /// the old ending.
    #[test]
    fn a_picture_in_another_format_opens_and_is_saved_as_a_png_beside_it() {
        let scratch = Directory::new("paint");
        let path = scratch.path.join("old.bmp");
        // One row of two pixels, red then blue, stored bottom-up as blue,
        // green, red, the way every bitmap is.
        let mut bitmap = Vec::from(*b"BM");
        for word in [62_u32, 0, 54, 40, 2, 1] {
            bitmap.extend_from_slice(&word.to_le_bytes());
        }
        bitmap.extend_from_slice(&1_u16.to_le_bytes());
        bitmap.extend_from_slice(&24_u16.to_le_bytes());
        bitmap.extend_from_slice(&[0; 24]);
        bitmap.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
        seeddesk_atomic_file::write(&path, &bitmap).expect("written");

        let (asked, _explorer) = file_explorer();
        let mut app = app();
        app.open_path(&path);
        app.tick(0);
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        assert_eq!((app.image.width(), app.image.height()), (2, 1));
        assert_eq!(app.image.pixel(0, 0), RED);
        assert_eq!(app.image.pixel(1, 0), BLUE);
        assert_eq!(app.document.path(), Some(path.as_path()));

        app.run(Command::Save);
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        assert_eq!(
            question.name(),
            "old",
            "File Explorer gives it the ending Paint writes"
        );
        assert_eq!(
            question.folder(),
            Some(scratch.path.as_path()),
            "beside the bitmap"
        );
    }

    #[test]
    fn short_columns_click_only_the_setting_shown_and_describe_its_clipped_region() {
        for (width, height) in [(1100, 520), (560, 420)] {
            let mut app = app();
            app.resized(width, height, 1);
            app.choose_tool(Tool::Brush);
            for target in [Target::Size(16), Target::Opacity(50)] {
                app.column_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(usize::MAX);
                app.reveal_column(target);
                let area = app.layout().area_of(target).unwrap();
                assert_eq!(area.intersect(app.layout().column_view), area);
                let mut expected = app.settings;
                match target {
                    Target::Size(value) => expected.size = value,
                    Target::Opacity(value) => expected.opacity = value,
                    _ => unreachable!(),
                }
                click_at(
                    &mut app,
                    (f64::from(area.centre_x()), f64::from(area.centre_y())),
                );
                assert_eq!(app.settings, expected, "only the clicked setting changes");
                let clipped = app.layout().area_of(target).unwrap();
                let (x, y) = (f64::from(clipped.centre_x()), f64::from(clipped.centre_y()));
                assert_eq!(app.target_at(x, y), Some(target));
                let answer = crate::inspect::payload(&app, &app.text, x, y).unwrap();
                let node = answer.nodes.last().unwrap();
                assert_eq!(
                    node.region.spans[0].rectangle,
                    seeddesk_app_drawing::widget::SceneRect::from_logical(clipped)
                );
            }
            app.column_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(
                app.layout().column_extent.furthest(),
            );
            let offset = app.column_scroll.offset();
            let toolbar = app
                .layout()
                .area_of(Target::Command(Command::ZoomIn))
                .unwrap();
            click_at(
                &mut app,
                (f64::from(toolbar.centre_x()), f64::from(toolbar.centre_y())),
            );
            assert_eq!(app.column_scroll.offset(), offset);
            app.run_window_command(
                100 + Tool::ALL
                    .iter()
                    .position(|tool| *tool == Tool::Select)
                    .unwrap() as u32,
            );
            let chosen = app.layout().area_of(Target::Tool(Tool::Select)).unwrap();
            assert_eq!(chosen.intersect(app.layout().column_view), chosen);
        }
    }
    #[test]
    fn dragging_a_short_column_thumb_reaches_the_last_setting() {
        for (width, height) in [(1100, 520), (560, 420)] {
            let mut app = app();
            app.resized(width, height, 1);
            app.choose_tool(Tool::Text);
            app.column_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(0);
            let bar = app.layout().column_bar;
            assert!(bar.is_shown());
            press_at(
                &mut app,
                (
                    f64::from(bar.thumb.centre_x()),
                    f64::from(bar.thumb.centre_y()),
                ),
            );
            event_at(
                &mut app,
                (
                    f64::from(bar.track.centre_x()),
                    f64::from(bar.track.bottom()),
                ),
                &motion(),
            );
            release_at(
                &mut app,
                (
                    f64::from(bar.track.centre_x()),
                    f64::from(bar.track.bottom()),
                ),
            );
            assert_eq!(
                app.column_scroll.offset(),
                app.layout().column_extent.furthest()
            );
            let target = Target::TextSize(app.layout().text_sizes.last().unwrap().0);
            assert!(app.layout().area_of(target).is_some());
        }
    }
    #[test]
    fn every_tool_setting_is_reachable_in_a_short_column() {
        use seeddesk_ui::appearance;
        let appearance = AppearanceGuard::new();
        for size in appearance::TextSize::CHECKED {
            appearance.adopt_with(|s| s.preferences.text_size = size);
            let mut app = app();
            app.resized(560, 420, 1);
            let mut canvas = None;
            for tool in Tool::ALL {
                app.choose_tool(tool);
                let layout = app.layout();
                assert_eq!(layout.tools.len(), Tool::ALL.len());
                if let Some(previous) = canvas {
                    assert_eq!(layout.canvas, previous);
                }
                canvas = Some(layout.canvas);
                let targets = layout
                    .tools
                    .iter()
                    .map(|(tool, _)| Target::Tool(*tool))
                    .chain(layout.sizes.iter().map(|(value, _)| Target::Size(*value)))
                    .chain(
                        layout
                            .opacities
                            .iter()
                            .map(|(value, _)| Target::Opacity(*value)),
                    )
                    .chain(
                        layout
                            .tolerances
                            .iter()
                            .map(|(value, _)| Target::Tolerance(*value)),
                    )
                    .chain(
                        layout
                            .dashes
                            .iter()
                            .map(|(value, _)| Target::Dashes(*value)),
                    )
                    .chain(layout.edges.iter().map(|(value, _)| Target::Edge(*value)))
                    .chain(
                        layout
                            .text_sizes
                            .iter()
                            .map(|(value, _)| Target::TextSize(*value)),
                    )
                    .chain(
                        layout
                            .selecting
                            .iter()
                            .map(|(value, _)| Target::Selecting(*value)),
                    )
                    .chain(
                        layout
                            .star_points
                            .iter()
                            .map(|(value, _)| Target::StarPoints(*value)),
                    )
                    .chain(
                        layout
                            .spray_amounts
                            .iter()
                            .map(|(value, _)| Target::SprayAmount(*value)),
                    )
                    .chain(layout.tilts.iter().map(|(value, _)| Target::Tilt(*value)))
                    .chain([Target::Filled])
                    .collect::<Vec<_>>();
                for target in targets {
                    app.reveal_column(target);
                    let area = app.layout().area_of(target).unwrap();
                    assert!(!area.is_empty());
                    assert_eq!(area.intersect(app.layout().column_view), area);
                    assert_eq!(
                        app.target_at(f64::from(area.centre_x()), f64::from(area.centre_y())),
                        Some(target)
                    );
                }
                let zoom = app.placement().placed.scale();
                let column = app.layout().column;
                app.pointer_event(
                    (f64::from(column.centre_x()), f64::from(column.centre_y())),
                    &wheel(0, -100),
                    seeddesk_ui::TextFieldModifiers::default(),
                );
                assert_eq!(app.column_scroll.offset(), 0);
                assert_eq!(
                    app.placement().placed.scale(),
                    zoom,
                    "column wheel never zooms the picture"
                );
                let outside = app.layout().palette;
                assert!(!matches!(
                    app.target_at(f64::from(outside.centre_x()), f64::from(outside.centre_y())),
                    Some(Target::Tool(_) | Target::Size(_) | Target::Filled)
                ));
            }
        }
    }

    #[test]
    fn editable_drafts_schedule_recovery_and_restore_the_base_and_input() {
        let mut lettered = app();
        let base = lettered.image.clone();
        lettered.begin_lettering((24, 30), true);
        Keyboard::new(&mut lettered).type_in(&mut lettered, "Still editing");
        assert!(
            !lettered.document.unsaved(),
            "a draft does not dirty the saved base"
        );
        let later = Instant::now() + std::time::Duration::from_secs(60);
        assert!(lettered.document.copy_due(later));
        lettered.keep_copy_if_due(later);
        lettered.document.flush();
        assert!(!lettered.document.copy_due(later));
        Keyboard::new(&mut lettered).type_in(&mut lettered, " these words");
        assert!(lettered.document.copy_due(later));
        let encoded = lettered.recovery_copy().encode().unwrap();
        let decoded = crate::recovery::Copy::decode(&encoded).unwrap();
        assert_eq!(
            decoded.image, base,
            "one base picture, with no flattened draft"
        );
        let mut recovered = app();
        recovered.recover(&document::Recovery {
            name: "draft".into(),
            path: None,
            bytes: encoded,
        });
        assert_eq!(recovered.image, lettered.image);
        assert_eq!(
            recovered.lettering.as_ref().unwrap().field.text(),
            "Still editing these words"
        );
        assert!(recovered.lettering.as_ref().unwrap().secondary);
        recovered.finish_lettering();
        recovered.undo_step();
        assert_eq!(
            recovered.image, base,
            "one undo takes all recovered lettering back"
        );
        lettered.cancel_lettering();
        assert_eq!(lettered.image, base);
        assert!(
            !lettered.document.copy_due(later),
            "a cancelled clean draft clears its copy"
        );

        let mut polygon = app();
        polygon.tool = Tool::Curve;
        polygon.polygon_press((20, 20), (20.0, 20.0), true);
        polygon.polygon.as_mut().unwrap().corners.push((120, 80));
        polygon.draft_changed();
        assert!(polygon.document.copy_due(later));
        let revision = polygon.document.revision();
        polygon.redraw_polygon(Some((500.0, 300.0)));
        assert_eq!(
            polygon.document.revision(),
            revision,
            "a prospective pointer corner is not input"
        );
        let bytes = polygon.recovery_copy().encode().unwrap();
        recovered.recover(&document::Recovery {
            name: "curve".into(),
            path: None,
            bytes,
        });
        assert_eq!(
            recovered.polygon.as_ref().unwrap().corners,
            [(20, 20), (120, 80)]
        );
        assert!(recovered.polygon.as_ref().unwrap().smooth);
        assert!(recovered.polygon.as_ref().unwrap().secondary);
        let unchanged = recovered.image.clone();
        let mut damaged = polygon.recovery_copy().encode().unwrap();
        damaged.push(1);
        recovered.recover(&document::Recovery {
            name: "damaged".into(),
            path: None,
            bytes: damaged,
        });
        assert_eq!(
            recovered.image, unchanged,
            "a rejected envelope adopts nothing"
        );
        recovered.cancel_polygon();
        assert_eq!(recovered.image, base);
    }

    #[test]
    fn a_picture_a_crashed_window_had_not_saved_is_offered_back() {
        let mut crashed = app();
        crashed.settings.colour = RED;
        click(&mut crashed, 30, 30);
        let drawn = crashed.image.clone();
        crashed.keep_copy_if_due(Instant::now() + std::time::Duration::from_secs(60));
        crashed.document.flush();
        crashed.document.finish_recovery_for_test();
        drop(crashed);

        let mut next = app();
        next.look_for_unsaved_work();
        next.document.flush_recovery_scan();
        let (title, answers) = asked(&next).expect("the picture is offered back");
        assert_eq!(title, "Recover unsaved work?");
        assert_eq!(answers, ["Discard", "Not now", "Recover"]);
        next.key(&named(Key::Enter));
        assert_eq!(next.image, drawn);
        assert!(next.has_unsaved_work(), "what came back is still unsaved");
        assert!(!next.status.is_trouble(), "{}", next.status.text());
    }

    #[test]
    fn only_pictures_and_the_directories_that_reach_them_are_offered() {
        let filter = pictures();
        assert!(filter.offers_name("holiday.png"));
        assert!(filter.offers_name("HOLIDAY.PNG"));
        assert!(!filter.offers_name("notes.txt"));
        assert!(!filter.offers_everything());
    }

    #[test]
    fn the_open_question_lists_the_pictures_saved_lately() {
        let (asked, _explorer) = file_explorer();
        let scratch = Directory::new("paint");
        let path = scratch.path.join("recent.png");
        let mut app = app();
        // Keep this caller fixture's initial Recent snapshot ready in its
        // scratch store; the shared reader tests control pending observations.
        app.document = Flow::keeping(
            document_kind(),
            document::Recent::at(scratch.path.join("recent.json")),
            document::Autosave::in_directory(None),
        );
        app.save_script = Some(app.document.script_saves_for_test());
        app.document.opened(&path);
        app.run(Command::Save);
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        app.run(Command::New);
        app.run(Command::Open);
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        let (place, recent) = question
            .places()
            .iter()
            .enumerate()
            .find(|(_, place)| place.label == "Recent files")
            .expect("the recent files are a place of the question's");
        assert_eq!(recent.items.len(), 1);
        assert_eq!(recent.items[0].label, "recent.png");
        let id = recent.items[0].id.clone();
        answer(&mut app, file_question::Answer::Item { place, id });
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        assert_eq!(app.document.path(), Some(path.as_path()));
    }

    #[test]
    fn while_file_explorer_asks_the_window_waits_for_its_answer() {
        let (asked, _explorer) = file_explorer();
        let mut app = app();
        let before = app.image.clone();
        app.run(Command::Open);
        assert!(app.choosing());
        click(&mut app, 30, 30);
        assert_eq!(app.image, before, "nothing was drawn behind the question");
        app.run(Command::SaveAs);
        assert_eq!(asked.borrow().len(), 1, "one question at a time");
        answer(
            &mut app,
            file_question::Answer::Unavailable("Unlock the desktop first.".to_owned()),
        );
        assert!(!app.choosing());
        assert!(app.status.is_trouble());
        assert_eq!(app.status.text(), "Unlock the desktop first.");
    }

    #[test]
    fn a_list_of_files_on_the_clipboard_opens_the_first_picture_in_it() {
        let scratch = Directory::new("paint");
        let path = scratch.path.join("a picture.png");
        let other = Image::new(16, 12, BLUE).expect("another picture");
        seeddesk_atomic_file::write(&path, formats::encode(&other).expect("encoded"))
            .expect("written");
        let list =
            seeddesk_app_ui::file_exchange::uri_list(&[path.clone(), scratch.path.join("x.png")]);

        let mut app = app();
        app.pasted_files(format!("# a comment\r\n{list}").as_bytes());
        assert!(!app.status.is_trouble(), "{}", app.status.text());
        assert_eq!(app.image, other);
        assert_eq!(app.document.path(), Some(path.as_path()));

        app.pasted_files(b"file:///nowhere/at/all.png\n");
        assert!(
            app.status.is_trouble(),
            "a file that is not there is said out loud"
        );
        app.pasted_files(b"nothing that is a file at all");
        assert!(app.status.is_trouble());
    }

    #[test]
    fn the_picture_is_fitted_to_the_window_until_somebody_says_otherwise() {
        let mut app = app();
        let area = app.layout().canvas;
        assert!(app.view.follows());
        // The starting picture is smaller than the window, so fitting it shows
        // it at its own size rather than blowing it up.
        assert_eq!(app.placement().zoom(), 1.0);

        // A picture larger than the window is shrunk to fit inside it, with
        // room for a handle on every side.
        app.image = Image::new(4000, 3000, image::WHITE).expect("a large picture");
        let placement = app.placement();
        assert!(placement.zoom() < 1.0);
        let (left, top) = placement.origin();
        let shown = (4000.0 * placement.zoom(), 3000.0 * placement.zoom());
        assert!(shown.0 <= f64::from(area.width) - 40.0 + 1.0e-6);
        assert!(shown.1 <= f64::from(area.height) - 40.0 + 1.0e-6);
        assert!(left >= f64::from(area.x) + 19.0 && top >= f64::from(area.y) + 19.0);

        app.run(Command::ZoomActual);
        assert!(!app.view.follows());
        assert_eq!(app.placement().zoom(), 1.0);
        assert_eq!(app.status.text(), "Shown at its own size");
        app.run(Command::ZoomFit);
        assert!(app.view.follows() && app.placement().zoom() < 1.0);
        assert_eq!(app.status.text(), "Fitted to the window");

        let before = app.placement().zoom();
        app.resized(1600, 1000, 1);
        assert!(app.placement().zoom() > before);

        app.show_at(4.0);
        assert!(!app.view.follows());
        app.run(Command::New);
        assert!(app.view.follows());
        assert_eq!(app.placement().zoom(), 1.0);
    }

    #[test]
    fn zooming_keeps_what_is_under_the_pointer_where_it_is() {
        let mut app = app();
        app.image = Image::new(2000, 1500, image::WHITE).expect("a large picture");
        let pointer = middle(&app);
        app.pointer_moved(pointer.0, pointer.1);
        let before = app.placement().image_point(pointer.0, pointer.1);
        app.run(Command::ZoomIn);
        let after = app.placement().image_point(pointer.0, pointer.1);
        assert!(
            (before.0 - after.0).abs() < 1.0,
            "{before:?} then {after:?}"
        );
        assert!((before.1 - after.1).abs() < 1.0);
        assert!(app.placement().zoom() > 1.0 / 1.0e9);
        assert!(app.status.text().starts_with("Showing at "));

        app.run(Command::ZoomActual);
        let area = app.layout().canvas;
        let pointer = (f64::from(area.x) + 130.0, f64::from(area.y) + 90.0);
        event_at(&mut app, pointer, &motion());
        let held = app.placement().image_point(pointer.0, pointer.1);
        app.run(Command::ZoomIn);
        let placement = app.placement();
        assert!((placement.zoom() - zoom_pan::STEP).abs() < 1.0e-9);
        let now = placement.window_point(held.0, held.1);
        assert!(
            (now.0 - pointer.0).abs() < 1.0e-6 && (now.1 - pointer.1).abs() < 1.0e-6,
            "{held:?} moved from {pointer:?} to {now:?}"
        );
        assert_eq!(app.status.text(), "Showing at 120%");
        app.pointer_moved(4.0, f64::from(area.y) + 4.0);
        let middle_of_room = area.middle();
        let held = app
            .placement()
            .image_point(middle_of_room.0, middle_of_room.1);
        app.run(Command::ZoomOut);
        let now = app.placement().window_point(held.0, held.1);
        assert!(
            (now.0 - middle_of_room.0).abs() < 1.0e-6 && (now.1 - middle_of_room.1).abs() < 1.0e-6,
            "{now:?}"
        );
    }

    #[test]
    fn the_zoom_keys_answer_with_control_held_or_not() {
        let mut app = app();
        app.image = Image::new(4000, 3000, image::WHITE).expect("a large picture");
        let fitted = app.placement().zoom();
        for control in [false, true] {
            app.key(&key('+', control));
            assert!((app.placement().zoom() - fitted * zoom_pan::STEP).abs() < 1.0e-9);
            app.key(&key('-', control));
            assert!((app.placement().zoom() - fitted).abs() < 1.0e-9);
            app.key(&key('=', control));
            assert!(app.placement().zoom() > fitted, "= shares a key with +");
            app.key(&key('0', control));
            assert_eq!(app.placement().zoom(), 1.0, "its own size");
            app.key(&key('9', control));
            assert!(app.view.follows(), "the whole of it");
            assert_eq!(app.placement().zoom(), fitted);
        }
        app.key(&key('l', false));
        assert_eq!(app.tool, Tool::Line);
        assert_eq!(app.placement().zoom(), fitted);
    }

    #[test]
    fn the_room_around_the_picture_pushes_it_about_rather_than_drawing_on_it() {
        let mut app = app();
        app.image = Image::new(3000, 100, image::WHITE).expect("a long picture");
        app.run(Command::ZoomActual);
        let area = app.layout().canvas;
        let before = app.placement().origin();
        let outside = (f64::from(area.x) + 40.0, f64::from(area.bottom()) - 4.0);
        assert_eq!(app.target_at(outside.0, outside.1), Some(Target::Canvas));
        press_at(&mut app, outside);
        assert!(app.view.is_held());
        event_at(&mut app, (outside.0 + 60.0, outside.1), &motion());
        assert_eq!(app.view.cursor(), Some(CursorShape::Grabbing));
        release_at(&mut app, (outside.0 + 60.0, outside.1));
        assert!(!app.view.is_held());
        let moved = app.placement().origin();
        assert!(
            (moved.0 - before.0 - 60.0).abs() < 1.0e-6,
            "{before:?} {moved:?}"
        );
        assert!(
            (moved.1 - before.1).abs() < 1.0e-6,
            "a picture shorter than its room stays in its middle"
        );

        event_at(&mut app, outside, &motion());
        event_at(&mut app, outside, &button_down(BTN_RIGHT));
        event_at(&mut app, (outside.0 - 25.0, outside.1), &motion());
        event_at(
            &mut app,
            (outside.0 - 25.0, outside.1),
            &button_up(BTN_RIGHT),
        );
        let back = app.placement().origin();
        assert!(
            (back.0 - moved.0 + 25.0).abs() < 1.0e-6,
            "{moved:?} {back:?}"
        );
        assert!(!app.view.is_held());

        assert!(
            (0..3000)
                .step_by(7)
                .all(|x| app.image.pixel(x, 50) == image::WHITE),
            "and drew nothing"
        );
        assert!(!app.can_undo());
    }

    #[test]
    fn the_arrows_push_the_picture_about_while_nothing_is_chosen() {
        let mut app = app();
        app.image = Image::new(4000, 3000, image::WHITE).expect("a large picture");
        app.run(Command::ZoomActual);
        let before = app.placement().origin();
        app.key(&named(Key::Right));
        let after = app.placement().origin();
        assert!(
            (after.0 - before.0 + 16.0).abs() < 1.0e-6,
            "{before:?} {after:?}"
        );
        let shifted = KeyPress {
            named: Some(Key::Down),
            modifiers: TextFieldModifiers {
                shift: true,
                ..TextFieldModifiers::default()
            },
            ..KeyPress::default()
        };
        app.key(&shifted);
        let lower = app.placement().origin();
        assert!(
            (lower.1 - after.1 + 160.0).abs() < 1.0e-6,
            "{after:?} {lower:?}"
        );
    }

    #[test]
    fn room_added_before_the_picture_leaves_what_is_shown_where_it_was() {
        let mut app = app();
        app.image = Image::new(3000, 2000, image::WHITE).expect("a large picture");
        app.image.set(1500, 1000, RED);
        app.run(Command::ZoomActual);
        let shown = app.placement().window_point(1500.5, 1000.5);
        app.recanvas_to(Rect::new(-30, -20, 3030, 2020));
        assert_eq!(app.image.pixel(1530, 1020), RED);
        let now = app.placement().window_point(1530.5, 1020.5);
        assert!(
            (now.0 - shown.0).abs() < 1.0e-6 && (now.1 - shown.1).abs() < 1.0e-6,
            "{shown:?} then {now:?}"
        );
    }

    fn handle_grip(app: &App, handle: Handle) -> (f64, f64) {
        let area = app
            .placement()
            .handles()
            .into_iter()
            .find(|(each, _)| *each == handle)
            .map(|(_, area)| area)
            .unwrap_or_else(|| panic!("no {handle:?} handle to take hold of"));
        (
            f64::from(area.x) + f64::from(area.width) / 2.0,
            f64::from(area.y) + f64::from(area.height) / 2.0,
        )
    }

    fn pull_handle(app: &mut App, handle: Handle, by: (f64, f64)) {
        let grip = handle_grip(app, handle);
        let zoom = app.placement().zoom();
        press_at(app, grip);
        release_at(app, (grip.0 + by.0 * zoom, grip.1 + by.1 * zoom));
    }

    fn marked_picture() -> Image {
        let mut image = Image::new(200, 150, image::WHITE).expect("a picture");
        image.set(0, 0, BLUE);
        image.set(199, 0, RED);
        image.set(0, 149, BLUE);
        image.set(199, 149, RED);
        image
    }

    #[test]
    fn a_corner_of_the_picture_can_be_pulled_to_a_new_size() {
        let mut app = app();
        app.image = Image::new(200, 150, image::WHITE).expect("a picture");
        app.run(Command::ZoomActual);
        let grip = handle_grip(&app, Handle::BottomRight);
        press_at(&mut app, grip);
        let target = (grip.0 + 100.0, grip.1 + 75.0);
        app.pointer_moved(target.0, target.1);
        assert!(
            matches!(app.drag, Some(Drag::Resize { area, .. }) if area == Rect::new(0, 0, 300, 225)),
            "the drag did not follow the pointer: {:?}",
            app.drag
        );
        release_at(&mut app, target);
        assert_eq!((app.image.width(), app.image.height()), (300, 225));
        assert!(app.can_undo());
    }

    #[test]
    fn clicking_a_handle_without_carrying_it_anywhere_leaves_the_picture_alone() {
        let mut app = app();
        app.image = marked_picture();
        app.run(Command::ZoomActual);
        // A handle stands beside the edge it moves rather than on it, so a
        // click that goes nowhere must not drag the edge over to the pointer.
        for handle in Handle::ALL {
            let grip = handle_grip(&app, handle);
            click_at(&mut app, grip);
            assert_eq!(
                (app.image.width(), app.image.height()),
                (200, 150),
                "clicking the {handle:?} handle moved an edge"
            );
        }
        assert!(!app.can_undo(), "and none of them cost a step of history");
    }

    #[test]
    fn pulling_an_edge_out_adds_white_and_leaves_the_picture_alone() {
        let mut app = app();
        app.image = marked_picture();
        app.run(Command::ZoomActual);
        pull_handle(&mut app, Handle::Right, (60.0, 0.0));
        assert_eq!((app.image.width(), app.image.height()), (260, 150));
        assert_eq!(app.image.pixel(0, 0), BLUE);
        assert_eq!(app.image.pixel(199, 0), RED);
        assert_eq!(app.image.pixel(199, 149), RED);
        assert_eq!(app.image.pixel(200, 0), image::WHITE);
        assert_eq!(app.image.pixel(259, 149), image::WHITE);

        pull_handle(&mut app, Handle::Bottom, (0.0, 50.0));
        assert_eq!((app.image.width(), app.image.height()), (260, 200));
        assert_eq!(app.image.pixel(199, 149), RED);
        assert_eq!(app.image.pixel(199, 150), image::WHITE);
    }

    #[test]
    fn pulling_the_near_edges_out_adds_room_before_the_picture() {
        let mut app = app();
        app.image = marked_picture();
        app.run(Command::ZoomActual);
        pull_handle(&mut app, Handle::TopLeft, (-20.0, -10.0));
        assert_eq!((app.image.width(), app.image.height()), (220, 160));
        assert_eq!(app.image.pixel(0, 0), image::WHITE, "the room it added");
        assert_eq!(app.image.pixel(19, 9), image::WHITE);
        assert_eq!(app.image.pixel(20, 10), BLUE, "the old corner");
        assert_eq!(app.image.pixel(219, 159), RED, "and the far one");
    }

    #[test]
    fn pulling_an_edge_in_cuts_pixels_away_rather_than_squashing_them() {
        let mut app = app();
        app.image = marked_picture();
        app.image.set(30, 20, RED);
        app.run(Command::ZoomActual);
        pull_handle(&mut app, Handle::Left, (25.0, 0.0));
        assert_eq!((app.image.width(), app.image.height()), (175, 150));
        assert_eq!(
            app.image.pixel(5, 20),
            RED,
            "the mark was carried over as it stood, not resampled"
        );
        assert_eq!(app.image.pixel(174, 0), RED, "and the far edge stayed put");

        pull_handle(&mut app, Handle::Bottom, (0.0, -50.0));
        assert_eq!((app.image.width(), app.image.height()), (175, 100));
        assert_eq!(app.image.pixel(5, 20), RED);
    }

    #[test]
    fn a_canvas_pulled_about_carries_the_selection_with_it_and_can_be_undone() {
        let mut app = app();
        app.image = marked_picture();
        app.run(Command::ZoomActual);
        app.selection = Some(Rect::new(10, 10, 40, 30));
        pull_handle(&mut app, Handle::TopLeft, (-20.0, -20.0));
        assert_eq!(
            app.selection,
            Some(Rect::new(30, 30, 40, 30)),
            "the selection did not move with the pixels under it"
        );
        assert!(app.can_undo());
        app.run(Command::Undo);
        assert_eq!((app.image.width(), app.image.height()), (200, 150));
        assert_eq!(app.image.pixel(0, 0), BLUE);
    }

    #[test]
    fn a_handle_never_pulls_an_edge_past_the_one_facing_it() {
        let mut app = app();
        app.image = Image::new(200, 150, image::WHITE).expect("a picture");
        app.run(Command::ZoomActual);
        assert_eq!(
            app.pulled_canvas(Handle::Right, (-400.0, 0.0)),
            Rect::new(0, 0, 1, 150)
        );
        assert_eq!(
            app.pulled_canvas(Handle::Bottom, (0.0, -400.0)),
            Rect::new(0, 0, 200, 1)
        );
        assert_eq!(
            app.pulled_canvas(Handle::BottomRight, (2.0e9, 2.0e9)),
            Rect::new(0, 0, image::MAX_DIMENSION, image::MAX_DIMENSION)
        );
        assert_eq!(
            app.pulled_canvas(Handle::TopLeft, (-2.0e9, -2.0e9)),
            Rect::new(
                200 - image::MAX_DIMENSION,
                150 - image::MAX_DIMENSION,
                image::MAX_DIMENSION,
                image::MAX_DIMENSION
            )
        );
        // A canvas that many pixels is more than Paint holds altogether, and
        // saying so is what happens rather than a picture appearing.
        app.recanvas_to(Rect::new(0, 0, image::MAX_DIMENSION, image::MAX_DIMENSION));
        assert_eq!((app.image.width(), app.image.height()), (200, 150));
        assert!(app.status.is_trouble());
    }

    #[test]
    fn every_tool_has_a_key_and_every_command_a_shortcut_that_reaches_it() {
        let mut app = app();
        for tool in Tool::ALL {
            app.key(&key(tool.shortcut(), false));
            assert_eq!(
                app.tool, tool,
                "{:?} is not reached by its own letter",
                tool
            );
        }
        app.key(&key('a', true));
        assert_eq!(app.selection, Some(app.image.bounds()));
        app.key(&key('r', true));
        assert!(matches!(
            app.dialog.as_ref().map(|dialog| dialog.panel),
            Some(Panel::Resize)
        ));
        app.key(&named(Key::Escape));
        app.key(&key('v', true));
        assert!(app
            .effects
            .contains(&Effect::RequestPaste(app.paste_context())));
        // The shape toggle has a key of its own, because a short window has no
        // room to draw its button.
        assert!(!app.settings.filled);
        app.key(&key('x', false));
        assert!(app.settings.filled);
        app.key(&key('x', false));
        assert!(!app.settings.filled);
        app.settings.size = SIZES[0];
        app.key(&key(']', false));
        assert_eq!(app.settings.size, SIZES[1]);
        app.key(&key('[', false));
        app.key(&key('[', false));
        assert_eq!(app.settings.size, SIZES[0], "and it stops at the smallest");
    }

    #[test]
    fn what_a_command_cannot_do_it_does_not_offer() {
        let mut app = app();
        assert!(!app.enabled(Command::Undo));
        assert!(!app.enabled(Command::Crop));
        assert!(!app.enabled(Command::Cut));
        app.selection = Some(Rect::new(0, 0, 10, 10));
        assert!(app.enabled(Command::Crop) && app.enabled(Command::Cut));
        app.selection = None;
        app.run(Command::Crop);
        assert_eq!(
            (app.image.width(), app.image.height()),
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
    }

    #[test]
    fn history_counts_a_known_mask_once_for_each_step_even_when_shared() {
        let mut app = app();
        app.image = Image::new(4, 3, BLUE).unwrap();
        app.image.set(1, 1, RED);
        let mask = Arc::new(app.image.flood_area(1, 1, 0).unwrap());
        assert_eq!(mask.bytes(), 12);
        assert_eq!(app.image.bytes(), 48);
        app.selection = Some(mask.bounds());
        app.shape = Some(mask.clone());
        app.remember_now();
        assert_eq!(app.history.bytes(), 60);
        app.remember_now();
        assert_eq!(
            app.history.bytes(),
            120,
            "shared membership counts once per retained step"
        );
        assert!(app
            .history
            .retained()
            .all(|step| Arc::ptr_eq(step.shape.as_ref().unwrap(), &mask)));
    }

    #[test]
    fn retracting_a_flipped_irregular_lift_restores_its_mask_for_copy() {
        for undo in [false, true] {
            for retain_origin in [false, true] {
                let mut app = app();
                app.image = Image::new(16, 16, BLUE).unwrap();
                for (x, y) in [(4, 4), (5, 4), (4, 5)] {
                    app.image.set(x, y, RED);
                }
                app.choose_tool(Tool::Select);
                app.settings.selecting = Selecting::Shape;
                click(&mut app, 4, 4);
                let mask = app.shape.clone().unwrap();
                app.run(Command::Copy);
                let original = offered(&app);
                assert_eq!(original.pixel(1, 1), image::TRANSPARENT);
                app.run(Command::FlipAcross);
                assert!(app.floating.as_ref().unwrap().lifted.is_some());
                if !retain_origin {
                    app.floating.as_mut().unwrap().origin = None;
                }
                if undo {
                    app.run(Command::Undo);
                } else {
                    app.key(&named(Key::Escape));
                }
                assert!(Arc::ptr_eq(app.shape.as_ref().unwrap(), &mask));
                app.run(Command::Copy);
                assert!(
                    offered(&app) == original,
                    "only the original irregular pixels are copied"
                );
            }
        }
    }

    fn same_shape(a: &FloodArea, b: &FloodArea) -> bool {
        a.parts() == b.parts()
    }

    #[test]
    fn a_recovered_lifted_shape_keeps_its_exact_membership() {
        for flip in [false, true] {
            for put_back in [false, true] {
                let mut app = app();
                app.image = Image::new(16, 16, BLUE).unwrap();
                for (x, y) in [(4, 4), (5, 4), (4, 5)] {
                    app.image.set(x, y, RED);
                }
                app.choose_tool(Tool::Select);
                app.settings.selecting = Selecting::Shape;
                click(&mut app, 4, 4);
                let mask = app.shape.clone().unwrap();
                app.run(Command::Copy);
                let original = offered(&app);
                if flip {
                    app.run(Command::FlipAcross);
                } else {
                    assert!(app.lift_selection(mask.bounds()));
                }
                app.floating.as_mut().unwrap().x += 6;
                let carried = app.shape.clone();
                let bytes = app.recovery_copy().encode().unwrap();

                let mut recovered = super::tests::app();
                recovered.recover(&document::Recovery {
                    name: "moved".into(),
                    path: None,
                    bytes,
                });
                assert!(recovered.floating.as_ref().unwrap().lifted.is_some());
                match (&carried, &recovered.shape) {
                    (Some(carried), Some(shape)) => assert!(same_shape(carried, shape)),
                    (None, None) => assert!(flip, "only a turned piece carries no shape"),
                    _ => panic!("the carried shape changed"),
                }
                if put_back {
                    recovered.key(&named(Key::Escape));
                } else {
                    recovered.run(Command::Undo);
                }
                assert!(recovered.floating.is_none());
                assert!(same_shape(recovered.shape.as_ref().unwrap(), &mask));
                assert_eq!(recovered.selection, Some(mask.bounds()));
                recovered.run(Command::Copy);
                assert!(
                    offered(&recovered) == original,
                    "only the original irregular pixels are copied"
                );
            }
        }
    }

    #[test]
    fn a_legacy_recovered_lift_comes_back_as_its_box() {
        let mut app = app();
        app.image = Image::new(16, 16, BLUE).unwrap();
        app.image.set(4, 4, RED);
        app.image.set(5, 4, RED);
        app.choose_tool(Tool::Select);
        app.settings.selecting = Selecting::Shape;
        click(&mut app, 4, 4);
        let area = app.shape.as_ref().unwrap().bounds();
        assert!(app.lift_selection(area));
        let mut copy = app.recovery_copy();
        copy.shape = None;
        copy.origin_shape = None;
        let bytes = copy.encode().unwrap();
        let mut recovered = super::tests::app();
        recovered.recover(&document::Recovery {
            name: "older".into(),
            path: None,
            bytes,
        });
        recovered.key(&named(Key::Escape));
        // Nothing invents the shape an older copy never held.
        assert!(recovered.shape.is_none());
        assert_eq!(recovered.selection, Some(area));
    }

    #[test]
    fn the_history_does_not_grow_without_end() {
        let mut app = app();
        app.image = Image::new(64, 64, image::WHITE).expect("a small picture");
        for step in 0..MAX_HISTORY_STEPS + 10 {
            app.remember_now();
            app.image.set(step as i32 % 64, 0, RED);
        }
        assert!(
            app.history.undo_steps() <= MAX_HISTORY_STEPS + 1,
            "{}",
            app.history.undo_steps()
        );
        assert!(app.history.bytes() <= MAX_HISTORY_BYTES);
    }

    #[test]
    fn a_colour_is_named_the_way_somebody_would_write_it_down() {
        assert_eq!(colour_name(0xff2e_3440), "#2e3440");
        assert_eq!(colour_name(image::TRANSPARENT), "nothing at all");
    }

    #[test]
    fn pointing_at_the_window_answers_what_stands_there() {
        let app = app();
        let layout = app.layout();
        let button = layout.commands[0].1;
        assert_eq!(
            app.target_at(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0),
            Some(Target::Command(layout.commands[0].0))
        );
        let inside = middle(&app);
        assert_eq!(app.target_at(inside.0, inside.1), Some(Target::Picture));
        assert_eq!(
            app.target_at(-4.0, 10.0),
            None,
            "outside the window, nothing"
        );
        assert_eq!(
            app.target_at(
                f64::from(layout.status.x) + 1.0,
                f64::from(layout.status.y) + 1.0
            ),
            None,
            "the status line itself is not a control"
        );
    }

    fn rest_on(app: &mut App, area: Rect) {
        app.pointer_moved(
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
    }

    #[test]
    fn a_button_is_named_only_once_the_pointer_has_stopped_on_it() {
        let mut app = app();
        let (tool, brush) = *app
            .layout()
            .tools
            .iter()
            .find(|(tool, _)| *tool == Tool::Brush)
            .expect("the brush has a button");
        rest_on(&mut app, brush);
        app.tick(1_000);
        assert_eq!(
            app.tip(),
            None,
            "a pointer arriving is not a pointer resting"
        );
        app.redraw = false;
        app.tick(1_000 + TIP_DELAY_MS - 1);
        assert_eq!(app.tip(), None, "and it is not answered a moment early");
        assert!(!app.redraw, "nor is anything redrawn for saying nothing");
        app.tick(1_000 + TIP_DELAY_MS);
        let tip = app.tip().expect("a pointer that has stopped is answered");
        assert!(app.redraw, "the window has to be repainted to show it");
        assert_eq!(tip.anchor, brush);
        assert_eq!(tip.name, format!("{} (B)", tool.label()));
        assert_eq!(tip.detail, tool.hint());

        let (_, eraser) = *app
            .layout()
            .tools
            .iter()
            .find(|(tool, _)| *tool == Tool::Eraser)
            .expect("the eraser has a button");
        rest_on(&mut app, eraser);
        app.tick(2_000);
        assert_eq!(app.tip(), None);
        app.tick(2_000 + TIP_DELAY_MS);
        assert_eq!(
            app.tip().expect("the next button is answered too").anchor,
            eraser
        );

        let middle = middle(&app);
        app.pointer_moved(middle.0, middle.1);
        app.tick(3_000);
        assert_eq!(app.tip(), None, "the picture is not a button");
        app.pointer_left();
        app.tick(9_000);
        assert_eq!(app.tip(), None);
    }

    #[test]
    fn nothing_is_named_while_somebody_is_in_the_middle_of_doing_it() {
        let mut app = app();
        let (_, button) = app.layout().commands[0];
        rest_on(&mut app, button);
        app.tick(0);
        app.tick(TIP_DELAY_MS);
        assert!(app.tip().is_some(), "a rested pointer is answered");

        app.pointer_pressed(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0, false);
        app.tick(TIP_DELAY_MS * 2);
        assert_eq!(app.tip(), None);
        app.pointer_released(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0, 0);

        // A panel takes the whole window, so nothing behind it is named.
        app.run(Command::Resize);
        rest_on(&mut app, button);
        app.tick(10_000);
        app.tick(10_000 + TIP_DELAY_MS);
        assert_eq!(app.tip(), None, "a button behind a panel is not offered");
    }

    #[test]
    fn every_control_that_is_named_says_something_a_person_can_use() {
        // What each of these says is the words the buttons used to carry, so
        // none of them may be empty and every one has to name a real box.
        let mut app = app();
        let layout = app.layout();
        let mut targets: Vec<Target> = layout
            .commands
            .iter()
            .chain(layout.zoom.iter())
            .map(|(command, _)| Target::Command(*command))
            .collect();
        targets.extend(layout.tools.iter().map(|(tool, _)| Target::Tool(*tool)));
        targets.extend(layout.sizes.iter().map(|(size, _)| Target::Size(*size)));
        targets.push(Target::Filled);
        for target in targets {
            let area = layout.area_of(target).expect("the control has a box");
            rest_on(&mut app, area);
            assert_eq!(app.hover, Some(target), "{target:?} is not where it says");
            app.tick(0);
            app.tick(TIP_DELAY_MS);
            let tip = app
                .tip()
                .unwrap_or_else(|| panic!("{target:?} says nothing"));
            assert_eq!(tip.anchor, area);
            assert!(!tip.name.is_empty(), "{target:?} has no name");
            assert!(tip.detail.len() > tip.name.len(), "{target:?}: {tip:?}");
        }
        let filled = layout.area_of(Target::Filled).expect("a toggle");
        rest_on(&mut app, filled);
        app.tick(20_000);
        app.tick(20_000 + TIP_DELAY_MS);
        let outlined = app.tip().expect("the toggle is named");
        app.settings.filled = true;
        let now_filled = app.tip().expect("and named the other way round too");
        assert_ne!(outlined.name, now_filled.name);
        assert_ne!(outlined.detail, now_filled.detail);
    }

    #[test]
    fn dragging_from_inside_a_selection_carries_that_part_of_the_picture_about() {
        let mut app = app();
        app.secondary = BLUE;
        app.settings.colour = RED;
        app.image
            .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
            .unwrap();
        app.choose_tool(Tool::Select);
        app.selection = Some(Rect::new(100, 100, 40, 40));
        press(&mut app, 110, 110);
        moved(&mut app, 130, 130);

        let floating = app.floating.as_ref().expect("the selection was lifted");
        assert_eq!((floating.x, floating.y), (120, 120));
        assert_eq!(floating.image.pixel(5, 5), RED, "it carried its pixels");
        assert_eq!(
            floating.lifted,
            Some(Rect::new(100, 100, 40, 40)),
            "and it knows where it came from"
        );
        assert_eq!(
            app.image.pixel(105, 105),
            BLUE,
            "what it was lifted off is the second colour"
        );
        release(&mut app, 130, 130);

        app.key(&named(Key::Enter));
        assert!(app.floating.is_none());
        assert_eq!(app.image.pixel(125, 125), RED);
        assert_eq!(app.image.pixel(105, 105), BLUE);
    }

    fn piece_handle(app: &App, which: Handle) -> (f64, f64) {
        let piece = app.piece().expect("there is a piece to pull");
        let area = app
            .placement()
            .piece_handles(piece)
            .into_iter()
            .find(|(handle, _)| *handle == which)
            .map(|(_, area)| area)
            .expect("the handle is laid out");
        (
            f64::from(area.x) + f64::from(area.width) / 2.0,
            f64::from(area.y) + f64::from(area.height) / 2.0,
        )
    }

    #[test]
    fn a_flip_turns_over_what_floats_or_is_selected_and_otherwise_the_whole_picture() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 10, 10);
        let mut pasted = Image::new(4, 2, RED).expect("a picture");
        pasted
            .fill(Rect::new(2, 0, 2, 2), BLUE, image::Paint::Replace)
            .unwrap();
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        app.run(Command::FlipAcross);
        let floating = app.floating.as_ref().expect("it still floats");
        assert_eq!(floating.image.pixel(0, 0), BLUE);
        assert_eq!(floating.image.pixel(3, 0), RED);
        let corner = (floating.x, floating.y);
        app.key(&named(Key::Enter));
        assert_eq!(app.image.pixel(corner.0, corner.1), BLUE);

        app.image
            .fill(Rect::new(100, 100, 10, 5), RED, image::Paint::Replace)
            .unwrap();
        app.image
            .fill(Rect::new(100, 105, 10, 5), BLUE, image::Paint::Replace)
            .unwrap();
        app.choose_tool(Tool::Select);
        app.selection = Some(Rect::new(100, 100, 10, 10));
        app.key(&key('u', true));
        assert!(app.floating.is_some(), "the turned selection floats");
        app.key(&named(Key::Enter));
        assert_eq!(app.image.pixel(102, 102), BLUE);
        assert_eq!(app.image.pixel(102, 107), RED);
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(102, 102), RED);
        assert_eq!(app.image.pixel(102, 107), BLUE);

        app.selection = None;
        let before = app.image.clone();
        app.key(&key('h', true));
        assert_eq!(app.image, before.flipped(Flip::Across).unwrap());
        app.run(Command::Undo);
        assert_eq!(app.image, before);
    }

    #[test]
    fn pulling_the_handles_of_a_pasted_picture_resizes_it_before_it_lands() {
        let mut app = app();
        app.settings.colour = RED;
        click(&mut app, 10, 10);
        let pasted = Image::new(40, 20, BLUE).expect("a picture");
        app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
        let floating = app.floating.as_mut().expect("it floats");
        (floating.x, floating.y) = (100, 100);
        let zoom = app.placement().zoom();

        let start = piece_handle(&app, Handle::BottomRight);
        assert_eq!(
            app.target_at(start.0, start.1),
            Some(Target::PieceHandle(Handle::BottomRight))
        );
        press_at(&mut app, start);
        release_at(&mut app, (start.0 + 40.0 * zoom, start.1 + 20.0 * zoom));
        let floating = app.floating.as_ref().expect("it still floats");
        assert_eq!(floating.bounds(), Rect::new(100, 100, 80, 40));
        assert_eq!(floating.image.pixel(75, 35), BLUE);

        let start = piece_handle(&app, Handle::Right);
        press_at(&mut app, start);
        release_at(&mut app, (start.0 - 30.0 * zoom, start.1));
        assert_eq!(
            app.floating.as_ref().expect("it floats").bounds(),
            Rect::new(100, 100, 50, 40)
        );

        let start = piece_handle(&app, Handle::TopLeft);
        press_at(&mut app, start);
        release_at(&mut app, (start.0 + 25.0 * zoom, start.1 + 20.0 * zoom));
        assert_eq!(
            app.floating.as_ref().expect("it floats").bounds(),
            Rect::new(125, 120, 25, 20)
        );

        app.key(&named(Key::Enter));
        assert!(app.floating.is_none());
        assert_eq!(app.selection, Some(Rect::new(125, 120, 25, 20)));
        assert_eq!(app.image.pixel(140, 130), BLUE);
        assert_eq!(app.image.pixel(110, 110), image::WHITE);
    }

    #[test]
    fn a_selection_pulled_by_a_handle_is_lifted_and_resized_and_a_click_on_one_changes_nothing() {
        let mut app = app();
        app.secondary = image::WHITE;
        app.image
            .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
            .unwrap();
        app.choose_tool(Tool::Select);
        app.selection = Some(Rect::new(100, 100, 40, 40));
        let before = app.image.clone();
        let zoom = app.placement().zoom();

        let corner = piece_handle(&app, Handle::BottomRight);
        click_at(&mut app, corner);
        assert!(app.floating.is_none(), "a click on a handle lifted it");
        assert_eq!(app.image, before);
        assert_eq!(app.selection, Some(Rect::new(100, 100, 40, 40)));

        press_at(&mut app, corner);
        release_at(&mut app, (corner.0 + 40.0 * zoom, corner.1 + 40.0 * zoom));
        let floating = app.floating.as_ref().expect("it was lifted");
        assert_eq!(floating.bounds(), Rect::new(100, 100, 80, 80));
        app.key(&named(Key::Enter));
        assert_eq!(app.image.pixel(170, 170), RED);
        app.run(Command::Undo);
        assert_eq!(app.image, before, "one undo takes the whole resize back");

        // A piece shown smaller than a handle keeps its corners, but has no
        // room halfway along a side for more; and another tool in hand
        // leaves a selection without any.
        let tiny: Vec<Handle> = app
            .placement()
            .piece_handles(Rect::new(100, 100, 3, 3))
            .into_iter()
            .map(|(handle, _)| handle)
            .collect();
        assert_eq!(
            tiny,
            [
                Handle::TopLeft,
                Handle::TopRight,
                Handle::BottomLeft,
                Handle::BottomRight
            ]
        );
        app.selection = Some(Rect::new(100, 100, 40, 40));
        app.choose_tool(Tool::Brush);
        assert_eq!(app.piece(), None);
    }

    #[test]
    fn a_piece_keeps_a_pixel_however_far_it_is_pulled_and_a_corner_keeps_its_proportions() {
        let from = Rect::new(10, 10, 40, 20);
        assert_eq!(pulled_piece(Handle::BottomRight, from, (0.0, 0.0)), from);
        assert_eq!(
            pulled_piece(Handle::TopLeft, from, (20.0, 10.0)),
            Rect::new(30, 20, 20, 10)
        );
        let pulled = pulled_piece(Handle::BottomRight, from, (40.0, 0.0));
        assert_eq!(pulled.width, pulled.height * 2);
        assert_eq!((pulled.x, pulled.y), (10, 10));
        assert_eq!(
            pulled_piece(Handle::Bottom, from, (3.0, 5.0)),
            Rect::new(10, 10, 40, 25)
        );
        assert_eq!(
            pulled_piece(Handle::Left, from, (100.0, 7.0)),
            Rect::new(49, 10, 1, 20)
        );
        let tiny = pulled_piece(Handle::BottomRight, from, (-500.0, -500.0));
        assert!(tiny.width >= 1 && tiny.height >= 1, "{tiny:?}");
    }

    #[test]
    fn resizing_and_finishing_a_scaled_piece_keep_faint_straight_colour() {
        for colour in [0x0140_0000, 0x8001_0000] {
            let original = Image::new(2, 1, colour).unwrap();
            let mut app = app();
            app.image = original.clone();
            app.resize_to(1, 1);
            assert_eq!(app.image.pixel(0, 0), colour);
            app.floating = Some(plain_floating(original.clone(), 0, 0));
            assert!(app.scale_floating(&original, original.bounds(), Rect::new(0, 0, 1, 1), true));
            assert_eq!(app.floating.as_ref().unwrap().image.pixel(0, 0), colour);
        }
    }

    #[test]
    fn a_large_piece_follows_the_pointer_sampled_and_lands_resampled() {
        let mut app = app();
        let mut original = Image::new(600, 500, RED).expect("a large piece");
        original
            .fill(Rect::new(0, 0, 300, 500), BLUE, image::Paint::Replace)
            .unwrap();
        let from = original.bounds();
        app.floating = Some(plain_floating(original.clone(), 0, 0));
        let area = Rect::new(0, 0, 610, 505);
        assert!(app.scale_floating(&original, from, area, false));
        assert_eq!(
            app.floating.as_ref().expect("it floats").image,
            original.sampled(610, 505).expect("sampled")
        );
        assert!(app.scale_floating(&original, from, area, true));
        assert_eq!(
            app.floating.as_ref().expect("it floats").image,
            original.resampled(610, 505).expect("resampled")
        );
    }

    #[test]
    fn a_click_inside_a_selection_keeps_it_rather_than_dropping_it() {
        let mut app = app();
        app.choose_tool(Tool::Select);
        let chosen = Rect::new(100, 100, 60, 60);
        app.selection = Some(chosen);
        let before = app.image.clone();
        click(&mut app, 120, 120);
        assert_eq!(app.selection, Some(chosen), "the selection was dropped");
        assert!(app.floating.is_none(), "a click alone lifted the picture");
        assert_eq!(app.image, before, "a click alone changed the picture");
        click(&mut app, 300, 300);
        assert_eq!(app.selection, None);
    }

    #[test]
    fn a_shape_chosen_with_one_click_moves_and_copies_without_the_box_round_it() {
        const SKY: u32 = 0xff40_80c0;
        const SEA: u32 = 0xff20_4060;
        let mut app = app();
        app.image
            .fill(Rect::new(0, 0, 800, 350), SKY, image::Paint::Replace)
            .unwrap();
        app.image
            .fill(Rect::new(0, 350, 800, 250), SEA, image::Paint::Replace)
            .unwrap();
        app.image
            .ellipse(
                Rect::new(300, 200, 100, 100),
                0.0,
                0.0,
                RED,
                image::Paint::Over,
            )
            .unwrap();
        let select = app
            .layout()
            .area_of(Target::Tool(Tool::Select))
            .expect("a select button");
        click_at(&mut app, centre_of(select));
        let layout = app.layout();
        let (_, shape) = *layout
            .selecting
            .iter()
            .find(|(selecting, _)| *selecting == Selecting::Shape)
            .expect("shapes are offered");
        assert!(layout.tolerances.iter().all(|(_, area)| area.y > shape.y));
        click_at(&mut app, centre_of(shape));
        assert_eq!(app.settings.selecting, Selecting::Shape);
        assert!(
            app.status.text().contains("shapes"),
            "{}",
            app.status.text()
        );

        click(&mut app, 350, 250);
        let chosen = app.selection.expect("the disc was chosen");
        assert!(chosen.holds_pixel(301, 250) && chosen.holds_pixel(398, 250));
        assert!(!chosen.holds_pixel(296, 250) && !chosen.holds_pixel(350, 304));
        assert!(app.chosen_shape().is_some());
        assert!(app.floating.is_none(), "a click alone lifted the disc");

        app.run(Command::Copy);
        let copied = offered(&app);
        assert_eq!(
            copied.pixel(0, 0),
            image::TRANSPARENT,
            "a corner of sky came too"
        );
        assert_eq!(copied.pixel(copied.width() / 2, copied.height() / 2), RED);

        press(&mut app, 350, 250);
        moved(&mut app, 350, 350);
        release(&mut app, 350, 450);
        app.key(&named(Key::Enter));
        assert!(app.floating.is_none());
        assert_eq!(
            app.image.pixel(350, 250),
            image::WHITE,
            "the hole is the second colour"
        );
        assert_eq!(
            app.image.pixel(303, 203),
            SKY,
            "the corners of its box went with it"
        );
        assert_eq!(app.image.pixel(350, 450), RED);
        assert_eq!(
            app.image.pixel(303, 403),
            SEA,
            "it brought sky down with it"
        );
        assert_eq!(app.selection, Some(chosen.offset(0, 200)));
        assert!(app.chosen_shape().is_some());

        let moved_shape = app.shape.clone().expect("moved mask");
        app.run(Command::Undo);
        assert_eq!(app.selection, Some(chosen));
        let restored = app.shape.clone().expect("original mask");
        assert!(!Arc::ptr_eq(&restored, &moved_shape));
        assert!(app.chosen_shape().expect("restored shape").share(350, 250) > 0);
        app.run(Command::Copy);
        assert_eq!(offered(&app).pixel(0, 0), image::TRANSPARENT);
        app.run(Command::Redo);
        assert_eq!(app.selection, Some(chosen.offset(0, 200)));
        assert!(Arc::ptr_eq(app.shape.as_ref().unwrap(), &moved_shape));
        app.run(Command::Undo);
        for command in [Command::Delete, Command::Cut] {
            let before = app.image.clone();
            app.run(command);
            if command == Command::Cut {
                assert_eq!(app.image, before, "Cut waits for publication");
                let Some(Effect::OfferClipboard(id, bytes)) = app.effects.pop() else {
                    panic!("Cut offered its captured picture");
                };
                let copied = formats::decode(&bytes).expect("the offered picture");
                assert_eq!(copied.pixel(0, 0), image::TRANSPARENT);
                assert_eq!(copied.pixel(copied.width() / 2, copied.height() / 2), RED);
                app.clipboard_offered(id, true);
            }
            assert_eq!(app.image.pixel(303, 203), SKY);
            assert_eq!(app.image.pixel(350, 250), image::WHITE);
            app.run(Command::Undo);
            assert!(app.chosen_shape().is_some());
        }
        app.remember_now();
        assert!(Arc::ptr_eq(
            app.history.newest().unwrap().shape.as_ref().unwrap(),
            &restored
        ));
        assert_eq!(
            restored.bytes(),
            (app.image.width() * app.image.height()) as usize
        );

        let (_, boxed) = *app
            .layout()
            .selecting
            .iter()
            .find(|(selecting, _)| *selecting == Selecting::Box)
            .expect("boxes are offered");
        click_at(&mut app, centre_of(boxed));
        press(&mut app, 500, 100);
        moved(&mut app, 550, 120);
        release(&mut app, 600, 150);
        assert!(app.selection.is_some());
        assert!(app.chosen_shape().is_none());
        assert!(app.shape.is_none(), "a box must release the previous mask");
    }

    #[test]
    fn transparent_shape_clear_cut_and_move_erase_only_the_shape() {
        for command in [Some(Command::Delete), Some(Command::Cut), None] {
            let mut app = app();
            app.image = Image::new(80, 80, BLUE).unwrap();
            app.image
                .ellipse(Rect::new(10, 10, 20, 20), 0.0, 0.0, RED, image::Paint::Over)
                .unwrap();
            app.secondary = image::TRANSPARENT;
            app.settings.tolerance = 0;
            app.choose_tool(Tool::Select);
            app.settings.selecting = Selecting::Shape;
            app.choose_shape((20, 20));
            app.drag = None;
            let original = app.image.clone();
            if let Some(command) = command {
                app.run(command);
                if command == Command::Cut {
                    assert_eq!(app.image, original, "Cut waits for publication");
                    let Some(Effect::OfferClipboard(id, bytes)) = app.effects.pop() else {
                        panic!("Cut offered its captured picture");
                    };
                    let copied = formats::decode(&bytes).expect("the offered picture");
                    assert_eq!(copied.pixel(0, 0), image::TRANSPARENT);
                    assert_eq!(copied.pixel(copied.width() / 2, copied.height() / 2), RED);
                    app.clipboard_offered(id, true);
                }
            } else {
                press(&mut app, 20, 20);
                moved(&mut app, 45, 45);
                release(&mut app, 45, 45);
                app.key(&named(Key::Escape));
                assert_eq!(app.image, original);
                press(&mut app, 20, 20);
                moved(&mut app, 45, 45);
                release(&mut app, 45, 45);
                app.key(&named(Key::Enter));
                assert_eq!(app.image.pixel(45, 45), RED);
            }
            assert_eq!(app.image.pixel(20, 20), image::TRANSPARENT);
            assert_eq!(app.image.pixel(10, 10), BLUE);
            app.run(Command::Undo);
            assert_eq!(app.image, original);
        }
    }

    #[test]
    fn a_lifted_selection_goes_back_where_it_came_from_hole_and_all() {
        let put_back = |take_it_back: &dyn Fn(&mut App)| {
            let mut app = app();
            app.secondary = BLUE;
            app.image
                .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
                .unwrap();
            app.choose_tool(Tool::Select);
            app.selection = Some(Rect::new(100, 100, 40, 40));
            let before = app.image.clone();
            press(&mut app, 110, 110);
            moved(&mut app, 200, 200);
            release(&mut app, 200, 200);
            assert!(app.floating.is_some());
            assert_ne!(app.image, before);

            take_it_back(&mut app);
            assert!(app.floating.is_none(), "the lifted picture is still up");
            assert_eq!(app.image, before, "the hole it left was not filled back");
            assert_eq!(
                app.selection,
                Some(Rect::new(100, 100, 40, 40)),
                "and what was chosen is chosen again"
            );
        };
        put_back(&|app| app.key(&named(Key::Escape)));
        put_back(&|app| app.run(Command::Undo));
    }

    #[test]
    fn a_whole_move_is_one_step_of_the_history_rather_than_two() {
        let mut app = app();
        app.secondary = BLUE;
        app.image
            .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
            .unwrap();
        app.choose_tool(Tool::Select);
        app.selection = Some(Rect::new(100, 100, 40, 40));
        let before = app.image.clone();

        press(&mut app, 110, 110);
        moved(&mut app, 210, 210);
        release(&mut app, 210, 210);
        app.key(&named(Key::Enter));
        assert!(app.floating.is_none());
        assert_eq!(app.image.pixel(205, 205), RED, "it did not land");
        assert_eq!(app.image.pixel(105, 105), BLUE, "it left no hole behind");

        // One undo takes the whole move back. Two steps would put back a
        // picture with a hole in it and nothing to fill it — a picture nobody
        // ever saw.
        app.run(Command::Undo);
        assert_eq!(app.image, before, "one undo did not take the move back");
    }

    #[test]
    fn the_wheel_zooms_on_its_own_and_the_held_wheel_pushes_the_picture_about() {
        let mut app = app();
        let over = middle(&app);
        event_at(&mut app, over, &motion());
        let started_at = app.placement().zoom();

        let held = app.placement().image_point(over.0, over.1);
        event_at(&mut app, over, &wheel(0, -1));
        let larger = app.placement().zoom();
        assert!(
            (larger - started_at * zoom_pan::STEP).abs() < 1.0e-9,
            "{started_at} did not grow a step to {larger}"
        );
        let now = app.placement().window_point(held.0, held.1);
        assert!((now.0 - over.0).abs() < 1.0e-6, "{over:?} {now:?}");
        assert_eq!(app.status.text(), "Showing at 120%");
        event_at(&mut app, over, &wheel(0, 1));
        assert!(
            (app.placement().zoom() - started_at).abs() < 1.0e-9,
            "and back"
        );

        let tools = app.layout().tools[0].1;
        let elsewhere = (f64::from(tools.x) + 2.0, f64::from(tools.y) + 2.0);
        event_at(&mut app, elsewhere, &wheel(0, -1));
        assert!((app.placement().zoom() - started_at).abs() < 1.0e-9);

        // Middle-drag pans regardless of tool/pointer when the image exceeds the window; ZoomFit
        // before ZoomActual centers it so it can pan in every direction.
        app.image = Image::new(4_000, 3_000, image::WHITE).expect("a large picture");
        app.run(Command::ZoomFit);
        app.run(Command::ZoomActual);
        app.choose_tool(Tool::Brush);
        let before = app.image.clone();
        let pan = app.placement().origin();
        let grip = middle(&app);
        event_at(&mut app, grip, &button_down(BTN_MIDDLE));
        assert!(app.view.is_held());
        let to = (grip.0 + 40.0, grip.1 + 25.0);
        event_at(&mut app, to, &motion());
        assert_eq!(app.view.cursor(), Some(CursorShape::Grabbing));
        event_at(&mut app, to, &button_up(BTN_MIDDLE));
        assert!(!app.view.is_held());
        assert_eq!(app.view.cursor(), None);
        let moved_to = app.placement().origin();
        assert!(
            (moved_to.0 - pan.0 - 40.0).abs() < 1.0e-6,
            "{pan:?} {moved_to:?}"
        );
        assert!(
            (moved_to.1 - pan.1 - 25.0).abs() < 1.0e-6,
            "{pan:?} {moved_to:?}"
        );
        assert_eq!(app.image, before, "pushing the picture about drew on it");

        event_at(&mut app, to, &wheel(1, 0));
        let tilted = app.placement().origin();
        assert!(
            (tilted.0 - moved_to.0 + zoom_pan::WHEEL_PAN).abs() < 1.0e-6,
            "{moved_to:?} {tilted:?}"
        );
        assert_eq!(app.placement().zoom(), 1.0, "and does not zoom");
    }

    #[test]
    fn two_fingers_push_the_picture_about_and_zoom_it_with_control_held() {
        let mut app = app();
        app.image = Image::new(4_000, 3_000, image::WHITE).expect("a large picture");
        app.run(Command::ZoomActual);
        let over = middle(&app);
        let before = app.placement().origin();
        event_at(&mut app, over, &fingers(-30.0, 20.0));
        let after = app.placement().origin();
        assert!(
            (after.0 - before.0 - 30.0).abs() < 1.0e-6
                && (after.1 - before.1 + 20.0).abs() < 1.0e-6,
            "{before:?} {after:?}"
        );
        assert_eq!(app.placement().zoom(), 1.0, "two fingers alone never zoom");

        let held = app.placement().image_point(over.0, over.1);
        app.pointer_event(
            over,
            &fingers(0.0, -zoom_pan::TOUCHPAD_NOTCH),
            with_control(),
        );
        assert!((app.placement().zoom() - zoom_pan::STEP).abs() < 1.0e-9);
        let now = app.placement().window_point(held.0, held.1);
        assert!(
            (now.0 - over.0).abs() < 1.0e-6 && (now.1 - over.1).abs() < 1.0e-6,
            "{over:?} {now:?}"
        );
    }

    #[test]
    fn a_pinch_zooms_about_where_the_fingers_came_down() {
        let mut app = app();
        app.image = Image::new(4_000, 3_000, image::WHITE).expect("a large picture");
        app.run(Command::ZoomActual);
        let area = app.layout().canvas;
        let at = (f64::from(area.x) + 200.0, f64::from(area.y) + 150.0);
        let held = app.placement().image_point(at.0, at.1);
        app.pinch(&Pinch::Began { at });
        app.pinch(&Pinch::Moved {
            scale: 2.0,
            moved: (0.0, 0.0),
        });
        app.pinch(&Pinch::Ended { cancelled: false });
        let placement = app.placement();
        assert_eq!(placement.zoom(), 2.0);
        let now = placement.window_point(held.0, held.1);
        assert!(
            (now.0 - at.0).abs() < 1.0e-6 && (now.1 - at.1).abs() < 1.0e-6,
            "{at:?} {now:?}"
        );
        assert_eq!(app.status.text(), "Showing at 200%");

        app.pinch(&Pinch::Began { at });
        app.pinch(&Pinch::Moved {
            scale: 0.5,
            moved: (0.0, 0.0),
        });
        app.pinch(&Pinch::Ended { cancelled: true });
        assert_eq!(app.placement().zoom(), 2.0);
    }

    #[test]
    fn the_fill_tolerance_is_chosen_beside_the_tools_and_is_what_a_fill_uses() {
        let mut window = app();
        assert!(window.layout().tolerances.is_empty());
        window.choose_tool(Tool::Fill);
        let offered: Vec<u32> = window
            .layout()
            .tolerances
            .iter()
            .map(|(tolerance, _)| *tolerance)
            .collect();
        assert_eq!(offered, crate::tool::TOLERANCES.to_vec());
        let (wide, button) = *window
            .layout()
            .tolerances
            .last()
            .expect("the widest tolerance has a button");
        click_at(
            &mut window,
            (f64::from(button.x) + 2.0, f64::from(button.y) + 2.0),
        );
        assert_eq!(window.settings.tolerance, wide);
        assert!(window.status.text().contains('%'));

        let nearly = 0xfff4_f4f4;
        let try_fill = |tolerance: u32| {
            let mut app = app();
            app.settings.tolerance = tolerance;
            app.settings.colour = RED;
            app.image.set(200, 200, nearly);
            app.choose_tool(Tool::Fill);
            click(&mut app, 100, 100);
            app.image.pixel(200, 200)
        };
        assert_eq!(try_fill(wide), RED, "a wide tolerance crossed it");
        assert_ne!(try_fill(0), RED, "and none at all did not");
    }
    type RegionRequests = HeldWork<RegionJob, Result<RegionReply, crate::messages::Notice>>;
    fn held_regions(app: &mut App) -> RegionRequests {
        hold_work(&mut app.region_work)
    }
    #[track_caller]
    fn finish_region(requests: &RegionRequests, app: &mut App) -> RegionJob {
        let mut pending = requests.borrow_mut();
        assert!(!pending.is_empty(), "admitted region");
        let (job, send) = pending.remove(0);
        drop(pending);
        send.send(work_region(job.clone())).ok().unwrap();
        app.tick(0);
        job
    }

    #[test]
    fn a_pending_fill_leaves_input_live_and_rejects_a_newer_edit() {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 100, 100);
        assert!(app.region_busy(Tool::Fill));
        assert!(!app.can_undo());
        assert_eq!(app.image.pixel(100, 100), image::WHITE);
        app.run(Command::ZoomIn);
        assert!(app.placement().zoom() > 1.0);
        app.choose_tool(Tool::Brush);
        app.image.set(0, 0, BLUE);
        app.touched();
        finish_region(&requests, &mut app);
        assert_eq!(app.image.pixel(0, 0), BLUE);
        assert_eq!(app.image.pixel(100, 100), image::WHITE);
        assert!(!app.can_undo());
    }

    #[test]
    fn no_op_fills_admit_no_worker_and_change_no_history_or_dirty_state() {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.tolerance = 0;
        for colour in [image::WHITE, image::TRANSPARENT] {
            app.settings.colour = colour;
            click(&mut app, 100, 100);
            assert!(requests.borrow().is_empty());
            assert!(!app.has_unsaved_work());
            assert!(!app.can_undo());
        }
    }

    #[test]
    fn one_completed_fill_has_one_undo_and_a_new_document_retires_the_next() {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        let before = app.image.clone();
        click(&mut app, 100, 100);
        finish_region(&requests, &mut app);
        assert_eq!(app.image.pixel(0, 0), RED);
        app.run(Command::Undo);
        assert_eq!(app.image, before);
        assert!(!app.can_undo());
        click(&mut app, 100, 100);
        app.new_picture();
        let new = app.image.clone();
        finish_region(&requests, &mut app);
        assert_eq!(app.image, new);
    }

    #[test]
    fn a_gradient_reuses_its_area_keeps_only_the_latest_endpoint_and_has_one_undo() {
        let mut app = app();
        app.image = Image::new(30, 20, image::WHITE).unwrap();
        app.run(Command::ZoomFit);
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Gradient);
        app.settings.colour = RED;
        app.secondary = BLUE;
        let before = app.image.clone();
        let start = at(&app, 1, 1);
        app.begin_picture_drag(start.0, start.1, false);
        for x in [5, 10, 15] {
            let end = at(&app, x, 1);
            app.continue_drag(end.0, end.1);
        }
        let end = at(&app, 25, 1);
        app.finish_drag(end.0, end.1);
        assert_eq!(requests.borrow().len(), 1, "only one admitted worker");
        let first = finish_region(&requests, &mut app);
        assert_eq!(app.image, before, "the superseded preview never lands");
        assert_eq!(
            requests.borrow().len(),
            1,
            "only the newest waiting endpoint survives"
        );
        let cached = first.area.lock().unwrap().as_ref().unwrap().clone();
        let last = finish_region(&requests, &mut app);
        assert!(matches!(
            last.operation,
            RegionOperation::Gradient { finished: true, .. }
        ));
        assert!(Arc::ptr_eq(
            &cached,
            last.area.lock().unwrap().as_ref().unwrap()
        ));
        assert_ne!(app.image, before);
        assert!(
            app.region_area.lock().unwrap().is_none(),
            "transient area freed after completion"
        );
        app.run(Command::Undo);
        assert_eq!(app.image, before);
        assert!(!app.can_undo());
    }

    #[test]
    fn translucent_gradient_previews_and_release_apply_once_to_the_original_picture() {
        let mut app = app();
        app.image = Image::new(8, 3, 0x8030_4050).unwrap();
        app.run(Command::ZoomFit);
        app.choose_tool(Tool::Gradient);
        app.settings.colour = 0x40ff_0000;
        app.secondary = 0x8000_ff00;
        let base = app.image.clone();
        let requests = held_regions(&mut app);
        let from = at(&app, 0, 1);
        let first = at(&app, 3, 1);
        let last = at(&app, 7, 1);
        app.begin_picture_drag(from.0, from.1, false);
        finish_region(&requests, &mut app);
        app.continue_drag(first.0, first.1);
        finish_region(&requests, &mut app);
        let preview = app.image.clone();
        assert!(preview != base);
        app.continue_drag(last.0, last.1);
        finish_region(&requests, &mut app);
        app.finish_drag(last.0, last.1);
        let job = finish_region(&requests, &mut app);
        let RegionOperation::Gradient {
            from,
            to,
            colours,
            tolerance,
            finished,
        } = job.operation
        else {
            panic!("final gradient");
        };
        assert!(finished);
        let area = base
            .flood_area(from.0.floor() as i32, from.1.floor() as i32, tolerance)
            .unwrap();
        let mut expected = base.clone();
        expected.gradient(&area, from, to, colours.0, colours.1);
        assert!(
            app.image == expected,
            "previews never accumulate alpha or colour on one another"
        );
        assert_eq!(app.history.bytes(), base.bytes());
        app.run(Command::Undo);
        assert!(app.image == base);
    }

    #[test]
    fn shape_discovery_remembers_motion_and_release_before_the_area_arrives() {
        let mut app = app();
        app.image = Image::new(30, 20, image::WHITE).unwrap();
        app.image
            .fill(Rect::new(2, 2, 6, 6), RED, image::Paint::Replace)
            .unwrap();
        app.run(Command::ZoomFit);
        app.choose_tool(Tool::Select);
        app.settings.selecting = Selecting::Shape;
        let requests = held_regions(&mut app);
        let from = at(&app, 3, 3);
        let to = at(&app, 15, 12);
        app.begin_picture_drag(from.0, from.1, false);
        app.continue_drag(to.0, to.1);
        app.finish_drag(to.0, to.1);
        finish_region(&requests, &mut app);
        assert!(app.drag.is_none());
        let floating = app.floating.as_ref().unwrap();
        assert_eq!((floating.x, floating.y), (14, 11));
        app.settle_floating().expect("it lands");
        assert!(app.chosen_shape().is_some());
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(3, 3), RED);
    }

    #[test]
    fn a_failed_or_disconnected_fill_keeps_the_picture_and_history() {
        for disconnect in [false, true] {
            let mut app = app();
            let requests = held_regions(&mut app);
            app.choose_tool(Tool::Fill);
            app.settings.colour = RED;
            let before = app.image.clone();
            click(&mut app, 100, 100);
            let (_, send) = requests.borrow_mut().remove(0);
            if disconnect {
                drop(send);
            } else {
                send.send(Err("no room for the fill".into())).ok().unwrap();
            }
            app.tick(0);
            assert_eq!(app.image, before);
            assert!(!app.can_undo());
            assert!(!app.has_unsaved_work());
            assert!(app.status.is_trouble());
        }
    }

    #[test]
    fn save_on_the_way_to_close_waits_for_the_requested_fill() {
        let scratch = Directory::new("paint-pending-fill-save");
        let path = scratch.path.join("kept.png");
        let mut app = app();
        let requests = held_regions(&mut app);
        app.document.opened(&path);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 100, 100);
        app.request_close();
        let step = app.document.answer(document::Unsaved::Save);
        app.carry_out(step);
        assert!(app.effects.is_empty());
        assert!(!path.exists());
        finish_region(&requests, &mut app);
        assert_eq!(formats::read(&path).unwrap().pixel(0, 0), RED);
        assert_eq!(app.effects, [Effect::Exit]);
    }

    #[test]
    fn escape_cancels_a_pending_gradient_and_late_success_cannot_land() {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Gradient);
        app.settings.colour = RED;
        let before = app.image.clone();
        let start = at(&app, 100, 100);
        app.begin_picture_drag(start.0, start.1, false);
        assert!(app.run_window_command(301));
        finish_region(&requests, &mut app);
        assert_eq!(app.image, before);
        assert!(!app.has_unsaved_work());
        assert!(!app.can_undo());
    }

    #[test]
    fn replacement_questions_keep_a_pending_fill_until_an_actual_replacement() {
        for action in [Command::New, Command::Open, Command::Paste] {
            let mut app = app();
            let requests = held_regions(&mut app);
            app.choose_tool(Tool::Fill);
            app.settings.colour = RED;
            click(&mut app, 100, 100);
            if action == Command::Paste {
                app.open_path(Path::new("next.png"));
            } else {
                app.run(action);
            }
            assert!(
                app.document.standing(),
                "a pending edit asks before replacement"
            );
            assert!(app.has_unsaved_work());
            let step = app.document.answer(document::Unsaved::Cancel);
            app.carry_out(step);
            finish_region(&requests, &mut app);
            assert_eq!(app.image.pixel(0, 0), RED);
            assert!(app.can_undo());
        }
    }
    #[test]
    fn a_released_fill_survives_a_tool_switch_and_a_nonediting_press() {
        for tool in [Tool::Select, Tool::Picker] {
            let mut app = app();
            let requests = held_regions(&mut app);
            app.choose_tool(Tool::Fill);
            app.settings.colour = RED;
            click(&mut app, 100, 100);
            app.choose_tool(tool);
            click(&mut app, 200, 200);
            finish_region(&requests, &mut app);
            assert_eq!(app.image.pixel(0, 0), RED);
            assert!(app.has_unsaved_work());
        }
    }
    #[test]
    fn a_shape_selection_press_waits_for_the_released_fill_without_cancelling_it() {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 100, 100);
        app.choose_tool(Tool::Select);
        app.settings.selecting = Selecting::Shape;
        click(&mut app, 200, 200);
        assert_eq!(requests.borrow().len(), 1, "the fill retains its worker");
        finish_region(&requests, &mut app);
        assert_eq!(app.image.pixel(0, 0), RED);
        finish_region(&requests, &mut app);
        assert!(app.chosen_shape().is_some());
        assert!(app.drag.is_none());
        assert_eq!(app.history.retained().count(), 1);
    }

    #[test]
    fn a_finished_gradient_survives_a_tool_switch() {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Gradient);
        app.settings.colour = RED;
        let start = at(&app, 100, 100);
        let end = at(&app, 200, 100);
        app.begin_picture_drag(start.0, start.1, false);
        app.finish_drag(end.0, end.1);
        app.choose_tool(Tool::Picker);
        finish_region(&requests, &mut app);
        finish_region(&requests, &mut app);
        assert_ne!(app.image.pixel(100, 100), image::WHITE);
        assert!(app.can_undo());
    }
    #[test]
    fn a_stale_gradient_preview_restores_the_original_base() {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Gradient);
        app.settings.colour = RED;
        let base = app.image.clone();
        let start = at(&app, 100, 100);
        app.begin_picture_drag(start.0, start.1, false);
        finish_region(&requests, &mut app);
        assert!(app.image != base);
        let end = at(&app, 200, 100);
        app.continue_drag(end.0, end.1);
        app.document.changed(Instant::now());
        finish_region(&requests, &mut app);
        assert!(app.image == base);
        assert!(app.drag.is_none());
    }
    #[test]
    fn cancelling_region_work_runs_its_deferred_save_on_the_committed_picture() {
        let scratch = Directory::new("paint-cancelled-fill-save");
        let path = scratch.path.join("kept.png");
        let mut app = app();
        let requests = held_regions(&mut app);
        let base = app.image.clone();
        app.document.opened(&path);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 100, 100);
        app.run(Command::Save);
        assert!(!path.exists());
        app.run(Command::Undo);
        assert!(formats::read(&path).unwrap() == base);
        finish_region(&requests, &mut app);
        assert!(app.image == base);
    }

    fn hold_reads(app: &mut App) -> HeldWork<ReadJob, Result<ReadReply, String>> {
        let requests: HeldWork<ReadJob, Result<ReadReply, String>> = Default::default();
        let captured = requests.clone();
        app.reads.executor = Box::new(move |job| {
            let (send, receive) = std::sync::mpsc::channel();
            captured.borrow_mut().push((job, send));
            seeddesk_app_storage::saved::ReadTask::from_receiver(receive)
        });
        requests
    }

    fn read_reply(
        job: ReadJob,
        result: Result<Image, crate::messages::Notice>,
    ) -> Result<ReadReply, String> {
        Ok(ReadReply {
            path: job.path,
            receipt: job.receipt,
            missing: false,
            result,
        })
    }

    #[test]
    fn a_withheld_open_keeps_input_live_and_a_later_edit_rejects_its_result() {
        let mut app = app();
        let requests = hold_reads(&mut app);
        let before = app.image.clone();
        app.open_file_now(Path::new("first.png"));
        assert!(app.picture_io_pending());
        app.run(Command::ZoomIn);
        app.image.set(0, 0, 0xff12_3456);
        app.document.changed(Instant::now());
        let (job, send) = requests.borrow_mut().remove(0);
        send.send(read_reply(job, Ok(Image::new(2, 2, image::WHITE).unwrap())))
            .unwrap();
        app.tick(0);
        assert_eq!(
            (app.image.width(), app.image.height()),
            (before.width(), before.height())
        );
        assert_eq!(app.image.pixel(0, 0), 0xff12_3456);
        assert!(app.document.path().is_none());
    }

    #[test]
    fn a_new_document_and_newer_open_each_retire_an_older_open() {
        let mut app = app();
        let requests = hold_reads(&mut app);
        app.open_file_now(Path::new("old.png"));
        assert!(app.opening());
        app.run(Command::New);
        assert!(!app.opening());
        let (job, send) = requests.borrow_mut().remove(0);
        assert!(send
            .send(read_reply(job, Err("old failure".into())))
            .is_err());
        app.tick(0);
        assert!(!app.status.text().contains("old failure"));
        app.open_file_now(Path::new("first.png"));
        app.open_file_now(Path::new("newest.png"));
        assert_eq!(
            requests.borrow().len(),
            2,
            "the newer read starts while the older one is withheld"
        );
        let (job, send) = requests.borrow_mut().remove(1);
        send.send(read_reply(job, Ok(Image::new(3, 4, image::WHITE).unwrap())))
            .unwrap();
        app.tick(0);
        assert_eq!((app.image.width(), app.image.height()), (3, 4));
        assert_eq!(app.document.path(), Some(Path::new("newest.png")));
        assert!(
            !app.opening(),
            "a superseded read does not keep the current opening busy"
        );
        let (job, send) = requests.borrow_mut().remove(0);
        assert!(send
            .send(read_reply(job, Ok(Image::new(2, 2, BLUE).unwrap())))
            .is_err());
        app.tick(0);
        assert_eq!((app.image.width(), app.image.height()), (3, 4));
    }

    #[test]
    fn a_ready_orphan_scan_waits_for_the_withheld_launch_read_before_offering_recovery() {
        let mut crashed = app();
        crashed.image.set(0, 0, RED);
        crashed.document.changed(Instant::now());
        crashed.keep_copy_if_due(Instant::now() + std::time::Duration::from_secs(60));
        crashed.document.flush();
        crashed.document.finish_recovery_for_test();
        drop(crashed);
        let mut app = app();
        let requests = hold_reads(&mut app);
        app.open_path(Path::new("launch.png"));
        app.look_for_unsaved_work();
        app.document.finish_recovery_scan_for_test();
        app.tick(0);
        app.document.finish_recovery_load_for_test();
        app.tick(0);
        assert!(app.opening());
        assert!(
            asked(&app).is_none(),
            "launch pathname is still being decided"
        );
        let (job, send) = requests.borrow_mut().remove(0);
        send.send(read_reply(job, Ok(Image::new(2, 2, BLUE).unwrap())))
            .unwrap();
        app.tick(0);
        assert_eq!(app.document.path(), Some(Path::new("launch.png")));
        assert!(
            asked(&app).is_none(),
            "opening a named picture does not offer an unrelated orphan"
        );
        assert_eq!(app.image.pixel(0, 0), BLUE);
    }

    #[test]
    fn a_save_as_answer_is_written_while_the_launch_read_is_withheld() {
        let scratch = Directory::new("paint-save-as-during-launch");
        let path = scratch.path.join("kept.png");
        let mut app = app();
        let (_asked, _explorer) = file_explorer();
        let reads = app.withhold_reads_for_test();
        let before = app.image.clone();
        app.open_path(Path::new("launch.png"));
        app.look_for_unsaved_work();
        app.run(Command::SaveAs);
        answer(&mut app, chose(&path));
        assert!(app.opening(), "the launch read has not answered");
        assert!(formats::read(&path).unwrap() == before);
        assert_eq!(reads.borrow().len(), 1);
        reads.borrow_mut().remove(0)(Image::new(2, 2, BLUE).unwrap());
        app.tick(0);
        assert_eq!(app.image.pixel(0, 0), BLUE);
    }

    #[test]
    fn withheld_resize_keeps_input_live_and_fences_edits_new_documents_and_failures() {
        let mut app = app();
        let requests = hold_work(&mut app.image_work);
        let before = app.image.clone();
        app.resize_to(8193, 1);
        assert!(app.resizing_picture());
        assert_eq!(app.image, before);
        app.run(Command::ZoomIn);
        app.image.set(0, 0, RED);
        app.touched();
        let (_, send) = requests.borrow_mut().remove(0);
        send.send(Ok(Image::new(8193, 1, BLUE).unwrap())).unwrap();
        app.tick(0);
        assert_eq!(app.image.width(), before.width());
        assert_eq!(app.image.pixel(0, 0), RED);
        app.resize_to(8193, 1);
        app.resize_to(8194, 1);
        app.resize_to(8195, 1);
        assert_eq!(requests.borrow().len(), 1);
        let (_, send) = requests.borrow_mut().remove(0);
        send.send(Ok(Image::new(8193, 1, BLUE).unwrap())).unwrap();
        app.tick(0);
        assert_eq!(
            match requests.borrow()[0].0.operation {
                ImageOperation::Resize(w, h) => (w, h),
                _ => unreachable!(),
            },
            (8195, 1)
        );
        let (_, send) = requests.borrow_mut().remove(0);
        send.send(Err(
            "there is not enough memory to resize this picture".into()
        ))
        .unwrap();
        app.tick(0);
        assert_eq!(app.image.pixel(0, 0), RED);
        assert!(app.status.is_trouble());
        app.resize_to(8193, 1);
        app.new_picture();
        let current = app.image.clone();
        let (_, send) = requests.borrow_mut().remove(0);
        send.send(Ok(Image::new(8193, 1, BLUE).unwrap())).unwrap();
        app.tick(0);
        assert_eq!(app.image, current);
    }

    #[test]
    fn a_completed_background_resize_records_exactly_one_history_step() {
        let mut app = app();
        let before = app.image.clone();
        app.resize_to(8193, 1);
        assert_eq!(app.image.width(), 8193);
        assert!(app.has_unsaved_work());
        app.run(Command::Undo);
        assert_eq!(app.image, before);
        assert!(!app.can_undo());
    }
    #[test]
    fn released_resampling_lands_or_saves_its_result_and_survives_moving() {
        for action in 0..4 {
            let directory = Directory::new(&format!("released-scale-{action}"));
            let path = directory.path.join("scaled.png");
            let mut app = app();
            app.image = Image::new(20, 20, image::WHITE).unwrap();
            app.document.opened(&path);
            let original =
                Image::from_argb(2, 2, vec![RED, BLUE, 0x8000_ff00, image::WHITE]).unwrap();
            app.floating = Some(plain_floating(original.clone(), 3, 4));
            let requests = hold_work(&mut app.image_work);
            let area = Rect::new(3, 4, 7, 5);
            app.scale_floating(&original, Rect::new(3, 4, 2, 2), area, true);
            match action {
                0 => {
                    app.run_window_command(300);
                }
                1 => {
                    // This click only lands and samples. Brush click-away replay
                    // has its own exact-pixel and two-step history test below.
                    app.choose_tool(Tool::Picker);
                    let point = at(&app, 18, 18);
                    app.begin_picture_drag(point.0, point.1, false);
                }
                2 => {
                    app.run(Command::Save);
                }
                _ => {
                    app.drag = Some(Drag::Move {
                        grab: (0, 0),
                        lift: None,
                    });
                    let point = at(&app, 8, 9);
                    app.continue_drag(point.0, point.1);
                    app.finish_drag(point.0, point.1);
                    app.settle_floating()
                        .expect("the landing waits for the scale");
                }
            }
            assert!(app.floating.is_some());
            assert!(!app.can_undo());
            let (job, send) = requests.borrow_mut().remove(0);
            assert!(!job.cancel.load(std::sync::atomic::Ordering::Relaxed));
            send.send(work_image(job)).unwrap();
            app.tick(0);
            let resized = original.resampled_until(7, 5, || false).unwrap();
            let mut expected = Image::new(20, 20, image::WHITE).unwrap();
            let (x, y) = if action == 3 { (8, 9) } else { (3, 4) };
            expected.stamp(&resized, x, y).unwrap();
            assert!(
                app.image == expected,
                "released resampling is the image that lands"
            );
            assert!(app.floating.is_none());
            if action == 2 {
                assert!(formats::read(&path).unwrap() == expected);
            }
            assert_eq!(app.history.bytes(), 20 * 20 * 4);
            app.run(Command::Undo);
            assert_eq!(app.image.pixel(x, y), image::WHITE);
            assert!(!app.can_undo());
        }
    }
    type HeldImages = HeldWork<ImageJob, Result<Image, crate::messages::Notice>>;
    fn withheld_scaled_paste(path: &Path) -> (App, Image, Image, HeldImages) {
        let mut app = app();
        app.image = Image::new(20, 20, image::WHITE).unwrap();
        for y in 0..20 {
            for x in 0..20 {
                app.image.set(
                    x,
                    y,
                    0xff00_0000 | ((x as u32 * 10) << 16) | ((y as u32 * 10) << 8),
                );
            }
        }
        let base = app.image.clone();
        app.document.opened(path);
        let piece = Image::from_argb(
            2,
            2,
            vec![image::TRANSPARENT, 0x80ff_0000, BLUE, 0x80ff_ffff],
        )
        .unwrap();
        app.floating = Some(plain_floating(piece.clone(), 3, 4));
        app.tool = Tool::Select;
        let requests = hold_work(&mut app.image_work);
        app.scale_floating(&piece, Rect::new(3, 4, 2, 2), Rect::new(3, 4, 7, 5), true);
        (app, base, piece, requests)
    }
    fn finish_scaled_paste(app: &mut App, requests: &HeldImages) {
        let (job, send) = requests.borrow_mut().remove(0);
        assert!(!job.cancel.load(std::sync::atomic::Ordering::Relaxed));
        send.send(work_image(job)).unwrap();
        app.tick(0);
    }
    #[test]
    fn a_queued_paste_survives_scale_undo_failure_or_a_stale_reply() {
        for why in ["undo", "failure", "stale"] {
            let (mut app, base, _, requests) = withheld_scaled_paste(Path::new("saved.png"));
            let paste = Image::new(2, 3, BLUE).unwrap();
            app.run(Command::Paste);
            app.pasted_image(&formats::encode(&paste).unwrap());
            if why == "undo" {
                app.run(Command::Undo);
                assert!(app.image == base);
            } else if why == "stale" {
                app.document.changed(Instant::now());
            }
            let (job, send) = requests.borrow_mut().remove(0);
            send.send(if why == "failure" {
                Err("not enough memory".into())
            } else {
                work_image(job)
            })
            .unwrap();
            app.tick(0);
            assert!(
                app.floating.as_ref().unwrap().image == paste,
                "the queued paste stays reachable after {why}"
            );
            assert!(app.floating_scale.is_none());
        }
    }

    #[test]
    fn a_pending_scale_flip_keeps_exact_transparency_and_the_picture_beneath() {
        let (mut app, base, piece, requests) = withheld_scaled_paste(Path::new("saved.png"));
        app.run(Command::FlipAcross);
        finish_scaled_paste(&mut app, &requests);
        let flipped = piece
            .resampled_until(7, 5, || false)
            .unwrap()
            .flipped(Flip::Across)
            .unwrap();
        assert!(app.floating.as_ref().unwrap().image == flipped);
        assert!(
            app.image == base,
            "Flip leaves the varied picture underneath unchanged"
        );
        assert_eq!(app.history.retained().count(), 0);
        app.run(Command::Undo);
        assert!(app.floating.is_none());
        assert!(app.image == base);
        assert!(!app.can_undo());
    }
    #[test]
    fn a_pending_scale_save_then_paste_writes_only_the_scaled_piece() {
        let directory = Directory::new("paint-scale-save-then-paste");
        let path = directory.path.join("kept.png");
        let (mut app, mut base, piece, requests) = withheld_scaled_paste(&path);
        let unscaled = base.clone();
        let paste = Image::new(2, 3, BLUE).unwrap();
        app.run(Command::Save);
        app.pasted_image(&formats::encode(&paste).unwrap());
        finish_scaled_paste(&mut app, &requests);
        base.stamp(&piece.resampled_until(7, 5, || false).unwrap(), 3, 4)
            .unwrap();
        assert!(formats::read(&path).unwrap() == base);
        assert!(app.image == base);
        assert!(app.floating.as_ref().unwrap().image == paste);
        assert_eq!(
            app.history.retained().count(),
            2,
            "the scaled landing and the later floating paste are separate steps"
        );
        assert!(
            app.document.unsaved(),
            "the later floating paste still needs saving"
        );
        app.run(Command::Undo);
        assert!(app.floating.is_none());
        assert!(app.image == base, "the saved scaled piece stays put");
        app.run(Command::Undo);
        assert!(app.image == unscaled);
        app.run(Command::Redo);
        assert!(app.image == base && app.floating.is_none());
        app.run(Command::Redo);
        assert!(app.image == base);
        assert!(app.floating.as_ref().unwrap().image == paste);
    }
    #[test]
    fn a_pending_scale_paste_then_copy_lands_and_copies_the_new_paste() {
        let (mut app, mut base, piece, requests) = withheld_scaled_paste(Path::new("saved.png"));
        let paste = Image::new(2, 3, BLUE).unwrap();
        app.pasted_image(&formats::encode(&paste).unwrap());
        app.run(Command::Copy);
        finish_scaled_paste(&mut app, &requests);
        base.stamp(&piece.resampled_until(7, 5, || false).unwrap(), 3, 4)
            .unwrap();
        base.stamp(&paste, 3, 4).unwrap();
        assert!(app.image == base);
        assert!(app.floating.is_none());
        assert!(offered(&app) == paste);
        assert_eq!(app.history.retained().count(), 2);
    }

    #[test]
    fn released_scaling_lands_before_paste_copy_cut_flip_or_a_brush_click() {
        for action in 0..5 {
            let mut app = app();
            app.image = Image::new(20, 20, image::WHITE).unwrap();
            app.document.opened(Path::new("saved.png"));
            let mut original = Image::new(2, 2, RED).unwrap();
            original.set(1, 1, BLUE);
            app.floating = Some(plain_floating(original.clone(), 3, 4));
            app.selection = Some(Rect::new(3, 4, 2, 2));
            let requests = hold_work(&mut app.image_work);
            app.scale_floating(
                &original,
                Rect::new(3, 4, 2, 2),
                Rect::new(3, 4, 7, 5),
                true,
            );
            let paste = Image::new(2, 3, BLUE).unwrap();
            match action {
                0 => app.pasted_image(&formats::encode(&paste).unwrap()),
                1 => app.run(Command::Copy),
                2 => app.run(Command::Cut),
                3 => app.run(Command::FlipAcross),
                _ => {
                    app.choose_tool(Tool::Brush);
                    app.settings.size = 1;
                    app.settings.colour = 0x8000_00ff;
                    let point = at(&app, 17, 17);
                    app.begin_picture_drag(point.0, point.1, false);
                    app.finish_drag(point.0, point.1);
                }
            }
            let (job, send) = requests.borrow_mut().remove(0);
            assert!(!job.cancel.load(std::sync::atomic::Ordering::Relaxed));
            send.send(work_image(job)).unwrap();
            app.tick(0);
            let resized = original.resampled_until(7, 5, || false).unwrap();
            let mut landed = Image::new(20, 20, image::WHITE).unwrap();
            landed.stamp(&resized, 3, 4).unwrap();
            match action {
                0 => {
                    assert!(app.image == landed);
                    assert!(app.floating.as_ref().unwrap().image == paste);
                    assert_eq!(
                        app.history.retained().count(),
                        2,
                        "the scaled landing and the later floating paste are separate steps"
                    );
                    app.run(Command::Undo);
                    assert!(app.floating.is_none());
                    assert!(app.image == landed);
                    app.run(Command::Undo);
                    assert_eq!(app.image.pixel(3, 4), image::WHITE);
                    app.run(Command::Redo);
                    assert!(app.image == landed && app.floating.is_none());
                    app.run(Command::Redo);
                    assert!(app.image == landed);
                    assert!(app.floating.as_ref().unwrap().image == paste);
                }
                1 | 2 => {
                    assert!(offered(&app) == resized);
                    assert!(app.floating.is_none());
                    if action == 1 {
                        assert!(app.image == landed);
                    }
                }
                3 => assert!(
                    app.floating.as_ref().unwrap().image == resized.flipped(Flip::Across).unwrap()
                ),
                _ => {
                    let mut expected = self::app();
                    expected.image = landed.clone();
                    expected.choose_tool(Tool::Brush);
                    expected.settings.size = 1;
                    expected.settings.colour = 0x8000_00ff;
                    click(&mut expected, 17, 17);
                    assert!(
                        app.image == expected.image,
                        "the deferred click draws one translucent dot"
                    );
                    assert_eq!(app.history.retained().count(), 2);
                    app.run(Command::Undo);
                    assert!(app.image == landed);
                }
            }
        }
    }
    #[test]
    fn pasting_during_a_withheld_gradient_restores_the_base_before_floating_and_undo() {
        let mut app = app();
        app.image = Image::new(30, 20, image::WHITE).unwrap();
        app.document.opened(Path::new("saved.png"));
        let base = app.image.clone();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Gradient);
        app.settings.colour = RED;
        let start = at(&app, 4, 4);
        app.begin_picture_drag(start.0, start.1, false);
        finish_region(&requests, &mut app);
        assert!(app.image != base);
        let end = at(&app, 20, 4);
        app.continue_drag(end.0, end.1);
        app.pasted_image(&formats::encode(&Image::new(2, 2, BLUE).unwrap()).unwrap());
        assert!(app.image == base);
        assert!(app.floating.is_some());
        finish_region(&requests, &mut app);
        assert!(app.image == base);
        app.run(Command::Undo);
        assert!(app.image == base);
        assert!(app.floating.is_none());
    }
    #[test]
    fn accepted_fill_and_gradient_land_before_a_later_paste_and_keep_save_order() {
        for tool in [Tool::Fill, Tool::Gradient] {
            for save in [false, true] {
                let directory = Directory::new("paint-region-paste");
                let path = directory.path.join("kept.png");
                let mut app = app();
                app.image = Image::new(30, 20, image::WHITE).unwrap();
                app.document.opened(&path);
                let base = app.image.clone();
                let requests = held_regions(&mut app);
                app.choose_tool(tool);
                app.settings.colour = RED;
                if tool == Tool::Fill {
                    click(&mut app, 4, 4);
                } else {
                    let start = at(&app, 4, 4);
                    let end = at(&app, 20, 4);
                    app.begin_picture_drag(start.0, start.1, false);
                    app.finish_drag(end.0, end.1);
                }
                assert!(app.region_accepted);
                if save {
                    app.run(Command::Save);
                }
                let paste = Image::new(2, 3, BLUE).unwrap();
                app.pasted_image(&formats::encode(&paste).unwrap());
                assert!(
                    app.floating.is_none(),
                    "the accepted region result comes first"
                );
                finish_region(&requests, &mut app);
                if tool == Tool::Gradient {
                    finish_region(&requests, &mut app);
                }
                let committed = app.image.clone();
                assert!(committed != base);
                assert_eq!(
                    app.history.retained().count(),
                    2,
                    "the accepted region and the later floating paste are separate steps"
                );
                assert!(app.floating.as_ref().unwrap().image == paste);
                if save {
                    assert!(formats::read(&path).unwrap() == committed);
                    assert!(app.document.unsaved());
                }
                app.run(Command::Undo);
                assert!(app.floating.is_none());
                assert!(app.image == committed);
                app.run(Command::Undo);
                assert!(app.image == base);
                app.run(Command::Redo);
                assert!(app.image == committed && app.floating.is_none());
                app.run(Command::Redo);
                assert!(app.image == committed);
                assert!(app.floating.as_ref().unwrap().image == paste);
            }
        }
    }

    #[test]
    fn a_resize_reply_during_a_gradient_cannot_accept_work_without_a_job_or_spin() {
        for next in ["paste", "fill", "gradient"] {
            let mut app = app();
            app.image = Image::new(30, 20, image::WHITE).unwrap();
            app.document.opened(Path::new("saved.png"));
            let regions = held_regions(&mut app);
            let images = hold_work(&mut app.image_work);
            app.resize_to(31, 20);
            app.choose_tool(Tool::Gradient);
            app.settings.colour = RED;
            let start = at(&app, 4, 4);
            let end = at(&app, 20, 4);
            app.begin_picture_drag(start.0, start.1, false);
            app.continue_drag(end.0, end.1);
            let (job, send) = images.borrow_mut().remove(0);
            send.send(work_image(job)).unwrap();
            app.tick(0);
            let resized = app.image.clone();
            assert_eq!(resized.width(), 31);
            app.finish_drag(end.0, end.1);
            assert!(
                !app.region_accepted,
                "release with no job accepts no region edit"
            );
            if next == "paste" {
                let paste = Image::new(2, 3, BLUE).unwrap();
                app.pasted_image(&formats::encode(&paste).unwrap());
                app.tick(0);
                assert!(app.floating.as_ref().unwrap().image == paste);
                assert!(app.image == resized);
            } else {
                let tool = if next == "fill" {
                    Tool::Fill
                } else {
                    Tool::Gradient
                };
                app.choose_tool(tool);
                let start = at(&app, 4, 4);
                let end = at(&app, 20, 4);
                app.begin_picture_drag(start.0, start.1, false);
                app.finish_drag(end.0, end.1);
                app.tick(0);
                assert!(app.region_accepted);
                finish_region(&regions, &mut app); // the cancelled older job
                finish_region(&regions, &mut app); // the current edit
                assert!(app.image != resized);
                assert!(!app.region_accepted);
            }
        }
    }
    #[test]
    fn a_region_continuation_requeued_without_work_gets_one_turn_per_poll() {
        let mut app = app();
        app.region_accepted = true;
        app.region_cancel = None;
        app.after_region
            .push_back(AfterRegion::Paste(Image::new(2, 3, BLUE).unwrap()));
        app.poll_region_work();
        assert_eq!(app.after_region.len(), 1);
        assert!(!app.polling_regions);
        app.region_accepted = false;
        app.poll_region_work();
        assert!(app.after_region.is_empty());
        assert_eq!(app.image.pixel(0, 0), BLUE);
    }
    #[test]
    fn a_queued_paste_survives_undo_of_a_withheld_fill() {
        let mut app = app();
        app.document.opened(Path::new("saved.png"));
        let base = app.image.clone();
        let regions = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 4, 4);
        app.run(Command::Paste);
        let paste = Image::new(2, 3, BLUE).unwrap();
        app.pasted_image(&formats::encode(&paste).unwrap());
        app.run(Command::Undo);
        assert!(app.floating.as_ref().unwrap().image == paste);
        assert!(app.image == base);
        finish_region(&regions, &mut app);
        assert!(app.floating.as_ref().unwrap().image == paste);
        assert!(app.image == base);
    }

    #[test]
    fn two_quick_fill_clicks_commit_in_order_as_two_history_steps() {
        let mut app = app();
        app.image = Image::new(10, 4, image::WHITE).unwrap();
        for y in 0..4 {
            app.image.set(5, y, BLUE);
        }
        let base = app.image.clone();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 2, 2);
        app.settings.colour = 0xff00_ff00;
        click(&mut app, 8, 2);
        assert_eq!(requests.borrow().len(), 1);
        finish_region(&requests, &mut app);
        assert_eq!(app.image.pixel(2, 2), RED);
        assert_eq!(app.image.pixel(8, 2), image::WHITE);
        finish_region(&requests, &mut app);
        assert_eq!(app.image.pixel(8, 2), 0xff00_ff00);
        assert_eq!(app.history.retained().count(), 2);
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(2, 2), RED);
        assert_eq!(app.image.pixel(8, 2), image::WHITE);
        app.run(Command::Undo);
        assert!(app.image == base);
    }

    #[test]
    fn a_click_beyond_one_million_pixels_keeps_the_representable_coordinate() {
        let mut app = app();
        app.image = Image::new(1_000_100, 1, image::WHITE).unwrap();
        app.run(Command::ZoomFit);
        app.choose_tool(Tool::Select);
        let point = at(&app, 1_000_050, 0);
        assert_eq!(app.placement().pixel(point.0, point.1), (1_000_050, 0));
        app.begin_picture_drag(point.0, point.1, false);
        assert!(matches!(
            app.drag,
            Some(Drag::Select {
                start: (1_000_050, 0)
            })
        ));
    }
}

#[cfg(test)]
#[path = "paste_tests.rs"]
mod paste_tests;

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
#[path = "transaction_tests.rs"]
mod transaction_tests;

#[cfg(test)]
#[path = "memory_tests.rs"]
mod memory_tests;
