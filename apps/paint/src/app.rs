//! `App` holds all Paint state and handles input via plain methods returning `Effect`s so tests run
//! headless without a window.
//! Compositor async clipboard round-trips live in `crate::main`, and hit-test `Layout`s come from
//! `crate::view`.

#[path = "tablet.rs"]
mod tablet;

#[path = "asking.rs"]
mod asking;

#[path = "export_dialog.rs"]
pub mod export_dialog;

#[path = "lettering.rs"]
pub mod lettering;

use seeddesk_app_services::regional;
#[path = "qr_review.rs"]
pub mod qr_review;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use seeddesk_app_documents::document::{self, Flow};
use seeddesk_app_services::files;
use seeddesk_app_storage::homes as places;
use seeddesk_app_ui::clipboard::{PrepareFailure, PreparedContent, PICTURE};
pub use seeddesk_app_widgets::colour_picker::swatch::name as colour_name;
use seeddesk_app_widgets::colour_picker::{opaque, Picker};
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::field_input::{Host, View};
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_widgets::number_field::{self, NumberField};
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_app_widgets::undo::{Applied, Direction, History};
use seeddesk_app_widgets::zoom_pan::{self, Extent, Placed, ZoomPan};
use seeddesk_app_widgets::{theme, tooltip};
use seeddesk_app_window::shell::{CursorShape, Pinch, PointerEventKind, BTN_LEFT, BTN_RIGHT};
use seeddesk_ui::appearance::{hex_rgb, parse_rgb};
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldModifiers};

use crate::art::Icon;
use crate::callout::Callout;
use crate::commands::WindowCommand;
use crate::formats;
use crate::geom::Rect;
use crate::history::StepImage;
use crate::image::{self, Flip, FloodArea, Image};
use crate::inspect::WidgetSource;
use crate::messages::{self, Notice};
use crate::repaint::Repaint;
use crate::saves::{self, DiskSignature, Seen};
use crate::text::Text;
#[cfg(test)]
use crate::tool::spray_amount_name;
use crate::tool::{
    tilt_name, tolerance_percent, with_opacity, Dashes, Edge, Selecting, Settings, Stroke, Tool,
    CALLOUT_SIZES, SIZES, TEXT_SIZES,
};
use crate::view::{Layout, Placement, FIT, PICTURE_VIEW};
use export_dialog::{ExportDraft, Matte};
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

/// Undo limits: a step of an edit inside a box keeps that box, and one of the whole picture keeps
/// all of it, so 192 MiB bounds whole pictures while 40 steps prevent hundreds of tiny-edit
/// entries.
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
    0xff00_8080, // theme-ratchet: content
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
    /// Take note of which press asked for this copy, while it is still the latest.
    IntendCopy(u64),
    /// Put the picture copied under this number on the clipboard ([`App::take_prepared_copy`]).
    OfferClipboard(u64),
    /// Resolve the still-current reviewed text immediately before publication.
    OfferQrCopy(crate::qr::CopyTarget),
    RequestPaste(u64),
    /// Close the window after there is no unsaved work, or after the person
    /// explicitly chose to discard it.
    Exit,
}

/// What File Explorer is asked a file for besides opening and saving.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileChoice {
    JpegExport(Box<export_dialog::Request>),
}
type DocumentStep = document::Step<FileChoice>;

/// How often the window looks in on work under way whose result cannot wake
/// it ([`App::wait`]).
pub const WORK_POLL: std::time::Duration = std::time::Duration::from_millis(50);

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
    /// How far a box's corners are rounded, which each press takes one further.
    Corners,
    Bold,
    /// The box behind the words.
    Backed,
    CalloutSize(i32),
    /// Has the next callout numbered 1 again.
    RestartCallouts,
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
    /// The frame round the words being typed, which drags them about.
    WordsFrame,
    Field(usize),
    Confirm,
    Cancel,
    Keep,
    Scale(i32),
    /// One of the qualities the export panel offers ready made.
    Quality(u8),
    /// What an exported picture lies on where it is see-through.
    Matte(Matte),
    /// The button beside a failed export on the status line that writes the
    /// picture to that file again, bound to that failure's own number.
    RetryExport(u64),
    DismissExport(u64),
}

impl Target {
    pub const fn is_column_control(self) -> bool {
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
                | Self::Corners
                | Self::Bold
                | Self::Backed
                | Self::CalloutSize(_)
                | Self::RestartCallouts
        )
    }

    /// Whether this is somewhere a tool reaches the picture, or the room and the handles round it.
    const fn is_on_canvas(self) -> bool {
        matches!(
            self,
            Self::Picture
                | Self::Canvas
                | Self::Handle(_)
                | Self::PieceHandle(_)
                | Self::WordsFrame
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
                    | Self::Quality(_)
                    | Self::Matte(_)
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

impl Command {
    /// Toolbar buttons in priority order: narrow windows drop items from the tail, so common
    /// actions lead and key-bound file commands sit last.
    pub const BAR: [Self; 14] = [
        Self::Paste,
        Self::Copy,
        Self::Cut,
        Self::Undo,
        Self::Redo,
        Self::Crop,
        Self::Resize,
        Self::Pixelate,
        Self::FlipAcross,
        Self::FlipDown,
        Self::New,
        Self::Open,
        Self::Save,
        Self::Print,
    ];

    pub const ZOOM: [Self; 4] = [Self::ZoomOut, Self::ZoomActual, Self::ZoomIn, Self::ZoomFit];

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
                "Write a copy of the picture as a JPEG file. JPEG is lossy: the copy is smaller but loses a little detail, and you choose how much. The picture you are working on stays as it is."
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

    /// Returns `None` for commands whose button the shared toolbar draws from the command table or
    /// that have none, and for `ZoomActual` (whose button shows the live zoom instead).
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
    /// Where the preview shown now may differ from that.
    drawn: Rect,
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

/// The angles Shift holds a line, a gradient and a polygon's side to.
const ANGLE_STEP: f64 = std::f64::consts::PI / 12.0;

/// `to` brought onto the nearest direction Shift allows from `from`, as far along it as the
/// pointer has come that way.
fn snapped(from: (f64, f64), to: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = dx.hypot(dy);
    if length <= f64::EPSILON {
        return to;
    }
    let angle = dy.atan2(dx);
    let held = (angle / ANGLE_STEP).round() * ANGLE_STEP;
    let reach = length * (angle - held).cos();
    (
        reach.mul_add(held.cos(), from.0),
        reach.mul_add(held.sin(), from.1),
    )
}

fn snapped_pixel(from: (i32, i32), to: (i32, i32)) -> (i32, i32) {
    let wide = |at: (i32, i32)| (f64::from(at.0), f64::from(at.1));
    let held = snapped(wide(from), wide(to));
    let most = f64::from(image::MAX_DIMENSION);
    let whole = |at: f64| at.round().clamp(-most, most) as i32;
    (whole(held.0), whole(held.1))
}

/// The corner opposite `from` of the square a drag to `to` pulls out with Shift held: as wide and
/// as tall as the longer of the two, on the side of `from` the pointer is, and no larger than
/// `within` has room for there.
fn squared(from: (i32, i32), to: (i32, i32), within: Rect) -> (i32, i32) {
    let side = |from: i32, to: i32, near: i32, far: i32| {
        let by = i64::from(to) - i64::from(from);
        let (way, room) = if by < 0 {
            (-1, i64::from(from) - i64::from(near))
        } else {
            (1, i64::from(far) - 1 - i64::from(from))
        };
        (way, by.abs(), room.max(0))
    };
    let across = side(from.0, to.0, within.x, within.right());
    let down = side(from.1, to.1, within.y, within.bottom());
    let length = across.1.max(down.1).min(across.2).min(down.2);
    (
        (i64::from(from.0) + across.0 * length) as i32,
        (i64::from(from.1) + down.0 * length) as i32,
    )
}

/// Everywhere a shape may be pulled out to, which is well past any picture's edge.
const EVERYWHERE: Rect = Rect::new(
    -image::MAX_DIMENSION,
    -image::MAX_DIMENSION,
    i32::MAX,
    i32::MAX,
);

/// Moves the dragged side/corner with opposite anchor fixed. Corners preserve aspect ratio and
/// edges pull one way only; `turned` (Shift) makes it the other way about, an edge then growing the
/// piece evenly to both sides of its middle.
/// Clamped to `1..=image::MAX_DIMENSION` and intentionally never flips when pulled past the far
/// side.
fn pulled_piece(handle: Handle, from: Rect, moved: (f64, f64), turned: bool) -> Rect {
    let (across, down) = handle.pull();
    let longest = f64::from(image::MAX_DIMENSION);
    let wide = f64::from(from.width.max(1));
    let high = f64::from(from.height.max(1));
    let mut width = f64::from(across).mul_add(moved.0, wide).clamp(1.0, longest);
    let mut height = f64::from(down).mul_add(moved.1, high).clamp(1.0, longest);
    let corner = across != 0 && down != 0;
    if corner != turned {
        let factor = if corner {
            width.mul_add(wide, height * high) / wide.mul_add(wide, high * high)
        } else if across != 0 {
            width / wide
        } else {
            height / high
        }
        .clamp(1.0 / wide.min(high), longest / wide.max(high));
        width = wide * factor;
        height = high * factor;
    }
    let width = (width.round() as i32).clamp(1, image::MAX_DIMENSION);
    let height = (height.round() as i32).clamp(1, image::MAX_DIMENSION);
    let placed = |pull: i32, near: i32, far: i32, length: i32| match pull {
        -1 => far - length,
        0 => near + (far - near - length) / 2,
        _ => near,
    };
    Rect::new(
        placed(across, from.x, from.right(), width),
        placed(down, from.y, from.bottom(), height),
        width,
        height,
    )
}

#[derive(Clone, Debug)]
struct Step {
    image: StepImage,
    selection: Option<Rect>,
    shape: Option<Arc<FloodArea>>,
    floating: Option<Floating>,
    /// The picture as it stood before the pasted picture now floating above
    /// it arrived, so undoing the paste is an ordinary step Redo can follow.
    before_paste: bool,
    /// The number the next callout had before this step and the one it had after it, for a step
    /// that changed that: undoing and redoing it take the count with them.
    callouts: Option<(u32, u32)>,
}

#[derive(Clone, Debug)]
pub struct DeferredDrag {
    start: (f64, f64),
    at: (f64, f64),
    /// Where the pointer went, and whether Shift was held there.
    points: Vec<((f64, f64), bool)>,
    held: TextFieldModifiers,
    secondary: bool,
    tool: Tool,
    settings: Settings,
    secondary_colour: u32,
    released: bool,
}
impl DeferredDrag {
    fn record_point(&mut self, x: f64, y: f64, shift: bool) {
        if self.at != (x, y) {
            self.points.push(((x, y), shift));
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
        /// The corner or end it reaches now, held by Shift where that is down.
        end: (i32, i32),
        base: Image,
        /// Where the shape shown now may differ from that.
        drawn: Rect,
        settings: Settings,
    },
    /// Stamping a callout, and pointing it at something while it is pulled on. `base` and `drawn`
    /// are as a shape's.
    Callout {
        mark: Callout,
        base: Image,
        drawn: Rect,
        settings: Settings,
    },
    /// Carrying the words being typed about by their frame, taken hold of so far from their place.
    Words {
        grab: (i32, i32),
    },
    /// Taking the colour under the pointer for as long as it is held.
    Pick {
        secondary: bool,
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
        /// Whether it has been carried anywhere yet. The work counts as changed when that begins
        /// and when the piece is let go of, rather than at every step between.
        carried: bool,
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

/// Which panel is in front of the picture. **Save changes?** is not one of
/// them: that question is the shared document flow's ([`App::document`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Resize,
    Export,
}

impl Panel {
    pub fn title(self) -> &'static str {
        match self {
            Self::Resize => crate::messages::text("Resize the picture"),
            Self::Export => crate::messages::text("Export JPEG"),
        }
    }

    pub fn confirm(self) -> &'static str {
        match self {
            Self::Resize => crate::messages::text("Resize"),
            Self::Export => crate::messages::text("Export…"),
        }
    }

    pub fn field(self, index: usize) -> &'static str {
        crate::messages::text(match (self, index) {
            (Self::Resize, 0) => "Width",
            (Self::Resize, _) => "Height",
            (Self::Export, _) => "Quality",
        })
    }
}

#[derive(Clone, Debug)]
pub struct Dialog {
    pub panel: Panel,
    pub fields: Vec<NumberField>,
    /// Where the keyboard is in [`Dialog::stops`], whose first places are the fields.
    pub focus: usize,
    /// The size the keyboard is in, or was in last, which the other one follows.
    followed: usize,
    /// Whether a resize keeps the picture's proportions.
    pub keep: bool,
    /// The copy the export panel asks about; nothing on the other panels.
    pub export: Option<ExportDraft>,
}

impl Dialog {
    fn resize(image: &Image) -> Self {
        let mut fields = vec![size_field(image.width()), size_field(image.height())];
        // Typing at once replaces the width rather than adding digits to it.
        fields[0].field_mut().select_all();
        Self {
            panel: Panel::Resize,
            fields,
            focus: 0,
            followed: 0,
            keep: true,
            export: None,
        }
    }

    /// Everything Tab goes round, in the order it stands on the panel.
    pub fn stops(&self) -> Vec<Target> {
        let mut stops: Vec<_> = (0..self.fields.len()).map(Target::Field).collect();
        match &self.export {
            None => {
                stops.push(Target::Keep);
                stops.extend(crate::view::SCALES.map(Target::Scale));
            }
            Some(export) => {
                stops.extend(export_dialog::QUALITIES.map(Target::Quality));
                if export.see_through {
                    stops.extend(Matte::ALL.map(Target::Matte));
                }
            }
        }
        stops.extend([Target::Cancel, Target::Confirm]);
        stops
    }

    /// What the keyboard is on.
    pub fn focused(&self) -> Option<Target> {
        self.stops().get(self.focus).copied()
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
    signature: Option<DiskSignature>,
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
    let (read, signature) = if stopped() {
        (None, None)
    } else {
        read_signed(reached, &job.path, &stopped)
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
        signature,
    }
}

type SignedRead = (Option<Result<Image, Notice>>, Option<DiskSignature>);

/// [`formats::read_at`], and the signature of the very file it read, held open
/// meanwhile so another one taking its name cannot lend its signature.
fn read_signed(reached: &Path, path: &Path, stopped: &impl Fn() -> bool) -> SignedRead {
    use std::os::fd::AsRawFd;
    let Ok(Some(file)) = seeddesk_app_storage::saved::open_regular(reached) else {
        return (formats::read_at(reached, path, stopped), None);
    };
    let signature = match DiskSignature::of(&file, stopped) {
        Ok(None) => return (None, None),
        Ok(signature) => signature,
        Err(_) => None,
    };
    // descriptor-path: in-process this worker reads the file it holds open itself
    let held = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
    (formats::read_at(&held, path, stopped), signature)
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
    /// The person chose to replace whatever another program saved there.
    over: bool,
}
/// A save handed to its worker, which tells here what it found in the way.
struct Writing {
    id: document::SaveId,
    seen: Seen,
    changed: Arc<std::sync::atomic::AtomicBool>,
}
enum AfterScale {
    Land,
    Save(PendingSave),
    Run(Command),
    Rotate(bool),
    Paste(Image),
    Copy(bool),
    Flip(Flip),
    Gesture(DeferredGesture),
}
enum AfterRegion {
    Save(PendingSave),
    Run(Command),
    Paste(Image),
    Gesture(DeferredGesture),
    Shape((i32, i32), u32, ShapeWait),
}
#[derive(Default)]
struct WholeTransform {
    id: u64,
    save: Option<PendingSave>,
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
pub(crate) struct CopyJob {
    id: u64,
    image: Image,
    part: CopyPart,
}
/// The PNG is made ready for the clipboard here too, so that the window only hands it over.
pub(crate) fn work_copy(job: CopyJob) -> Result<PreparedContent, crate::messages::Notice> {
    let part = match &job.part {
        CopyPart::Whole => Ok(job.image.clone()),
        CopyPart::Area(area) => job.image.cropped(*area),
        CopyPart::Shape(shape) => job.image.cut_out(shape),
    };
    let file = part.and_then(|part| formats::encode(&part))?;
    PreparedContent::prepare(vec![(PICTURE, file)]).map_err(|failure| {
        messages::plain(match failure {
            PrepareFailure::OutOfMemory => "There is not enough memory to hold the picture.",
            _ => "The picture could not be copied. Nothing was cut.",
        })
    })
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
    seen: Option<Seen>,
}
#[derive(Debug)]
enum Refreshed {
    Picture(Image, Option<DiskSignature>),
    /// The file is the version this window shows already, as after its own
    /// save, so it was not decoded again.
    Same(DiskSignature),
    Missing,
}
fn work_refresh(job: RefreshJob) -> Result<Refreshed, crate::messages::Notice> {
    if let Some(saves::Found::Same(signature)) = job.seen.as_ref().map(Seen::look) {
        return Ok(Refreshed::Same(signature));
    }
    let path = job.receipt.path();
    match read_signed(path, path, &|| false) {
        (Some(Ok(image)), signature) => Ok(Refreshed::Picture(image, signature)),
        (Some(Err(trouble)), _) if path.exists() => Err(trouble),
        _ => Ok(Refreshed::Missing),
    }
}
/// The file changed while the picture has unsaved work: whether that was
/// another program, whose version a save must not replace unasked.
#[derive(Clone)]
struct LookJob {
    context: u64,
    seen: Seen,
}
fn work_look(job: LookJob) -> saves::Found {
    job.seen.look()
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
pub(crate) struct ImageJob {
    context: u64,
    revision: u64,
    id: u64,
    base: Image,
    operation: ImageOperation,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}
pub(crate) fn work_image(job: ImageJob) -> Result<Image, crate::messages::Notice> {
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
    copy_work: crate::work::Lane<CopyJob, Result<PreparedContent, crate::messages::Notice>>,
    prepared_copy: Option<(u64, PreparedContent)>,
    paste_id: u64,
    paste_work: crate::work::Lane<PasteJob, Result<Image, crate::messages::Notice>>,
    recovery_work:
        crate::work::Lane<RecoveryJob, Result<crate::recovery::Copy, crate::messages::Notice>>,
    followed: Option<PathBuf>,
    follow_generation: u64,
    follow_request: Option<(Option<PathBuf>, u64)>,
    refresh_wanted: bool,
    refresh_work: crate::work::Lane<RefreshJob, Result<Refreshed, crate::messages::Notice>>,
    /// The document's file as this window last saw it.
    seen: Option<Seen>,
    writing: Vec<Writing>,
    look_work: crate::work::Lane<LookJob, saves::Found>,
    /// The change another program made under unsaved work has been told of.
    change_told: bool,
    asked: Option<asking::Asked>,
    save_after_refresh: Option<PendingSave>,
    pub jpeg_export: crate::exports::Exports,
    estimate_work:
        crate::work::Lane<export_dialog::EstimateJob, Result<u64, crate::messages::Notice>>,
    estimate_id: u64,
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
    /// Whether the stroke or shape under way has changed the picture yet.
    drag_drew: bool,
    pen: tablet::Input,
    pub polygon: Option<PolygonDraft>,
    pub lettering: Option<lettering::Lettering>,
    /// What the next callout is numbered.
    pub next_callout: u32,
    picking: Option<Picking>,
    /// The colours mixed in the picker or taken out of the picture lately,
    /// the newest first, which the palette keeps beside its own.
    pub recent: Vec<u32>,
    /// Which place in a full row of recent colours the next one takes.
    recent_next: usize,
    /// The modifiers held now, and whether the space bar is; both are let go of when the
    /// keyboard goes elsewhere.
    modifiers: TextFieldModifiers,
    space_held: bool,
    /// Where the last brush or eraser stroke ended, which Shift and a click carry on from. Gone
    /// once the picture under it is another one.
    last_stroke: Option<(f64, f64)>,
    pub buttons: ButtonInteraction<Target>,
    /// Whether the press being held is the right button, which is what makes
    /// a colour clicked with it the second colour rather than the first.
    press_secondary: bool,
    /// Where the pointer is, in logical window pixels.
    pub pointer: Option<(f64, f64)>,
    pub hover: Option<Target>,
    tip: tooltip::Hover<Target, std::time::Duration>,

    pub dialog: Option<Dialog>,
    pub status: Status,
    presentation_language: seeddesk_app_services::regional::Language,

    history: History<Step>,

    pub effects: Vec<Effect>,
    pub repaint: Repaint,
    /// What the shell's clock said when it last handed the window something, or nothing without
    /// a shell.
    clock: Option<Instant>,
    /// The layout last asked for, and what it was laid out from.
    laid_out: RefCell<Option<(LaidOutFor, Rc<Layout>)>>,
    /// The signs of work under way the window shows.
    busy: Busy,
}

/// Everything a [`Layout`] depends on.
struct LaidOutFor {
    size: (i32, i32),
    tool: Tool,
    scrolled: usize,
    theme: Arc<seeddesk_ui::appearance::theme::Theme>,
    text_size: seeddesk_ui::appearance::TextSize,
}

impl LaidOutFor {
    fn is(&self, other: &Self) -> bool {
        (self.size, self.tool, self.scrolled, self.text_size)
            == (other.size, other.tool, other.scrolled, other.text_size)
            && Arc::ptr_eq(&self.theme, &other.theme)
    }
}

/// Work under way that a turning sign is shown for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Busy {
    opening: bool,
    saving: bool,
    /// Said on the status line: an export, or an edit of the whole picture.
    said: bool,
    /// The tool whose button shows that its work is still being done.
    tool: Option<Tool>,
}

/// What follows the pointer over the picture: the tool's outline, the measures of what is being
/// pulled out, and the pixel the status line reads out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Following {
    mark: Rect,
    badge: Rect,
    read: Option<((i32, i32), u32)>,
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
        self.reword_asked();
        self.repaint.whole();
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
            prepared_copy: None,
            paste_id: 0,
            paste_work: crate::work::Lane::new(work_paste),
            recovery_work: crate::work::Lane::new(work_recovery),
            followed: None,
            follow_generation: 0,
            follow_request: None,
            refresh_wanted: false,
            refresh_work: crate::work::Lane::new(work_refresh),
            seen: None,
            writing: Vec::new(),
            look_work: crate::work::Lane::new(work_look),
            change_told: false,
            asked: None,
            save_after_refresh: None,
            jpeg_export: Default::default(),
            estimate_work: crate::work::Lane::new(export_dialog::work_estimate),
            estimate_id: 0,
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
            drag_drew: false,
            pen: Default::default(),
            polygon: None,
            lettering: None,
            next_callout: 1,
            picking: None,
            recent: Vec::new(),
            recent_next: 0,
            modifiers: TextFieldModifiers::default(),
            space_held: false,
            last_stroke: None,
            buttons: ButtonInteraction::new(),
            press_secondary: false,
            pointer: None,
            hover: None,
            tip: tooltip::Hover::new(),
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
            repaint: Repaint::WHOLE,
            clock: None,
            laid_out: RefCell::new(None),
            busy: Busy::default(),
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
        self.repaint.whole();
    }

    /// The time on the clock of the shell, which hands the window everything that happens.
    pub fn set_clock(&mut self, now: Instant) {
        self.clock = Some(now);
    }

    pub(crate) fn now(&self) -> Instant {
        self.clock.unwrap_or_else(Instant::now)
    }

    /// Where everything stands, laid out again only once something it depends on changed.
    pub fn layout(&self) -> Rc<Layout> {
        let wanted = LaidOutFor {
            size: (self.width, self.height),
            tool: self.tool,
            scrolled: self.column_scroll.offset(),
            theme: seeddesk_ui::appearance::theme::current(),
            text_size: seeddesk_ui::appearance::text_size(),
        };
        let mut laid_out = self.laid_out.borrow_mut();
        if let Some((_, layout)) = laid_out.as_ref().filter(|(had, _)| had.is(&wanted)) {
            return Rc::clone(layout);
        }
        let layout = Rc::new(Layout::scrolled(
            self.width,
            self.height,
            self.tool,
            self.column_scroll,
        ));
        *laid_out = Some((wanted, Rc::clone(&layout)));
        layout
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
        self.document.changed(self.now());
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
                AfterScale::Paste(picture) => self.place_pasted(picture),
                _ => {}
            }
        }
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
        if self.asked.take().is_some() {
            // Closing again gives up what the standing question waited for.
            self.document.cancel_pending_leave();
        }
        self.close_past_exports(Vec::new(), false);
    }

    /// Close, asking first about unsaved work and about every failed export but
    /// those `accepted`. `unasked` says no press of the person's leads here.
    fn close_past_exports(&mut self, accepted: Vec<u64>, unasked: bool) {
        if let Some(transform) = &mut self.whole_transform {
            transform.leave = Some(AfterTransform::Close);
            return;
        }
        if self.jpeg_export.busy() {
            self.close_after_export = true;
            return;
        }
        if self.ask_about_failed_export(accepted, unasked) {
            return;
        }
        if !self.put_down_drafts() {
            return;
        }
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
        self.repaint.whole();
    }

    /// Keep what takes the picture back to `before`, from which it differs inside `area` at most,
    /// as one step, dropping the oldest steps to keep memory usage bounded.
    fn remember_change(&mut self, before: Image, area: Rect) {
        let image = StepImage::taking_back(before, &self.image, area);
        self.record(image);
    }

    fn record(&mut self, image: StepImage) {
        self.record_counting(image, None);
    }

    fn record_counting(&mut self, image: StepImage, callouts: Option<(u32, u32)>) {
        self.history.record(Step {
            image,
            selection: self.selection,
            shape: self.shape.clone(),
            floating: self.floating.clone(),
            before_paste: false,
            callouts,
        });
    }

    fn remember_before_paste(&mut self) {
        self.history.record(Step {
            // The paste floats above the picture, which it has yet to change.
            image: StepImage::unchanged(),
            selection: self.selection,
            shape: self.shape.clone(),
            floating: None,
            before_paste: true,
            callouts: None,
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

    /// Keep the whole picture as it stands, for an edit of all of it.
    fn remember_now(&mut self) {
        self.record(StepImage::Whole(self.image.clone()));
    }

    /// The same before another picture takes this one's place, whose callouts count from 1.
    fn remember_replaced(&mut self) {
        let counted = (self.next_callout, 1);
        self.record_counting(StepImage::Whole(self.image.clone()), Some(counted));
        self.next_callout = 1;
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
            self.repaint.whole();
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
        let Some((mut step, turn)) = self.history.take(direction) else {
            self.report(direction.nothing());
            return;
        };
        if let Err(trouble) = step.image.exchange(&mut self.image) {
            self.history.applied(turn, Applied::Refused(step));
            self.report_trouble(trouble);
            return;
        }
        let said = turn.said();
        let mut left = Step {
            image: step.image,
            selection: self.selection,
            shape: std::mem::replace(&mut self.shape, step.shape),
            floating: std::mem::replace(&mut self.floating, step.floating),
            before_paste: false,
            callouts: step.callouts,
        };
        if let Some((before, after)) = step.callouts {
            self.next_callout = match direction {
                Direction::Undo => before,
                Direction::Redo => after,
            };
        }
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
        self.last_stroke = None;
        if let Some(selection) = self.selection {
            let kept = selection.intersect(self.image.bounds());
            self.qr_source_changed();
            self.selection = (!kept.is_empty()).then_some(kept);
        }
        self.repaint.whole();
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
        self.enabled(command) && !self.standing() && self.dialog.is_none() && !self.qr_open()
    }
    /// Where the shell paints and routes the command toolbar, or nothing
    /// while a modal stands in front of it.
    pub fn shell_toolbar(&self) -> Option<seeddesk_app_documents::commands::ToolbarArea> {
        let modal =
            self.print.active() || self.standing() || self.dialog.is_some() || self.qr_open();
        (!modal).then(|| seeddesk_app_documents::commands::ToolbarArea {
            area: self.layout().toolbar.inset(4),
            icons_only: true,
        })
    }
    pub fn window_commands(&self) -> seeddesk_app_documents::commands::Table<u32> {
        use seeddesk_app_documents::commands::{Command as E, Shortcut};
        use seeddesk_app_drawing::icon::{CommandIcon, Common};
        let mut table = self.command_table().map(|c| WindowCommand::Own(c).id());
        let available = !self.standing() && self.dialog.is_none();
        let export = self.dialog.as_ref().is_some_and(|d| d.export.is_some());
        table.commands.extend(Tool::ALL.into_iter().map(|tool| {
            E::new(
                WindowCommand::Tool(tool).id(),
                tool.label(),
                tool.common_icon(),
            )
            .detail(tool.hint())
            .shortcut(Shortcut::letter(tool.shortcut()))
            .checked(tool == self.tool)
            .enabled(available)
        }));
        let (smaller, larger) = match self.tool {
            Tool::Text => ("Smaller letters", "Larger letters"),
            Tool::Callout => ("Smaller callouts", "Larger callouts"),
            _ => ("Smaller brush", "Larger brush"),
        };
        table.commands.extend(
            [
                E::new(
                    WindowCommand::FilledShapes.id(),
                    messages::text("Filled shapes"),
                    Common::Command(CommandIcon::Fill),
                )
                .shortcut(Shortcut::letter('x'))
                .checked(self.settings.filled),
                E::new(
                    WindowCommand::SwapColours.id(),
                    messages::text("Swap colours"),
                    Common::Command(CommandIcon::Rotate),
                )
                .shortcut(Shortcut::letter('w')),
                E::new(
                    WindowCommand::Smaller.id(),
                    messages::text(smaller),
                    Common::Minus,
                )
                .shortcut(Shortcut::letter('[')),
                E::new(
                    WindowCommand::Larger.id(),
                    messages::text(larger),
                    Common::Plus,
                )
                .shortcut(Shortcut::letter(']')),
            ]
            .map(|c| c.enabled(available)),
        );
        let mut contextual = Vec::new();
        let any_key = |key| Shortcut::named(key).any_modifiers();
        let accept = if export {
            Some("Choose the JPEG file")
        } else if self.dialog.is_some() {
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
                    WindowCommand::Accept.id(),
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
                if export {
                    "Restore entered quality"
                } else {
                    "Restore entered size"
                }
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
                E::new(WindowCommand::Cancel.id(), cancel, Common::Close)
                    .enabled(!self.choosing())
                    .shortcut(any_key(Key::Escape)),
            );
        } else if let Some(entry) = table
            .commands
            .iter_mut()
            .find(|c| c.action == WindowCommand::Own(Command::Deselect).id())
        {
            entry.shortcuts.push(any_key(Key::Escape));
        }
        if self.polygon.is_some() {
            contextual.push(
                E::new(
                    WindowCommand::RemoveCorner.id(),
                    messages::text("Remove last corner"),
                    Common::Delete,
                )
                .enabled(!self.choosing())
                .shortcut(any_key(Key::Backspace))
                .shortcut(any_key(Key::Delete)),
            );
        }
        // Each names the failure it is about, so that an entry left over from an earlier failed
        // export finds nothing to act on.
        if let Some((failure, _)) = crate::view::shown_export_failure(self) {
            let name = crate::view::file_name(&failure.path);
            contextual.push(
                E::new(
                    WindowCommand::retry_export(failure.id).id(),
                    messages::format("Try exporting {name} again", &[("name", &name)]),
                    Common::Command(CommandIcon::Refresh),
                )
                .enabled(available && self.can_retry_jpeg_export(failure.id)),
            );
            contextual.push(
                E::new(
                    WindowCommand::dismiss_export(failure.id).id(),
                    messages::format("Dismiss the failed export of {name}", &[("name", &name)]),
                    Common::Close,
                )
                .enabled(available),
            );
        }
        contextual.extend(table.commands);
        table.commands = contextual;
        let table = seeddesk_app_documents::commands::document(table, &self.document);
        self.with_asked_commands(table)
    }
    pub fn run_window_command(&mut self, action: u32) -> bool {
        if self.asked.is_some() {
            return self.asked_command(action);
        }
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
        let Some(command) = WindowCommand::read(action) else {
            return false;
        };
        match command {
            WindowCommand::Own(command) => self.run(command),
            WindowCommand::Tool(tool) => self.choose_tool(tool),
            WindowCommand::RetryExport(_) | WindowCommand::DismissExport(_) => {
                if let Some(id) = crate::view::shown_export_failure(self).map(|(f, _)| f.id) {
                    if matches!(command, WindowCommand::RetryExport(_)) {
                        self.retry_jpeg_export(id);
                    } else {
                        self.jpeg_export.acknowledge_failure(id);
                    }
                    self.repaint.whole();
                }
            }
            WindowCommand::FilledShapes => self.activate(Target::Filled),
            WindowCommand::SwapColours => self.swap_colours(),
            WindowCommand::Smaller => self.step_size(-1),
            WindowCommand::Larger => self.step_size(1),
            WindowCommand::Accept => {
                if self.dialog.is_some() {
                    self.confirm_dialog();
                } else if self.picking.is_some() {
                    self.keep_picked();
                    self.repaint.whole();
                } else if self.lettering.is_some() {
                    self.finish_lettering();
                } else if self.polygon.is_some() {
                    self.finish_polygon(false);
                } else if let Some(floating) = &self.floating {
                    let lifted = floating.lifted.is_some();
                    if self.settle_floating().is_err() {
                        self.repaint.whole();
                        return true;
                    }
                    self.report(messages::plain(if lifted {
                        "Put the selection down"
                    } else {
                        "Put the pasted picture down"
                    }));
                }
            }
            WindowCommand::Cancel => {
                if self.focused_size().is_some_and(NumberField::revert) {
                    let focus = self.dialog.as_ref().map_or(0, |dialog| dialog.focus);
                    self.dialog_number_changed(focus);
                } else if self.dialog.take().is_some() {
                    self.report("");
                } else if self.region_cancel.is_some() {
                    self.abandon_region();
                    self.report(messages::plain("Cancelled the picture operation"));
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
                    // Back where it stood, which it says itself.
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
                self.repaint.whole();
            }
            WindowCommand::RemoveCorner => self.drop_last_corner(),
        }
        true
    }

    pub fn run(&mut self, command: Command) {
        // A read request never lands a floating piece or finishes a draft.
        if command == Command::ReadQr {
            self.read_qr_codes();
            self.repaint.whole();
            return;
        }
        // Retrying recovery changes nothing in the picture either.
        if command == Command::RetryRecovery {
            if self.enabled(command) {
                self.retry_recovery();
            }
            self.repaint.whole();
            return;
        }
        // Nor does a copy of it: what floats or is being typed is copied as it is seen.
        if command == Command::ExportJpeg {
            self.begin_jpeg_export();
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
            // A stroke or shape still held ends here as a step of its own, for these to act on.
            if matches!(
                self.drag,
                Some(Drag::Freehand(_) | Drag::Shape { .. } | Drag::Callout { .. })
            ) {
                let (x, y) = self.pointer.unwrap_or_default();
                self.finish_drag(x, y);
            }
            let was_pending = self.region_cancel.is_some();
            self.abandon_region();
            if was_pending && command == Command::Undo {
                self.repaint.whole();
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
                self.repaint.whole();
                return;
            }
            if !is_zoom {
                self.finish_polygon(false);
            }
        }
        if self.lettering.is_some() {
            if command == Command::Undo {
                self.cancel_lettering();
                self.repaint.whole();
                return;
            }
            if !is_zoom {
                self.finish_lettering();
            }
        }
        if !is_zoom && self.drafts_remain() {
            // There was no memory to put one down, which the status line says. It stays to be put
            // down later rather than being left out of what was asked for.
            self.repaint.whole();
            return;
        }
        if matches!(
            command,
            Command::New | Command::Open | Command::Save | Command::SaveAs
        ) && !self.put_down_drafts()
        {
            return;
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
            self.repaint.whole();
            return;
        }
        match command {
            Command::ReadQr | Command::RetryRecovery | Command::ExportJpeg => {
                unreachable!("what changes nothing returns before edits are settled")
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
            Command::Print => {
                self.let_go();
                if !self.after_picture_work(command) {
                    match crate::printing::document(self) {
                        Ok(document) => self.print.open(document),
                        Err(trouble) => self.report_trouble(trouble),
                    }
                }
            }
            Command::Paste => self
                .effects
                .push(Effect::RequestPaste(self.paste_context())),
            Command::Copy => self.begin_copy(false),
            Command::Cut => self.begin_copy(true),
            Command::Undo => self.undo_step(),
            Command::Redo => self.redo_step(),
            Command::Crop => self.crop(),
            Command::Resize => self.dialog = Some(Dialog::resize(&self.image)),
            Command::FlipAcross => self.flip(Flip::Across),
            Command::FlipDown => self.flip(Flip::Down),
            Command::RotateClockwise => self.rotate_picture(true),
            Command::RotateCounterclockwise => self.rotate_picture(false),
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
        self.repaint.whole();
    }

    /// Whether work on the pixels is under way that the next look at the picture has to wait for.
    fn picture_work_pending(&self) -> bool {
        self.whole_transform.is_some()
            || self.region_cancel.is_some()
            || self.floating_scale.is_some()
    }

    /// Put `command`, which takes the picture as it is seen, off until the resize, the fill or the
    /// like asked for before it is done. Answers whether it was put off. What gives that work up
    /// gives this up with it.
    fn after_picture_work(&mut self, command: Command) -> bool {
        if let Some(transform) = &mut self.whole_transform {
            transform.leave = Some(AfterTransform::Command(command));
            return true;
        }
        if self.region_cancel.is_some()
            && (self.shape_wait.is_none() || !self.after_region.is_empty())
        {
            self.after_region
                .retain(|action| !matches!(action, AfterRegion::Run(_)));
            self.after_region.push_back(AfterRegion::Run(command));
            return true;
        }
        if let Some(scale) = &mut self.floating_scale {
            scale
                .after
                .retain(|action| !matches!(action, AfterScale::Run(_)));
        }
        self.defer_scale_action(AfterScale::Run(command))
    }

    /// Carry out what [`Self::after_picture_work`] put off, unless something has come to stand in
    /// front of the picture since.
    fn run_put_off(&mut self, command: Command) {
        if matches!(command, Command::New | Command::Open) || self.command_available(command) {
            self.run(command);
        }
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
        self.floating_scale = None;
        self.abandon_region();
        self.paste_context = self.paste_context.wrapping_add(1);
        self.paste_work.discard_pending();
        self.copy_work.discard_pending();
        self.refresh_work.discard_pending();
        self.save_after_refresh = None;
        self.see(None);
        self.asked = None;
        self.reads.cancel();
        if let Some(cancel) = &self.image_work_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.document_context = self.document_context.wrapping_add(1);
        let _ = self.document.begin_read();
    }

    fn new_picture(&mut self) -> DocumentStep {
        // Room for the new picture comes first: without it, this one stays
        // whole with everything still under way on it.
        let blank = match Image::new(DEFAULT_WIDTH, DEFAULT_HEIGHT, image::WHITE) {
            Ok(blank) => blank,
            Err(trouble) => {
                self.report_trouble(trouble);
                return document::Step::Nothing;
            }
        };
        self.retire_document_context();
        self.remember_replaced();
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
                document::Step::Chose(FileChoice::JpegExport(request), path) => {
                    self.export_jpeg(*request, path);
                    document::Step::Nothing
                }
            };
        }
        // A question of the document's, or File Explorer asking which file,
        // stands in front of whatever panel of Paint's own was open.
        if self.standing() {
            self.dialog = None;
        }
        self.follow_document();
        self.repaint.whole();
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
                self.look_at_changed_file();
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

    /// The document's file is now the version in `seen`.
    fn see(&mut self, seen: Option<Seen>) {
        self.seen = seen;
        self.change_told = false;
    }

    /// The file was written while there is work to lose. This window's own
    /// save sounds the same, so a worker finds out whose it was.
    fn look_at_changed_file(&mut self) {
        if self.refresh_wanted && self.has_unsaved_work() && !self.change_told {
            if let Some(seen) = self.seen.clone() {
                self.look_work.submit(LookJob {
                    context: self.document_context,
                    seen,
                });
                self.poll_look_work();
            }
        }
    }

    fn poll_look_work(&mut self) {
        while let Some((job, found)) = self.look_work.poll() {
            let current = job.context == self.document_context
                && self.document.path() == Some(job.seen.path());
            if current
                && !self.change_told
                && self.has_unsaved_work()
                && matches!(found, Ok(saves::Found::Changed))
            {
                self.change_told = true;
                self.report(messages::plain(
                    "Another program changed this picture's file. Your unsaved changes are still here, and Save asks before replacing it.",
                ));
            }
        }
    }

    fn clean_for_refresh(&self) -> bool {
        !self.has_unsaved_work()
            && self.asked.is_none()
            && self.pen.active.is_none()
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
            seen: self.seen.clone(),
        });
        self.repaint.whole();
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
                Ok(Refreshed::Picture(image, signature)) if current => {
                    let seen = Seen::new(job.receipt.path().to_path_buf(), signature);
                    self.see(Some(seen));
                    self.install_refreshed(&job.receipt, image);
                }
                Ok(Refreshed::Same(signature)) if current => {
                    let seen = Seen::new(job.receipt.path().to_path_buf(), Some(signature));
                    self.see(Some(seen));
                }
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
            self.repaint.whole();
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
        self.repaint.whole();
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
                .filter(|floating| floating.origin.is_some())
                .and_then(|_| {
                    // Every step since the piece was lifted was taken while it floated.
                    self.history
                        .retained()
                        .take(self.history.undo_steps())
                        .filter(|step| step.floating.is_none())
                        .last()
                })
                .and_then(|step| step.shape.clone()),
            before: self
                .floating
                .as_ref()
                .and_then(|_| self.history.newest())
                .filter(|s| s.floating.is_some())
                .and_then(|s| {
                    Some(crate::recovery::Before {
                        image: s.image.picture(&self.image).ok()?,
                        selection: s.selection,
                        floating: s.floating.clone(),
                        shape: s
                            .floating
                            .as_ref()
                            .filter(|floating| floating.lifted.is_some())
                            .and(s.shape.clone()),
                    })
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
        self.repaint.whole();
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
                        image: StepImage::Whole(original.as_ref().clone()),
                        selection: Some(*area),
                        shape: copy.origin_shape.clone(),
                        floating: None,
                        before_paste: false,
                        callouts: None,
                    });
                }
                if let Some(before) = copy.before {
                    self.history.record(Step {
                        image: StepImage::Whole(before.image),
                        selection: before.selection,
                        shape: before.shape,
                        floating: before.floating,
                        before_paste: false,
                        callouts: None,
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
                self.document.recovered(self.now())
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
                self.lettering = Some(lettering::Lettering::new(
                    self.image.clone(),
                    &self.text,
                    at,
                    &text,
                    secondary,
                ));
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
                    drawn: Rect::EMPTY,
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
            self.document.recovery_changed(self.now());
        }
    }

    fn draft_cancelled(&mut self) {
        // The picture without the draft is not the one seen with it.
        self.document.recovery_changed(self.now());
        // A clean base clears the old draft in writer order. An unsaved base
        // schedules its own copy, replacing the draft that was taken back.
        self.document
            .set_unsaved(self.document.unsaved(), self.now());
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
        let before = std::mem::replace(&mut self.image, updated);
        self.remember_change(before, selection);
        self.touched();
        self.repaint.whole();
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

    /// Return a new pixelated image (blocks anchored at selection corner, averaging only what an
    /// irregular shape holds) so allocation failure leaves the canvas unchanged.
    fn pixelated(&self, area: Rect) -> Result<Image, crate::messages::Notice> {
        let block = pixelation_block(area);
        let mut image = self.image.clone();
        match self.chosen_shape() {
            Some(shape) => image.pixelate_area(shape, block)?,
            None => image.pixelate(area, block)?,
        }
        Ok(image)
    }

    /// The press that asks for a copy is the one the clipboard is later offered it for, however
    /// long the picture takes to be made ready.
    fn begin_copy(&mut self, and_clear: bool) {
        self.copy_id = self.copy_id.wrapping_add(1);
        self.effects.push(Effect::IntendCopy(self.copy_id));
        self.copy(and_clear);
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
        self.repaint.whole();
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
                Ok(prepared) => {
                    self.prepared_copy = Some((job.id, prepared));
                    self.effects.push(Effect::OfferClipboard(job.id));
                }
                Err(trouble) => {
                    self.pending_copy = None;
                    self.report_trouble(trouble);
                }
            }
            self.repaint.whole();
        }
    }

    /// The picture copied under `id`, once, unless a later copy took its place.
    pub fn take_prepared_copy(&mut self, id: u64) -> Option<PreparedContent> {
        self.prepared_copy
            .take_if(|(prepared, _)| *prepared == id)
            .map(|(_, prepared)| prepared)
    }

    #[cfg(test)]
    pub(crate) fn prepared_copy_for_test(&self) -> Option<&[u8]> {
        self.prepared_copy.as_ref()?.1.payload(PICTURE)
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
                        .map(drop),
                    None => cut.fill(area, colour, image::Paint::Replace).map(drop),
                };
                if let Err(trouble) = done {
                    self.report_trouble(trouble);
                    return;
                }
                let before = std::mem::replace(&mut self.image, cut);
                self.remember_change(before, area);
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
        self.repaint.whole();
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
            if !self.put_down_drafts() {
                continue;
            }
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
            self.repaint.whole();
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
        scale.after.push_back(action);
        true
    }
    fn deferred_gesture(&self, x: f64, y: f64, secondary: bool) -> DeferredGesture {
        Rc::new(std::cell::RefCell::new(DeferredDrag {
            start: (x, y),
            at: (x, y),
            points: Vec::new(),
            held: self.modifiers,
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
        let held = self.modifiers;
        self.modifiers = gesture.held;
        self.tool = gesture.tool;
        self.settings = gesture.settings;
        self.secondary = gesture.secondary_colour;
        self.begin_picture_drag(gesture.start.0, gesture.start.1, gesture.secondary);
        for (point, shift) in gesture.points {
            self.modifiers.shift = shift;
            self.continue_drag(point.0, point.1);
        }
        if gesture.released {
            self.finish_drag(gesture.at.0, gesture.at.1);
        }
        (self.tool, self.settings, self.secondary) = prior;
        self.modifiers = held;
    }

    /// Restore the floating piece and report the notice on allocation failure so canvas and history
    /// stay unchanged; callers must abort follow-up actions on Err.
    fn fail_settle(&mut self, floating: Floating, trouble: Notice) -> Result<(), Notice> {
        self.floating = Some(floating);
        self.report_trouble(trouble.clone());
        Err(trouble)
    }

    /// The step kept when `floating` was lifted takes back the hole it left; now that the piece
    /// has landed in `landed` it has to take back that as well.
    fn widen_lift(&mut self, floating: &Floating, landed: Rect) {
        let lift = self
            .history
            .newest()
            .is_some_and(|step| step.image.is_patch() && step.floating.is_none());
        let (true, Some((origin, lifted))) = (lift, &floating.origin) else {
            // A step of the whole picture takes back anything.
            return;
        };
        if let Some(mut step) = self.history.retract() {
            let area = lifted.union(landed);
            step.image = StepImage::taking_back(origin.as_ref().clone(), &self.image, area);
            self.history.record(step);
        }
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
            let before = self.image.clone();
            let landed = match self.image.stamp(&floating.image, floating.x, floating.y) {
                Ok(landed) => landed,
                Err(trouble) => return self.fail_settle(floating, trouble),
            };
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
                image: StepImage::taking_back(before, &self.image, landed),
                selection: self.selection,
                shape: self.shape.clone(),
                floating: floating_step,
                before_paste: false,
                callouts: None,
            });
        } else {
            match self.image.stamp(&floating.image, floating.x, floating.y) {
                Ok(landed) => self.widen_lift(&floating, landed),
                Err(trouble) => return self.fail_settle(floating, trouble),
            }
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
        if !self.put_down_drafts() {
            return;
        }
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
                    signature: None,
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
        self.repaint.whole();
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
                self.see(Some(Seen::new(read.path.clone(), read.signature)));
                let size = (picture.width(), picture.height());
                self.drag = None;
                self.view.drop_hold();
                self.remember_replaced();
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
        self.prepare_to_save(path, false)
    }

    /// Save over whatever another program put at `path`, as the person chose.
    fn save_over(&mut self, path: &Path) -> DocumentStep {
        self.prepare_to_save(path, true)
    }

    fn prepare_to_save(&mut self, path: &Path, over: bool) -> DocumentStep {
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
            over,
        };
        // Saving an untouched picture over its own file first reads that file,
        // so pixels another program saved there since are not written over
        // with older ones, even before that change was heard of.
        if !over && self.clean_for_refresh() && self.document.path() == Some(path) {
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
            self.repaint.whole();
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
        // Back to the document's own file, what stands there must still be what
        // this window last saw. Anywhere else the person has just chosen.
        let seen = self
            .seen
            .clone()
            .filter(|seen| {
                seen.path() == pending.path && self.document.path() == Some(&pending.path)
            })
            .unwrap_or_else(|| Seen::new(pending.path.clone(), None));
        let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (over, held, found) = (pending.over, seen.clone(), changed.clone());
        let id = self.document.save_in_background_pinned_prepared(
            pending.permit,
            pending.path,
            move |destination| {
                saves::write(&destination, &image, &held, over).map_err(|refusal| match refusal {
                    saves::Refusal::Failed(error) => error,
                    saves::Refusal::Changed => {
                        found.store(true, std::sync::atomic::Ordering::Relaxed);
                        messages::plain(
                            "The picture was not saved, because another program changed its file.",
                        )
                        .into_save_error()
                    }
                })
            },
        );
        self.writing.push(Writing { id, seen, changed });
        self.repaint.whole();
        #[cfg(test)]
        self.pump_test_saves();
        document::Step::Nothing
    }

    pub fn rotate_picture(&mut self, clockwise: bool) {
        if !self.put_down_drafts() || self.settle_floating().is_err() {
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

    fn fit_picture(&mut self) {
        let placed = self.placed();
        let whole = self.whole();
        self.view.fit(&placed, whole, FIT);
        self.repaint.whole();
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
        self.repaint.whole();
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
            if self.standing() || (press && (self.dialog.is_some() || self.drag.is_some())) {
                return false;
            }
        }
        let placed = self.placed();
        let pointed = self.view.pointer_at(&placed, at, kind, modifiers);
        if pointed.redraw {
            self.repaint.whole();
            self.tell_zoom(&placed);
        }
        pointed.taken
    }

    pub fn pinch(&mut self, pinch: &Pinch) {
        self.finish_pen();
        if self.standing() {
            return;
        }
        let placed = self.placed();
        if self.view.pinch(&placed, pinch) {
            self.repaint.whole();
            self.tell_zoom(&placed);
        }
    }

    #[cfg(test)]
    pub fn show_at(&mut self, zoom: f64) {
        let placed = self.placed();
        let middle = placed.area.middle();
        self.view.zoom_to(&placed, (zoom, zoom), middle);
        self.repaint.whole();
    }

    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        let layout = self.layout();
        if let Some(dialog) = &self.dialog {
            return layout.dialog(dialog, &self.text).target_at(x, y);
        }
        let hit = |items: &[(Command, Rect)]| {
            items
                .iter()
                .find(|(_, area)| area.holds(x, y))
                .map(|(command, _)| Target::Command(*command))
        };
        // The column's settings are pressed only where its scrolled view shows them.
        let in_column = layout.column_view.holds(x, y);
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
            .or_else(|| {
                if !in_column {
                    return None;
                }
                hit_in(&layout.tools, x, y, Target::Tool)
                    .or_else(|| hit_in(&layout.sizes, x, y, Target::Size))
                    .or_else(|| hit_in(&layout.tolerances, x, y, Target::Tolerance))
                    .or_else(|| hit_in(&layout.opacities, x, y, Target::Opacity))
                    .or_else(|| hit_in(&layout.star_points, x, y, Target::StarPoints))
                    .or_else(|| hit_in(&layout.spray_amounts, x, y, Target::SprayAmount))
                    .or_else(|| hit_in(&layout.selecting, x, y, Target::Selecting))
                    .or_else(|| hit_in(&layout.tilts, x, y, Target::Tilt))
                    .or_else(|| hit_in(&layout.dashes, x, y, Target::Dashes))
                    .or_else(|| hit_in(&layout.text_sizes, x, y, Target::TextSize))
                    .or_else(|| hit_in(&layout.callout_sizes, x, y, Target::CalloutSize))
                    .or_else(|| hit_in(&layout.edges, x, y, Target::Edge))
                    .or_else(|| {
                        layout
                            .switches()
                            .find(|(_, area)| area.holds(x, y))
                            .map(|(target, _)| target)
                    })
            })
            .or_else(|| layout.primary.holds(x, y).then_some(Target::Primary))
            .or_else(|| layout.secondary.holds(x, y).then_some(Target::Secondary))
            .or_else(|| hit_in(&layout.swatches, x, y, Target::Swatch))
            .or_else(|| hit_in(&layout.recent, x, y, Target::Recent))
        {
            return Some(found);
        }
        if layout.canvas.holds(x, y) {
            if self.words_held_at(x, y) {
                return Some(Target::WordsFrame);
            }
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

    fn following(&self) -> Following {
        Following {
            mark: crate::view::mark_bounds(self),
            badge: crate::view::badge_bounds(self),
            read: crate::view::read_out(self),
        }
    }

    /// Paint again where what follows the pointer stood at `before` and where it stands now. While
    /// nothing is being drawn only looks change by that.
    fn follow(&mut self, before: Following) {
        if self.repaint.is_whole() {
            return;
        }
        let now = self.following();
        if now == before {
            return;
        }
        let layout = self.layout();
        let mut area = before
            .mark
            .union(now.mark)
            .union(before.badge)
            .union(now.badge)
            .intersect(layout.canvas);
        if now.read != before.read {
            area = area.union(layout.status);
        }
        if self.drag.is_some() || self.polygon.is_some() {
            self.repaint.changed(area);
        } else {
            self.repaint.looks(area);
        }
    }

    /// Dispatch a pointer event; the view gets first chance to consume it, though pointer position
    /// still updates even when consumed.
    pub fn pointer_event(
        &mut self,
        at: (f64, f64),
        kind: &PointerEventKind,
        modifiers: seeddesk_ui::TextFieldModifiers,
    ) {
        if self.pen.active.is_some() {
            return;
        }
        let before = self.following();
        self.take_pointer_event(at, kind, modifiers);
        self.follow(before);
    }

    fn take_pointer_event(
        &mut self,
        (x, y): (f64, f64),
        kind: &PointerEventKind,
        modifiers: seeddesk_ui::TextFieldModifiers,
    ) {
        if !self.standing() && self.dialog.is_none() && self.picking.is_none() {
            let layout = self.layout();
            if let PointerEventKind::Axis { vertical, .. } = kind {
                if layout.column.holds(x, y) {
                    let changed = self.column_scroll.wheel(
                        seeddesk_app_widgets::scroll_view::Wheel::of(vertical),
                        44,
                        1.0,
                        layout.column_extent,
                    );
                    self.repaint.whole_if(changed);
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
            // The picture is being pushed about: another button, or a pen's tip put down with
            // its own button held, draws nothing on it meanwhile.
            PointerEventKind::Press { .. } if self.view.is_panning() => {}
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
        if self.standing() {
            self.document_pointer_moved(x, y);
            return;
        }
        self.pointer = Some((x, y));
        if self.picker_follows(x, y) {
            self.hover = None;
            self.repaint.whole();
            return;
        }
        if self.column_scroll.held() {
            let layout = self.layout();
            let changed = self
                .column_scroll
                .drag(layout.column_bar, x, y, layout.column_extent);
            self.repaint.whole_if(changed);
        }
        let hover = self.target_at(x, y);
        if hover != self.hover {
            // Nothing over the picture lights up under the pointer; a button does.
            let lights = |target: Option<Target>| target.is_some_and(|on| !on.is_on_canvas());
            let lit = lights(self.hover) || lights(hover);
            self.repaint.whole_if(lit);
            self.hover = hover;
        }
        if self.drag.is_some() {
            self.continue_drag(x, y);
        }
        if self.polygon.is_some() {
            // Update the live polygon preview edge over canvas/handles; pass None over controls to
            // hide it.
            self.redraw_polygon(self.polygon_pointer());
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
        self.repaint.whole();
    }

    pub fn pointer_pressed(&mut self, x: f64, y: f64, secondary: bool) {
        if self.standing() {
            self.document_pointer_moved(x, y);
            if !secondary {
                self.asked_pressed();
                let changed = self.document.press().unwrap_or(false);
                self.repaint.whole_if(changed);
            }
            return;
        }
        self.pointer = Some((x, y));
        if self.press_on_the_picker(x, y) {
            self.hover = None;
            self.repaint.whole();
            return;
        }
        let target = self.target_at(x, y);
        // A press on no control changes nothing here, which leaves it to select the words under it.
        let changed = target.is_some() || self.hover != target;
        self.repaint.whole_if(changed);
        self.hover = target;
        if target == Some(Target::ColumnScroll) {
            if !secondary {
                let layout = self.layout();
                self.column_scroll
                    .press(layout.column_bar, x, y, layout.column_extent);
            }
            return;
        }
        if !secondary && self.space_pans() && target.is_some_and(Target::is_on_canvas) {
            let placed = self.placed();
            self.view.start_pan(&placed, BTN_LEFT, (x, y), 0.0);
            return;
        }
        if target == Some(Target::Picture) && self.alt_picks() {
            self.begin_pick(x, y, secondary);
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
                // Words still being typed are laid over the picture at its
                // present size, so they are put down before it changes.
                self.finish_lettering();
                if self.lettering.is_some() {
                    return;
                }
                self.drag = Some(Drag::Resize {
                    handle,
                    grab: self.placement().image_point(x, y),
                    area: self.image.bounds(),
                });
            }
            Some(Target::PieceHandle(handle)) => self.begin_scale(handle, x, y),
            Some(Target::WordsFrame) => self.grab_words(self.placement().pixel(x, y)),
            Some(Target::Field(index)) => {
                // An arrow at the end of a size steps it once. A press on its
                // words is the shared field input's, which has placed the
                // caret before the window hears of it.
                let part = self.size_places(index).and_then(|places| places.hit(x, y));
                if part.is_some_and(|part| part != number_field::Part::Text) {
                    self.focus_stop(index);
                }
                let stepped = match (part, self.size_mut(index)) {
                    (Some(part), Some(number)) => number.press(part),
                    _ => false,
                };
                if stepped {
                    self.dialog_number_changed(index);
                }
                self.buttons.press(target);
            }
            other => {
                self.press_secondary = secondary;
                // A press on a failed export's Retry or Dismiss counts only
                // when it began after the button had settled.
                self.export_guard.press(other.as_ref(), self.now());
                self.buttons.press(other);
            }
        }
    }

    /// `time` is the release's own moment in milliseconds, which the file
    /// panel needs to tell one click from two. Paint's own drawing has no use
    /// for it.
    pub fn pointer_released(&mut self, x: f64, y: f64, time: u32) {
        if self.standing() {
            self.document_pointer_moved(x, y);
            if self.asked.is_some() {
                self.asked_released();
                return;
            }
            if let Some(step) = self.document.release(time) {
                self.carry_out(step);
            }
            return;
        }
        if self.column_scroll.release() {
            self.repaint.whole();
            return;
        }
        self.pointer = Some((x, y));
        if let Some(picking) = self.picking.as_mut() {
            if picking.dragging.take().is_some() {
                self.repaint.whole();
                return;
            }
        }
        self.repaint.whole();
        if self.drag.is_some() {
            self.hover = self.target_at(x, y);
            self.finish_drag(x, y);
            return;
        }
        // What lies under an open picker is not under the pointer, and a press begun beside the
        // panel is not finished on something it hides.
        if self.picker_holds(x, y) {
            self.hover = None;
            self.buttons.cancel();
            return;
        }
        let target = self.target_at(x, y);
        self.hover = target;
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
        let settled = self.export_guard.enabled(&target, self.now());
        match target {
            Target::RetryExport(id) => settled && self.can_retry_jpeg_export(id),
            Target::DismissExport(_) => settled,
            _ => false,
        }
    }

    /// Update the status line for JPEG export results; arm the accidental-click guard on
    /// Retry/Dismiss only when an async failure appears.
    pub fn follow_exports(&mut self) {
        let now = self.now();
        let (newest, written) = self
            .jpeg_export
            .outcomes()
            .max_by_key(|outcome| outcome.id)
            .map_or((0, None), |outcome| {
                let name = || crate::view::file_name(&outcome.path);
                (outcome.id, outcome.result.is_ok().then(name))
            });
        if newest > self.export_heard {
            self.export_heard = newest;
            if let Some(name) = written {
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
            self.repaint.whole();
        }
        let changed = self.export_guard.expire(now);
        self.repaint.whole_if(changed);
    }

    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        if self.asked.is_some() {
            return self.asked_button_state();
        }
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
            // Room for a colour nobody has mixed yet takes no press.
            Target::Recent(index) => index < self.recent.len(),
            _ => true,
        };
        Some(self.state(&target, enabled))
    }

    /// The pointer's shape: what a press where it is would do to the picture, or a hand over a
    /// button.
    pub fn cursor(&self) -> CursorShape {
        if let Some(shape) = self.view.cursor() {
            return shape;
        }
        let pulling = |handle: Handle| match handle.pull() {
            (_, 0) => CursorShape::ColumnResize,
            (0, _) => CursorShape::RowResize,
            _ => CursorShape::Default,
        };
        match &self.drag {
            Some(Drag::Move { .. } | Drag::Words { .. }) => return CursorShape::Grabbing,
            Some(Drag::Resize { handle, .. } | Drag::Scale { handle, .. }) => {
                return pulling(*handle)
            }
            Some(_) => return CursorShape::Default,
            None => {}
        }
        let Some(target) = self
            .hover
            .filter(|target| target.is_on_canvas() && !self.standing())
        else {
            return CursorShape::for_button(self.hovered_button_state());
        };
        if self.space_pans() {
            return CursorShape::Grab;
        }
        match target {
            Target::Handle(_) if self.polygon.is_some() => CursorShape::Default,
            Target::Handle(handle) | Target::PieceHandle(handle) => pulling(handle),
            Target::Picture if self.alt_picks() => CursorShape::Default,
            Target::WordsFrame => CursorShape::Grab,
            _ if self.pointer_carries() => CursorShape::Grab,
            Target::Picture if self.tool == Tool::Text => CursorShape::Text,
            // The room round the picture pushes it about, but takes a polygon's corners.
            Target::Canvas if self.polygon.is_none() => CursorShape::Grab,
            _ => CursorShape::Default,
        }
    }

    pub fn pointer_on_canvas(&self) -> bool {
        self.hover.is_some_and(Target::is_on_canvas)
    }

    /// Whether the keyboard is on a control of the open panel rather than in one of its sizes.
    pub fn on_a_panel_control(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| dialog.focus >= dialog.fields.len())
    }

    /// Whether a press where the pointer is takes hold of a piece of the picture to carry it: one
    /// waiting to be put down, or the selection while the select tool is in hand.
    fn pointer_carries(&self) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let pixel = self.placement().pixel(x, y);
        match &self.floating {
            Some(floating) => floating.bounds().holds_pixel(pixel.0, pixel.1),
            None => self.tool == Tool::Select && self.chosen_holds(pixel),
        }
    }

    /// Where the outline of what the tool would mark is drawn: under a pen over the picture, or
    /// else under the pointer, while a press there would draw.
    pub fn mark_at(&self) -> Option<(f64, f64)> {
        if !self.tool.shows_reach()
            || !self.canvas_takes_keys()
            || self.space_pans()
            || self.alt_picks()
            || self.view.is_panning()
            || self.floating.is_some()
            || matches!(self.drag, Some(Drag::Callout { .. }))
        {
            return None;
        }
        self.pen_over_picture()
            .or_else(|| self.pointer.filter(|_| self.hover == Some(Target::Picture)))
    }

    /// Whether keys held down belong to the picture: no words being typed, and nothing standing
    /// in front of it.
    fn canvas_takes_keys(&self) -> bool {
        self.dialog.is_none()
            && self.picking.is_none()
            && self.lettering.is_none()
            && !self.standing()
            && !self.qr_open()
            && !self.print.active()
    }

    /// Whether the left button pushes the picture about because the space bar is held.
    pub fn space_pans(&self) -> bool {
        self.space_held && self.canvas_takes_keys()
    }

    /// Whether a press on the picture takes the colour there because Alt is held, whatever tool is
    /// in hand.
    pub fn alt_picks(&self) -> bool {
        self.modifiers.alt
            && !self.modifiers.control
            && !self.modifiers.logo
            && self.drag.is_none()
            && self.canvas_takes_keys()
    }

    /// Take in the modifiers held now. What is being pulled out or pointed at follows at once,
    /// without waiting for the pointer to move.
    pub fn set_modifiers(&mut self, modifiers: TextFieldModifiers) {
        if self.modifiers == modifiers {
            return;
        }
        let shift = self.modifiers.shift != modifiers.shift;
        self.modifiers = modifiers;
        let changed = self.hover.is_some_and(Target::is_on_canvas);
        self.repaint.whole_if(changed);
        if !shift {
            return;
        }
        if let Some((x, y)) = self.pointer {
            if matches!(
                self.drag,
                Some(
                    Drag::Shape { .. }
                        | Drag::Callout { .. }
                        | Drag::Select { .. }
                        | Drag::Gradient { .. }
                        | Drag::Scale { .. }
                )
            ) {
                self.continue_drag(x, y);
            }
        }
        if self.polygon.is_some() {
            self.redraw_polygon(self.polygon_pointer());
        }
    }

    /// The keyboard went elsewhere, where its keys are let go of unheard.
    pub fn release_held_keys(&mut self) {
        let changed = std::mem::take(&mut self.space_held);
        self.repaint.whole_if(changed);
        self.set_modifiers(TextFieldModifiers::default());
    }

    pub fn key_released(&mut self, press: &KeyPress) {
        if press.letter == Some(' ') {
            let changed = std::mem::take(&mut self.space_held);
            self.repaint.whole_if(changed);
        }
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
            || self.estimate_work.busy()
    }

    /// The signs of work under way the window has to show now.
    fn busy_now(&self) -> Busy {
        Busy {
            opening: self.opening(),
            saving: self.save_waiting(),
            said: self.jpeg_export.busy() || self.resizing_picture(),
            tool: Tool::ALL.into_iter().find(|tool| self.region_busy(*tool)),
        }
    }

    /// Return whether background work without a window wakeup channel is active, requiring polling
    /// every [`WORK_POLL`]. What the lanes of [`crate::work`] do wakes the window itself.
    fn looking_in_on_work(&self) -> bool {
        self.opening()
            || self.document.saves_pending()
            || self.reads.current.is_some()
            || self.qr_busy()
            // A change under unsaved work waits for that work to end, which
            // wakes the window by itself.
            || (self.refresh_wanted
                && self.clean_for_refresh()
                && self.document.begin_refresh().is_some())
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
            (self.busy_now() != Busy::default()).then(seeddesk_app_widgets::animation::frame),
            self.looking_in_on_work().then_some(WORK_POLL),
            self.document.wait(self.now()),
            self.tip.wait(since_open),
            self.export_guard.wait(self.now()),
            self.asked_wait(),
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
        self.poll_look_work();
        self.poll_qr();
        self.poll_estimate_work();
        let changed = !self.jpeg_export.poll().is_empty();
        self.repaint.whole_if(changed);
        while let Some(failure) = self.jpeg_export.take_failure_notice() {
            self.report_export_failure(&failure);
        }
        if self.close_after_export && !self.jpeg_export.busy() {
            self.close_after_export = false;
            self.close_past_exports(Vec::new(), true);
        }
        self.tick_asked();
        self.poll_reads();
        #[cfg(test)]
        self.pump_test_saves();
        self.poll_saves();

        let defer_recovery = self.defer_startup_recovery && self.opening();
        self.defer_startup_recovery = defer_recovery;
        if let Some((changed, step)) = self.document.poll_with_recovery_deferred(defer_recovery) {
            self.repaint.whole_if(changed);
            self.carry_out(step);
        }
        if let Some(notice) = self.document.take_recent_notice() {
            self.report_trouble(notice);
        }
        // Why File Explorer could not be asked which file, or gave no answer.
        if let Some(trouble) = self.document.take_trouble() {
            self.report_trouble(trouble);
        }
        self.keep_copy_if_due(self.now());
        self.report_recovery_trouble();
        self.follow_document();
        self.start_refresh();
        self.turn_signs(now);
        let now = std::time::Duration::from_millis(now);
        let candidate = self.tip_candidate();
        let changed = self.tip.pointer_over(candidate, now);
        self.repaint.whole_if(changed);
        let changed = self.tip.tick(now);
        self.repaint.whole_if(changed);
    }

    /// Turn the signs of work under way on to `now`. Only they look different by that, unless one
    /// came or went.
    fn turn_signs(&mut self, now: u64) {
        let busy = self.busy_now();
        if busy != std::mem::replace(&mut self.busy, busy) {
            self.repaint.whole();
        }
        let phase = (now % 1000) as f64 / 1000.0;
        if busy != Busy::default() && phase != self.work_phase {
            self.work_phase = phase;
            let signs = crate::view::busy_signs(self);
            self.repaint.looks(signs);
        }
    }

    /// Have every worker wake the window through `wake` once what it did can be read.
    pub fn wake_with(&mut self, wake: &crate::work::Wake) {
        self.image_work.wake_with(wake);
        self.region_work.wake_with(wake);
        self.copy_work.wake_with(wake);
        self.paste_work.wake_with(wake);
        self.recovery_work.wake_with(wake);
        self.refresh_work.wake_with(wake);
        self.look_work.wake_with(wake);
        self.jpeg_export.wake_with(wake);
        self.estimate_work.wake_with(wake);
        self.document.wake_recovery_with(Arc::clone(wake));
    }

    #[cfg(test)]
    pub(crate) fn copy_work_for_test(
        &mut self,
    ) -> &mut crate::work::Lane<CopyJob, Result<PreparedContent, Notice>> {
        &mut self.copy_work
    }

    #[cfg(test)]
    pub(crate) fn image_work_for_test(
        &mut self,
    ) -> &mut crate::work::Lane<ImageJob, Result<Image, Notice>> {
        &mut self.image_work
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
        let writing = self
            .writing
            .iter()
            .position(|writing| writing.id == saved.id)
            .map(|place| self.writing.remove(place));
        if saved.current {
            let mut changed = false;
            if let Some(writing) = writing {
                changed = writing.changed.load(std::sync::atomic::Ordering::Relaxed);
                if saved.result == document::SaveResult::Written {
                    self.see(Some(writing.seen));
                }
            }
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
            // A question of the document's already in front, or File Explorer
            // asking, leads to another save, which looks at the file again.
            if changed && !self.standing() {
                self.ask_about_changed_file(saved.path);
            }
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
        if self.choosing() || self.dialog.is_some() || self.picking.is_some() || self.drag.is_some()
        {
            return None;
        }
        if self.buttons.armed().is_some() {
            return None;
        }
        let target = self.hover?;
        (target.is_column_control()
            || matches!(
                target,
                Target::Command(_)
                    | Target::RetryExport(_)
                    | Target::DismissExport(_)
                    | Target::Primary
                    | Target::Secondary
                    | Target::Swatch(_)
            )
            || matches!(target, Target::Recent(index) if index < self.recent.len()))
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
                    .get(WindowCommand::Tool(tool).id())?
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
                messages::text(match self.tool {
                    Tool::Eraser => "How the eraser's strokes end at their sides: sharply, fading over their outer half, or hazy all the way from their middle",
                    _ => "How the brush's strokes and the lines meet the picture round them: sharply, fading over their outer half, hazy all the way from their middle, or as a highlighter that tints what they cross and leaves writing readable",
                }),
            ),
            Target::Primary => (
                messages::format(
                    "First colour {colour}",
                    &[("colour", &colour_name(self.settings.colour))],
                ),
                messages::text("What the left button draws in. Click to mix another colour"),
            ),
            Target::Secondary => (
                messages::format(
                    "Second colour {colour}",
                    &[("colour", &colour_name(self.secondary))],
                ),
                messages::text("What the right button draws in. Click to mix another colour"),
            ),
            Target::Swatch(index) => (
                colour_name(*PALETTE.get(index)?),
                messages::text("Click to draw with this colour, right-click to make it the second"),
            ),
            Target::Recent(index) => (
                messages::format(
                    "Recent colour {colour}",
                    &[("colour", &colour_name(*self.recent.get(index)?))],
                ),
                messages::text("Click to draw with this colour, right-click to make it the second"),
            ),
            Target::Dashes(dashes) => (
                dashes.caption().to_owned(),
                messages::text(if matches!(self.tool, Tool::Rectangle | Tool::Ellipse) {
                    "How the outline of the box and the oval is laid: in one piece, in dashes, or as a row of dots"
                } else {
                    "How the line, the polygon and the curve are laid: in one piece, in dashes, as a row of dots, fading from the whole colour where they begin to nothing where they end — filled, outward from the first corner clicked — or as an arrow pointing where they end"
                }),
            ),
            Target::Corners => (
                self.settings.corners.caption().to_owned(),
                messages::text("How far the corners of the box are rounded — click to round them further, and from the roundest back to sharp"),
            ),
            Target::Bold => (
                messages::text("Bold").to_owned(),
                messages::text(if self.settings.bold {
                    "The letters are bold — click to make them plain"
                } else {
                    "The letters are plain — click to make them bold"
                }),
            ),
            Target::Backed => (
                messages::text("Background").to_owned(),
                messages::text(if self.settings.backed {
                    "The words stand on a rounded box in the other colour — click to take it away"
                } else {
                    "Click to stand the words on a rounded box in the other colour, which keeps them readable over a busy picture"
                }),
            ),
            Target::CalloutSize(size) => (
                messages::format("Callouts {size} pixels across", &[("size", &regional::integer(size))]),
                messages::text("How large the numbered circles of the callout tool are"),
            ),
            Target::RestartCallouts => (
                messages::format(
                    "The next callout is number {number}",
                    &[("number", &regional::integer(self.next_callout))],
                ),
                messages::text("Click to count from 1 again"),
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
                self.report(edge.drawing_notice(self.tool));
            }
            Target::Dashes(dashes) => {
                self.settings.dashes = dashes;
                self.report(dashes.drawing_notice());
            }
            Target::Corners => {
                self.settings.corners = self.settings.corners.next();
                self.report(self.settings.corners.drawing_notice());
            }
            Target::Bold => {
                self.settings.bold = !self.settings.bold;
                self.report(messages::plain(if self.settings.bold {
                    "Lettering in bold"
                } else {
                    "Lettering plainly"
                }));
            }
            Target::Backed => {
                self.settings.backed = !self.settings.backed;
                self.report(messages::plain(if self.settings.backed {
                    "Lettering on a rounded box"
                } else {
                    "Lettering straight onto the picture"
                }));
            }
            Target::CalloutSize(size) => {
                self.settings.callout_size = size;
                self.report(messages::notice(
                    "Stamping callouts {size} pixels across",
                    &[("size", &regional::integer(size))],
                ));
            }
            Target::RestartCallouts => {
                self.next_callout = 1;
                self.report(messages::notice(
                    "The next callout is number {number}",
                    &[("number", &regional::integer(self.next_callout))],
                ));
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
                    let followed = dialog.followed;
                    self.follow_proportions(followed);
                }
            }
            Target::Scale(percent) => self.scale_fields(percent),
            Target::Quality(quality) => self.choose_quality(quality),
            Target::Matte(matte) => self.choose_matte(matte),
            // Both act on the one failure whose buttons were pressed, by its
            // number: a failure dismissed or written since meanwhile is left
            // alone, and Retry only writes a picture that has not changed.
            Target::RetryExport(id) => {
                if self.export_guard.release(&target, self.now()) && self.can_retry_jpeg_export(id)
                {
                    self.retry_jpeg_export(id);
                }
            }
            Target::DismissExport(id) => {
                if self.export_guard.release(&target, self.now()) {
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
            | Target::WordsFrame
            | Target::Field(_)
            | Target::ColumnScroll => {}
        }
        if before != (self.settings, self.secondary) {
            self.drafts_restyled();
        }
        self.reveal_column(target);
        self.repaint.whole();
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
            if self.drafts_remain() {
                return;
            }
            self.last_stroke = None;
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
                    carried: false,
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
                        carried: false,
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
                self.begin_pick(x, y, secondary);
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
            tool if tool.draws_nothing(settings) => {}
            Tool::Callout => {
                self.begin_drawing();
                let mark = Callout {
                    at: pixel,
                    to: None,
                    number: self.next_callout,
                };
                self.stamp(mark, self.image.clone(), Rect::EMPTY, settings);
            }
            tool if tool.is_shape() => {
                self.begin_drawing();
                self.drag = Some(Drag::Shape {
                    start: pixel,
                    end: pixel,
                    base: self.image.clone(),
                    drawn: Rect::EMPTY,
                    settings,
                });
            }
            tool => {
                self.begin_drawing();
                let from = self
                    .last_stroke
                    .filter(|_| self.modifiers.shift && tool.joins_strokes());
                match Stroke::begin(&mut self.image, from, pixel, tool, settings) {
                    Ok(stroke) => {
                        self.note_drawn(stroke.base(), stroke.drawn());
                        self.drag = Some(Drag::Freehand(Box::new(stroke)));
                    }
                    Err(trouble) => self.report_trouble(trouble),
                }
            }
        }
    }

    /// Draw the callout being stamped over `base`, the picture before it, instead of the one
    /// `drawn` there.
    fn stamp(&mut self, mark: Callout, base: Image, drawn: Rect, settings: Settings) {
        let text = Rc::clone(&self.text);
        let drawn = self.redraw_preview(&base, drawn, |image| mark.draw(image, &text, settings));
        self.note_drawn(&base, drawn);
        self.drag = Some(Drag::Callout {
            mark,
            base,
            drawn,
            settings,
        });
    }

    /// Keep the callout stamped over `base` as one step, which counts it.
    fn keep_callout(&mut self, number: u32, base: Image, area: Rect) {
        if !self.image.differs_in(&base, area) {
            return;
        }
        let next = number.saturating_add(1);
        let image = StepImage::taking_back(base, &self.image, area);
        self.record_counting(image, Some((self.next_callout, next)));
        self.next_callout = next;
        self.touched();
        self.report(messages::notice(
            "Stamped callout {number}",
            &[("number", &regional::integer(number))],
        ));
    }

    /// Take the colour under the pointer, and go on taking it for as long as the button is held.
    fn begin_pick(&mut self, x: f64, y: f64, secondary: bool) {
        self.drag = Some(Drag::Pick { secondary });
        self.pick(x, y, secondary);
    }

    /// The colour shown where the pointer is becomes the first or the second one; beside the
    /// picture there is none to take. It joins the recent colours once the button comes up.
    fn pick(&mut self, x: f64, y: f64, secondary: bool) {
        let pixel = self.placement().pixel(x, y);
        if !self.image.bounds().holds_pixel(pixel.0, pixel.1) {
            return;
        }
        let under = self.image.pixel(pixel.0, pixel.1);
        let colour = self.floating.as_ref().map_or(under, |floating| {
            let over = floating
                .image
                .pixel(pixel.0 - floating.x, pixel.1 - floating.y);
            image::blend(under, over, 1.0)
        });
        self.set_colour_of(
            if secondary {
                Choosing::Second
            } else {
                Choosing::First
            },
            colour,
        );
        self.report(messages::notice(
            "Took {colour}",
            &[("colour", &colour_name(colour))],
        ));
    }

    /// A stroke or shape is about to be drawn over the picture as it stands, so
    /// nothing still under way may replace that picture beneath it. The picture
    /// counts as changed only once something is drawn ([`Self::note_drawn`]).
    fn begin_drawing(&mut self) {
        self.abandon_region();
        self.cancel_whole_transform();
        if let Some(copy) = &mut self.pending_copy {
            copy.cut = None;
        }
        self.drag_drew = false;
    }

    /// Count the picture as changed the first time the drawing under way makes
    /// it differ from `base`, which it may do inside `area`.
    fn note_drawn(&mut self, base: &Image, area: Rect) {
        if !self.drag_drew && self.image.differs_in(base, area) {
            self.drag_drew = true;
            self.touched();
        }
    }

    /// Keep what was drawn over `base` inside `area` as one step to undo, when anything was.
    fn keep_drawn(&mut self, base: Image, area: Rect) {
        if !self.image.differs_in(&base, area) {
            return;
        }
        self.remember_change(base, area);
        self.touched();
    }

    /// Take back what a preview over `base` drew inside `last`, draw the next one, and answer
    /// where that may differ from `base`. Only those two areas are copied and painted again.
    fn redraw_preview(
        &mut self,
        base: &Image,
        last: Rect,
        draw: impl FnOnce(&mut Image) -> Result<Rect, Notice>,
    ) -> Rect {
        if self.image.restore_rect(base, last).is_err() {
            // Holding the same pixels as `base` again asks for no memory.
            self.image = base.clone();
        }
        // A preview there is no room for is drawn again from the picture
        // before it on the next step, when there may be.
        let drawn = draw(&mut self.image).unwrap_or_else(|trouble| {
            self.report_trouble(trouble);
            Rect::EMPTY
        });
        self.picture_changed(last.union(drawn));
        drawn
    }

    /// The picture pixels of `area` changed.
    fn picture_changed(&mut self, area: Rect) {
        if !self.repaint.is_whole() {
            let shown = self.placement().window_damage(area);
            self.repaint.changed(shown);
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
        self.repaint.whole();
    }

    /// Ends whatever is being drawn, clicked together or typed, as it stands. Answers whether all
    /// of it is in the picture now: without the memory for that a draft stays what it was, the
    /// status line says why, and nothing that would leave it out may go on.
    #[must_use]
    fn put_down_drafts(&mut self) -> bool {
        self.finish_pen();
        if let Some((x, y)) = self.pointer {
            self.finish_drag(x, y);
        }
        self.view.drop_hold();
        self.finish_polygon(false);
        self.finish_lettering();
        !self.drafts_remain()
    }

    /// Whether something being clicked or typed together is still not part of the picture.
    const fn drafts_remain(&self) -> bool {
        self.polygon.is_some() || self.lettering.is_some()
    }

    /// Handles a polygon click: clicking the first corner closes it; right-clicking or re-clicking
    /// the last corner (double-click) finishes an open polyline.
    fn polygon_press(&mut self, pixel: (i32, i32), point: (f64, f64), secondary: bool) {
        let placement = self.placement();
        let held = self.held_corner(pixel);
        let Some(draft) = self.polygon.as_mut() else {
            self.polygon = Some(PolygonDraft {
                base: self.image.clone(),
                drawn: Rect::EMPTY,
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
        draft.corners.push(held);
        let count = draft.corners.len();
        self.redraw_polygon(Some(point));
        self.draft_changed();
        self.report(messages::plain(if count >= 3 {
            "Click the next corner, the first one to close the shape, or press Enter to end it here"
        } else {
            "Click the next corner, or press Enter to end the line here"
        }));
    }

    /// Where the next corner goes for a pointer over `pixel`: there, or with Shift held on the
    /// nearest of the directions it allows from the last one.
    fn held_corner(&self, pixel: (i32, i32)) -> (i32, i32) {
        self.polygon
            .as_ref()
            .filter(|_| self.modifiers.shift)
            .and_then(|draft| draft.corners.last())
            .map_or(pixel, |last| snapped_pixel(*last, pixel))
    }

    /// Where the pointer reaches for the next corner, which it does anywhere round the picture and
    /// nowhere over a control.
    fn polygon_pointer(&self) -> Option<(f64, f64)> {
        self.pointer.filter(|_| {
            matches!(
                self.hover,
                Some(Target::Picture | Target::Canvas | Target::Handle(_))
            )
        })
    }

    /// Something a draft is drawn with changed — a colour, a share of it, a size: what is drawn of
    /// it already is laid again so.
    fn drafts_restyled(&mut self) {
        self.redraw_lettering();
        self.redraw_polygon(self.polygon_pointer());
        self.draft_changed();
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
            let pixel = self.held_corner(placement.pixel(x, y));
            if corners.last() != Some(&pixel) {
                corners.push(pixel);
            }
        }
        let settings = self.draw_settings(draft.secondary);
        let (base, last, smooth) = (draft.base.clone(), draft.drawn, draft.smooth);
        let drawn = self.redraw_preview(&base, last, |image| {
            Tool::polygon(image, &corners, settings, smooth, closing)
        });
        if let Some(draft) = self.polygon.as_mut() {
            draft.drawn = drawn;
        }
    }

    /// Commits the polygon as one undo step (closed loop if `closed`, open polyline otherwise);
    /// discards a single-corner draft with no history entry.
    fn finish_polygon(&mut self, closed: bool) {
        let Some(mut draft) = self.polygon.take() else {
            return;
        };
        self.repaint.whole();
        let count = draft.corners.len();
        if count < 2 {
            self.image = draft.base;
            self.draft_cancelled();
            self.report("");
            return;
        }
        let settings = self.draw_settings(draft.secondary);
        if self.image.restore_rect(&draft.base, draft.drawn).is_err() {
            self.image = draft.base.clone();
        }
        let polygon = Tool::polygon(
            &mut self.image,
            &draft.corners,
            settings,
            draft.smooth,
            closed,
        );
        let drawn = match polygon {
            Ok(drawn) => drawn,
            Err(trouble) => {
                // The polygon stays begun, to be finished once there is room.
                draft.drawn = Rect::EMPTY;
                self.polygon = Some(draft);
                self.report_trouble(trouble);
                return;
            }
        };
        if !self.image.differs_in(&draft.base, drawn) {
            self.image = draft.base;
            self.draft_cancelled();
            self.report("");
            return;
        }
        self.remember_change(draft.base, drawn);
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
            self.repaint.whole();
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
        self.redraw_polygon(self.polygon_pointer());
        self.draft_changed();
        // The corner's own mark goes with it.
        self.repaint.whole();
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
        if previous != colour {
            self.drafts_restyled();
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
        self.repaint.whole();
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
        self.repaint.whole();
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
            self.repaint.whole();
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
            self.repaint.whole();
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

    /// Whether the open picker's panel stands where the pointer is.
    fn picker_holds(&self, x: f64, y: f64) -> bool {
        self.picking
            .as_ref()
            .and_then(|picking| self.layout().picker(picking.choosing))
            .is_some_and(|places| places.holds(x, y))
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
        let before = std::mem::replace(&mut self.image, cleared);
        self.remember_change(before.clone(), area);
        self.qr_source_changed();
        self.floating = Some(Floating {
            image: piece,
            x: area.x,
            y: area.y,
            lifted: Some(area),
            origin: Some((std::sync::Arc::new(before), area)),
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
            None => {
                image.fill(area, secondary, image::Paint::Replace)?;
            }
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
        let mut step = self.history.retract();
        if floating.origin.is_none() {
            if let Some(Err(trouble)) = step
                .as_mut()
                .map(|step| step.image.exchange(&mut self.image))
            {
                self.floating = Some(floating);
                self.history.record(step.expect("the step just taken"));
                self.report_trouble(trouble);
                return true;
            }
        }
        self.qr_source_changed();
        self.shape = step.as_ref().and_then(|step| step.shape.clone());
        if let Some((original, area)) = floating.origin {
            self.image = original.as_ref().clone();
            self.qr_source_changed();
            self.selection = Some(area.intersect(self.image.bounds()));
        } else if step.is_some() {
            self.qr_source_changed();
            self.selection = floating
                .lifted
                .map(|area| area.intersect(self.image.bounds()));
        }
        self.touched();
        self.after_picture_changed();
        self.report(messages::plain("Put the selection back"));
        true
    }

    /// A freehand stroke that could not be drawn further ends where the last
    /// step that could be drawn left it, as one step to undo, and says why.
    fn stop_stroke(&mut self, stroke: Stroke, trouble: crate::messages::Notice) {
        let drawn = stroke.drawn();
        self.keep_drawn(stroke.into_base(), drawn);
        self.repaint.whole();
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
                gesture
                    .borrow_mut()
                    .record_point(x, y, self.modifiers.shift);
                Drag::Deferred(gesture)
            }
            Drag::Freehand(mut stroke) => {
                let area = match stroke.moved_to(&mut self.image, pixel) {
                    Ok(area) => area,
                    Err(trouble) => {
                        self.stop_stroke(*stroke, trouble);
                        return;
                    }
                };
                self.picture_changed(area);
                self.note_drawn(stroke.base(), area);
                // The rest of the window is as it was.
                self.drag = Some(Drag::Freehand(stroke));
                return;
            }
            Drag::Pick { secondary } => {
                self.pick(x, y, secondary);
                Drag::Pick { secondary }
            }
            Drag::Shape {
                start,
                base,
                drawn,
                settings,
                ..
            } => {
                let end = match self.tool {
                    _ if !self.modifiers.shift => pixel,
                    Tool::Line => snapped_pixel(start, pixel),
                    _ => squared(start, pixel, EVERYWHERE),
                };
                let tool = self.tool;
                let drawn = self.redraw_preview(&base, drawn, |image| {
                    tool.shape(image, start, end, settings)
                });
                self.note_drawn(&base, drawn);
                self.drag = Some(Drag::Shape {
                    start,
                    end,
                    base,
                    drawn,
                    settings,
                });
                return;
            }
            Drag::Callout {
                mut mark,
                base,
                drawn,
                settings,
            } => {
                let to = if self.modifiers.shift {
                    snapped_pixel(mark.at, pixel)
                } else {
                    pixel
                };
                let pointed = mark.to;
                mark.point(to, settings.callout_size);
                if mark.to == pointed {
                    self.drag = Some(Drag::Callout {
                        mark,
                        base,
                        drawn,
                        settings,
                    });
                } else {
                    self.stamp(mark, base, drawn, settings);
                }
                return;
            }
            Drag::Words { grab } => {
                self.drag = Some(Drag::Words { grab });
                self.move_words((
                    pixel.0.saturating_sub(grab.0),
                    pixel.1.saturating_sub(grab.1),
                ));
                return;
            }
            Drag::Select { start } => {
                let area = self.boxed(start, pixel);
                self.qr_source_changed();
                self.selection = (!area.is_empty()).then_some(area);
                Drag::Select { start }
            }
            Drag::Move {
                grab,
                mut lift,
                mut carried,
            } => {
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
                if self.place_floating(corner.0, corner.1) && !carried {
                    carried = true;
                    self.floating_moved();
                }
                Drag::Move {
                    grab,
                    lift,
                    carried,
                }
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
                        to: self.gradient_end(from, placement.image_point(x, y)),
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
                let moved = (point.0 - grab.0, point.1 - grab.1);
                let area = pulled_piece(handle, from, moved, self.modifiers.shift);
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
        self.repaint.whole();
    }

    /// The box a drag from `start` selects, square with Shift held.
    fn boxed(&self, start: (i32, i32), pixel: (i32, i32)) -> Rect {
        let bounds = self.image.bounds();
        let end = if self.modifiers.shift {
            squared(start, pixel, bounds)
        } else {
            pixel
        };
        Rect::covering(start, end).intersect(bounds)
    }

    fn gradient_end(&self, from: (f64, f64), to: (f64, f64)) -> (f64, f64) {
        if self.modifiers.shift {
            snapped(from, to)
        } else {
            to
        }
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
                gesture.record_point(x, y, self.modifiers.shift);
                gesture.released = true;
            }
            Drag::Freehand(mut stroke) => {
                if let Err(trouble) = stroke.end(&mut self.image) {
                    self.stop_stroke(*stroke, trouble);
                    return;
                }
                self.last_stroke = self.tool.joins_strokes().then(|| stroke.reached());
                let drawn = stroke.drawn();
                self.keep_drawn(stroke.into_base(), drawn);
            }
            Drag::Pick { secondary } => {
                let colour = if secondary {
                    self.secondary
                } else {
                    self.settings.colour
                };
                self.keep_recent(colour);
            }
            Drag::Shape { base, drawn, .. } => self.keep_drawn(base, drawn),
            Drag::Callout {
                mark, base, drawn, ..
            } => self.keep_callout(mark.number, base, drawn),
            Drag::Words { .. } => {}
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
                        to: self.gradient_end(from, placement.image_point(x, y)),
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
                let area = self.boxed(start, pixel);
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
            Drag::Move { carried, .. } => {
                if carried && self.floating.is_some() {
                    self.floating_moved();
                }
            }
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
                let moved = (point.0 - grab.0, point.1 - grab.1);
                let area = pulled_piece(handle, from, moved, self.modifiers.shift);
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
        self.repaint.whole();
    }

    /// A turn of the wheel over one of the resize panel's sizes steps that
    /// size, a notch away from the person raising it, and is the panel's
    /// rather than the view's behind it.
    fn size_wheel(&mut self, (x, y): (f64, f64), notches: f64) -> bool {
        if self.standing() {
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
            self.dialog_number_changed(index);
            self.repaint.whole();
        }
        true
    }

    /// Forwards wheel `notches` to the active document panel or modal prompt (scrolling the file
    /// list or absorbing input so the canvas behind does not zoom).
    fn document_wheel(&mut self, notches: f64) {
        if let Some(changed) = self.document.scroll(notches) {
            self.repaint.whole_if(changed);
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

    /// The shape chosen, or the one a lifted piece carries, as it lies on the
    /// canvas `area` cuts out of this one.
    fn shape_on_canvas(&self, area: Rect) -> Result<Option<Arc<FloodArea>>, Notice> {
        let lifted = self.floating.as_ref().and_then(|floating| floating.lifted);
        let Some(shape) = self.shape.as_deref().filter(|shape| {
            let bounds = Some(shape.bounds());
            (bounds == self.selection || bounds == lifted) && shape.fits(&self.image)
        }) else {
            return Ok(None);
        };
        Ok(shape.on_canvas(area)?.map(Arc::new))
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
        if self.whole_transform.take().is_none() {
            return false;
        }
        if let Some(cancel) = &self.image_work_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.image_work.discard_pending();
        self.document.cancel_pending_leave();
        self.repaint.whole();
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
        self.repaint.whole();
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
        self.repaint.whole();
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
                let filled = reply
                    .area
                    .as_ref()
                    .map_or(Rect::EMPTY, |area| area.bounds());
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
                                carried: false,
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
                            self.image = reply.image.expect("changed fill output");
                            self.remember_change(job.base, filled);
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
                                self.image = reply.image.expect("changed gradient output");
                                self.remember_change(job.base, filled);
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
                self.repaint.whole();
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
                AfterRegion::Run(command) => self.run_put_off(command),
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
                    let shape = self.shape_on_canvas(area);
                    self.remember_now();
                    self.image = replacement;
                    self.qr_source_changed();
                    self.selection = self.selection.map(|rect| rect.offset(-area.x, -area.y));
                    let mut mask_trouble = None;
                    self.shape = match shape {
                        Ok(shape) => shape,
                        // Never a whole box in place of the shape it stood for.
                        Err(trouble) => {
                            self.selection = None;
                            mask_trouble = Some(trouble);
                            None
                        }
                    };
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
                    if let Some(trouble) = mask_trouble {
                        self.report_trouble(trouble);
                    }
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
                                AfterScale::Run(command) => self.run_put_off(command),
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
                if let Some(pending) = whole.save {
                    self.resume_save(pending);
                }
                match whole.leave {
                    Some(AfterTransform::Command(command)) => self.run_put_off(command),
                    Some(AfterTransform::Close) => self.request_close(),
                    Some(AfterTransform::Open(path)) => self.open_path(&path),
                    None => {}
                }
            }
            self.repaint.whole();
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

    /// Put the keyboard on one of the panel's stops. A size left behind is settled first, and the
    /// other one follows it.
    fn focus_stop(&mut self, index: usize) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let left = dialog.focus;
        if index == left {
            return;
        }
        dialog.focus = index;
        if index < dialog.fields.len() {
            dialog.followed = index;
        }
        if let Some(number) = dialog.fields.get_mut(left) {
            number.commit();
            self.dialog_number_changed(left);
        }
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
        self.asked_pointer_moved(at);
        let changed = self.document.pointer_moved(at).unwrap_or(false);
        self.repaint.whole_if(changed);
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
        if dialog.export.is_some() {
            self.confirm_export(dialog);
            self.repaint.whole();
            return;
        }
        match (dialog.number(0), dialog.number(1)) {
            (Some(width), Some(height)) => self.resize_to(width, height),
            _ => {
                self.report_trouble(messages::plain(
                    "A picture needs a width and a height, both above zero.",
                ));
                self.dialog = Some(dialog);
            }
        }
        self.repaint.whole();
    }

    /// One of the open panel's numbers was typed into or stepped: the rest of the panel follows.
    fn dialog_number_changed(&mut self, edited: usize) {
        match self.dialog.as_ref().map(|dialog| dialog.panel) {
            Some(Panel::Resize) => self.follow_proportions(edited),
            Some(Panel::Export) => self.estimate_export(),
            None => {}
        }
    }

    fn follow_proportions(&mut self, edited: usize) {
        let (width, height) = (self.image.width(), self.image.height());
        let Some(dialog) = &mut self.dialog else {
            return;
        };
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
        if self.asked.is_some() {
            self.asked_key(press);
            return;
        }
        if self.document.standing() {
            self.document_key(press);
            return;
        }
        // The space bar is held to push the picture about, unless something in front of it or
        // words being typed take it for themselves.
        let held = press.modifiers;
        if press.letter == Some(' ')
            && !held.control
            && !held.alt
            && !held.logo
            && self.canvas_takes_keys()
        {
            // Held down, the key repeats; only the first press changes anything.
            let changed = !std::mem::replace(&mut self.space_held, true);
            self.repaint.whole_if(changed);
            return;
        }
        if self.press_focused_stop(press) {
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
            // Up and Down mean nothing to one line of digits or words, and
            // must not move the picture behind it instead.
            if self.picking.is_none() && self.lettering.is_none() {
                self.nudge(key, press.modifiers.shift);
            }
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
        if let Some(floating) = &self.floating {
            let to = (floating.x.saturating_add(dx), floating.y.saturating_add(dy));
            if self.place_floating(to.0, to.1) {
                self.floating_moved();
            }
        } else if let Some(selection) = self.selection {
            self.move_selection(selection, dx, dy);
        } else {
            let placed = self.placed();
            self.view
                .pan_by(&placed, -f64::from(dx) * 16.0, -f64::from(dy) * 16.0);
        }
        self.repaint.whole();
    }

    /// Put the floating piece's corner at (`x`, `y`), within the coordinates a
    /// picture can have. Answers whether that is somewhere else than it was.
    fn place_floating(&mut self, x: i32, y: i32) -> bool {
        let Some(floating) = &mut self.floating else {
            return false;
        };
        let from = (floating.x, floating.y);
        floating.x = x.clamp(-image::MAX_DIMENSION, i32::MAX - floating.image.width());
        floating.y = y.clamp(-image::MAX_DIMENSION, i32::MAX - floating.image.height());
        from != (floating.x, floating.y)
    }

    /// The floating piece stands elsewhere. One let go at a new size and still being resampled
    /// keeps that work, which then lands where the piece has gone.
    fn floating_moved(&mut self) {
        match self.floating_scale.as_mut().filter(|scale| scale.released) {
            Some(scale) => scale.moved = true,
            None => self.touched(),
        }
    }

    /// Move what is selected, never past the picture's edge: the selection
    /// keeps its size and its exact shape.
    fn move_selection(&mut self, selection: Rect, dx: i32, dy: i32) {
        let bounds = self.image.bounds();
        let within =
            |at: i32, by: i32, size: i32, room: i32| (at + by).clamp(0, (room - size).max(0));
        let x = within(selection.x, dx, selection.width, bounds.width);
        let y = within(selection.y, dy, selection.height, bounds.height);
        let by = (i64::from(x - selection.x), i64::from(y - selection.y));
        if by == (0, 0) {
            return;
        }
        match self.chosen_shape().map(|shape| shape.shifted(by.0, by.1)) {
            Some(Ok(shape)) => self.shape = Some(Arc::new(shape)),
            Some(Err(trouble)) => {
                self.report_trouble(trouble);
                return;
            }
            None => {}
        }
        self.selection = Some(Rect::new(x, y, selection.width, selection.height));
    }

    fn swap_colours(&mut self) {
        self.close_picker();
        std::mem::swap(&mut self.settings.colour, &mut self.secondary);
        self.drafts_restyled();
        self.report(messages::plain("Swapped the two colours (W)"));
        self.repaint.whole();
    }

    /// Choose the next size of what the tool in hand draws: its letters, its circles or its
    /// strokes.
    fn step_size(&mut self, direction: i32) {
        fn stepped<T: Copy + PartialEq>(sizes: &[T], now: T, direction: i32) -> T {
            let current = sizes.iter().position(|size| *size == now).unwrap_or(0);
            let next = (current as i32 + direction).clamp(0, sizes.len() as i32 - 1);
            sizes[next as usize]
        }
        let settings = self.settings;
        self.activate(match self.tool {
            Tool::Text => Target::TextSize(stepped(&TEXT_SIZES, settings.text_size, direction)),
            Tool::Callout => {
                Target::CalloutSize(stepped(&CALLOUT_SIZES, settings.callout_size, direction))
            }
            _ => Target::Size(stepped(&SIZES, settings.size, direction)),
        });
    }

    /// Space or Enter on a control of the panel presses it, as they do a button anywhere; with the
    /// keyboard in a size, Enter is the panel's own answer instead.
    fn press_focused_stop(&mut self, press: &KeyPress) -> bool {
        let held = press.modifiers;
        if !(press.named == Some(Key::Enter) || press.letter == Some(' '))
            || held.control
            || held.alt
            || held.logo
        {
            return false;
        }
        let Some(target) = self
            .dialog
            .as_ref()
            .and_then(Dialog::focused)
            .filter(|target| !matches!(target, Target::Field(_)))
        else {
            return false;
        };
        self.activate(target);
        true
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
                self.dialog_number_changed(focus);
            }
            Some(Key::Tab) => {
                let count = self
                    .dialog
                    .as_ref()
                    .map_or(1, |dialog| dialog.stops().len());
                let step = if press.modifiers.shift { count - 1 } else { 1 };
                self.focus_stop((focus + step) % count);
                if let Some(number) = self.focused_size() {
                    number.field_mut().select_all();
                }
            }
            _ => return,
        }
        self.repaint.whole();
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
        self.app.standing() || self.app.qr_open()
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
            // A pasted tab would be drawn as the box a face has for it, and the other marks that
            // end a line are drawn as none.
            text.chars()
                .filter_map(|letter| match letter {
                    '\n' | '\u{2028}' | '\u{2029}' => Some('\n'),
                    '\t' => Some(' '),
                    letter => (!letter.is_control()).then_some(letter),
                })
                .collect()
        } else if let Some(number) = self.app.focused_size() {
            return number.insert(text);
        } else {
            text.to_owned()
        };
        self.text_field_mut()
            .is_some_and(|field| field.insert(&kept))
    }

    fn paste_field_text(&mut self, text: &str) -> bool {
        if self.blocked() {
            return false;
        }
        if self.app.picking.is_some() {
            let colour = text.trim();
            if parse_rgb(colour).is_err() {
                self.app.report_invalid_hex();
                return false;
            }
            // A whole colour takes the place of whatever digits stood there, wherever the caret
            // was among them.
            return self.text_field_mut().is_some_and(|field| {
                field.select_all();
                field.insert(colour)
            });
        }
        if self.app.lettering.is_some() {
            return self.insert_field_text(text);
        }
        self.insert_field_text(text.trim())
    }

    fn text_field_changed(&mut self) {
        if self.blocked() {
        } else if self.app.picking.is_some() {
            self.app.picker_digits_changed();
        } else if self.app.lettering.is_some() {
            // Only the line typed into changes with it.
            self.app.redraw_lettering();
            self.app.draft_changed();
            return;
        } else if let Some(edited) = self.app.dialog.as_ref().map(|dialog| dialog.focus) {
            self.app.dialog_number_changed(edited);
        }
        self.app.repaint.whole();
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
        if let Some(area) = self.app.words_area() {
            return area.holds(x, y);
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
        if !on_line {
            return false;
        }
        self.app.focus_stop(index);
        true
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;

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

#[cfg(test)]
#[path = "saves_tests.rs"]
mod saves_tests;

#[cfg(test)]
#[path = "edit_tests.rs"]
mod edit_tests;

#[cfg(test)]
#[path = "ergonomics_tests.rs"]
mod ergonomics_tests;

#[cfg(test)]
#[path = "undo_tests.rs"]
mod undo_tests;

#[cfg(test)]
#[path = "lettering_tests.rs"]
mod lettering_tests;

#[cfg(test)]
#[path = "callout_tests.rs"]
mod callout_tests;

#[cfg(test)]
#[path = "shape_tests.rs"]
mod shape_tests;

#[cfg(test)]
#[path = "repaint_tests.rs"]
mod repaint_tests;
