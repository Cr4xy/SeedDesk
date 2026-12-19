//! Shared zoom/pan view mapping content units to logical pixels within Setup scale limits and Keep
//! bounds; fit(follow) tracks area/content changes until manual zoom or pan.
//! Wheel/touchpad/pinch zoom about pointer (Wheel::Scrolls pans without Control; Axes::Apart zooms
//! X on Control, Y on Shift); middle-drag or start_pan pans past threshold; Ctrl+Plus/Minus/0/9 (or
//! plain keys) command zoom, with 0 fitting when actual is None.

use seeddesk_app_ui::inventory::Interaction;
use seeddesk_app_ui::CursorShape;
use seeddesk_ui::TextFieldModifiers;
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_MIDDLE};

/// One axis of a turn of the wheel or of two fingers on a touchpad, as
/// [`ZoomPan::wheel`] takes it: whole notches of a wheel, or a touchpad's
/// pixels. Here so that a window's tests can say one.
pub use smithay_client_toolkit::seat::pointer::AxisScroll;

use crate::geom::Rect;
use crate::input::{Pinch, PointerEvent};
use crate::keys::{Key, KeyPress};
use crate::widget::{Hierarchy, WidgetRegion, WidgetSource};
use crate::widget_source;

pub const LAYOUT: WidgetSource = widget_source!(Definition);
pub const ZOOM: WidgetSource = widget_source!(Action);
pub const PAN: WidgetSource = widget_source!(Action);

pub const ROLE: &str = "viewport";

pub const STEP: f64 = 1.2;

/// The most notches one turn of the wheel zooms by. A flung wheel reports a
/// burst of them at once, and a burst of eight is already a factor of four.
pub const MOST_NOTCHES: f64 = 8.0;

/// How far one notch of the wheel pans the content, in logical pixels.
pub const WHEEL_PAN: f64 = 48.0;

/// How many pixels two fingers on a touchpad travel for one notch's zoom
/// while Control is held.
pub const TOUCHPAD_NOTCH: f64 = 40.0;

/// A box of content, in the content's own units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Extent {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Extent {
    #[must_use]
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    #[must_use]
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    #[must_use]
    pub fn middle(self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    #[must_use]
    pub fn grow(self, by: f64) -> Self {
        Self::new(
            self.x - by,
            self.y - by,
            self.width + by * 2.0,
            self.height + by * 2.0,
        )
    }

    #[must_use]
    pub fn holds(self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axes {
    Together,
    /// A scale for each axis, which may be zoomed one at a time: a plot,
    /// whose numbers across and up need not be drawn alike.
    Apart,
    /// Only across: a timeline, whose tracks keep their height however far
    /// its time is zoomed. Up and down is left to the window.
    Across,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// The area's top-left corner. A window that grows shows more beyond
    /// the right and the bottom, and keeps what was at its corner.
    Corner,
    /// The area's middle. A window that grows shows more on every side, and
    /// keeps what was at its middle.
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wheel {
    /// It zooms, and its sideways tilt pans: a picture, a canvas, a plot.
    Zooms,
    /// It pans, and zooms with Control held: a timeline, whose wheel moves
    /// along it the way every list's wheel does.
    Scrolls,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Keep {
    Free,
    /// The content's origin never further from the area's anchor than so
    /// many logical pixels, so no run of drags loses the content for good.
    Near(f64),
    /// Content larger than the area always covers it, and content smaller
    /// than the area stands in its middle: a picture.
    Inside,
    /// The area never shows anything before the content's start across, and
    /// is otherwise free: a timeline.
    FromStart,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Setup {
    pub axes: Axes,
    pub anchor: Anchor,
    pub y_up: bool,
    pub wheel: Wheel,
    /// The least and the most logical pixels one unit of the content may be
    /// drawn as.
    pub least: f64,
    pub most: f64,
    /// The scale the content's actual size is, or nothing for content that
    /// has no size of its own on a screen — a plot's numbers, a timeline's
    /// seconds — where actual size means the whole of it.
    pub actual: Option<f64>,
    pub keep: Keep,
}

impl Setup {
    #[must_use]
    pub const fn new(axes: Axes, least: f64, most: f64) -> Self {
        Self {
            axes,
            anchor: Anchor::Corner,
            y_up: false,
            wheel: Wheel::Zooms,
            least,
            most,
            actual: None,
            keep: Keep::Free,
        }
    }

    #[must_use]
    pub const fn from_the_middle(self) -> Self {
        Self {
            anchor: Anchor::Middle,
            ..self
        }
    }

    #[must_use]
    pub const fn upwards(self) -> Self {
        Self { y_up: true, ..self }
    }

    #[must_use]
    pub const fn scrolled(self) -> Self {
        Self {
            wheel: Wheel::Scrolls,
            ..self
        }
    }

    #[must_use]
    pub const fn actual_at(self, scale: f64) -> Self {
        Self {
            actual: Some(scale),
            ..self
        }
    }

    #[must_use]
    pub const fn keeping(self, keep: Keep) -> Self {
        Self { keep, ..self }
    }

    fn limit(self, scale: f64) -> f64 {
        scale.clamp(self.least.min(self.most), self.most.max(self.least))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Middle,
    Start,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// The room left around it, in logical pixels.
    pub margin: f64,
    /// Whether showing it whole may draw it larger than its actual size.
    pub magnify: bool,
    pub align: Align,
    /// Whether a view whose axes zoom apart draws both alike when it shows
    /// something whole, rather than stretching each to fill the area.
    pub alike: bool,
    /// Whether the view goes on showing its content whole as the window and
    /// the content change, until the person zooms or pans it.
    pub follow: bool,
}

impl Fit {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            margin: 0.0,
            magnify: true,
            align: Align::Middle,
            alike: true,
            follow: false,
        }
    }

    #[must_use]
    pub const fn with_margin(self, margin: f64) -> Self {
        Self { margin, ..self }
    }

    #[must_use]
    pub const fn no_larger(self) -> Self {
        Self {
            magnify: false,
            ..self
        }
    }

    #[must_use]
    pub const fn at_the_start(self) -> Self {
        Self {
            align: Align::Start,
            ..self
        }
    }

    #[must_use]
    pub const fn stretched(self) -> Self {
        Self {
            alike: false,
            ..self
        }
    }

    #[must_use]
    pub const fn following(self) -> Self {
        Self {
            follow: true,
            ..self
        }
    }
}

impl Default for Fit {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoomed {
    Both,
    Across,
    Down,
}

impl Zoomed {
    const fn across(self) -> bool {
        matches!(self, Self::Both | Self::Across)
    }

    const fn down(self) -> bool {
        matches!(self, Self::Both | Self::Down)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    ZoomIn,
    ZoomOut,
    /// The content at its actual size; the whole of it for content that has
    /// none.
    ActualSize,
    Fit,
}

/// Maps key press to zoom Command: +/= zooms in, - out, 0 actual size, 9 fit.
/// Requires Control unless plain is true (for views where keys act as commands rather than text
/// input).
#[must_use]
pub fn command(press: &KeyPress, plain: bool) -> Option<Command> {
    let modifiers = press.modifiers;
    if modifiers.alt || modifiers.logo || !(modifiers.control || plain) {
        return None;
    }
    match (press.named, press.letter) {
        (Some(Key::Plus), _) | (_, Some('+' | '=')) => Some(Command::ZoomIn),
        (Some(Key::Minus), _) | (_, Some('-' | '_')) => Some(Command::ZoomOut),
        (_, Some('0')) => Some(Command::ActualSize),
        (_, Some('9')) => Some(Command::Fit),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ZoomPan {
    setup: Setup,
    /// Logical pixels one unit of the content is drawn as, across and down.
    scale: (f64, f64),
    /// The point of the content at the area's anchor.
    at: (f64, f64),
    follow: Option<Fit>,
    pan: Option<Pan>,
    pinch: Option<PinchStart>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pan {
    button: u32,
    /// Where the pointer took hold, and where the view stood then.
    from: (f64, f64),
    scale: (f64, f64),
    at: (f64, f64),
    /// How far the pointer travels before the content follows it.
    threshold: f64,
    moving: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PinchStart {
    scale: (f64, f64),
    at: (f64, f64),
    /// The point of the window the fingers came down over, the point of the
    /// content shown there, and how far the fingers have moved since.
    anchor: (f64, f64),
    content: (f64, f64),
    moved: (f64, f64),
}

impl ZoomPan {
    #[must_use]
    pub fn new(setup: Setup) -> Self {
        let one = setup.limit(1.0);
        Self {
            setup,
            scale: (one, if setup.axes == Axes::Across { 1.0 } else { one }),
            at: (0.0, 0.0),
            follow: None,
            pan: None,
            pinch: None,
        }
    }

    #[must_use]
    pub fn showing(mut self, scale: (f64, f64), at: (f64, f64)) -> Self {
        self.scale = (
            self.setup.limit(scale.0),
            if self.setup.axes == Axes::Across {
                1.0
            } else {
                self.setup.limit(scale.1)
            },
        );
        self.at = at;
        self
    }

    #[must_use]
    pub fn fitted(mut self, fit: Fit) -> Self {
        self.follow = Some(fit.following());
        self
    }

    #[must_use]
    pub const fn setup(&self) -> Setup {
        self.setup
    }

    #[must_use]
    pub const fn follows(&self) -> bool {
        self.follow.is_some()
    }

    /// Stop showing the content whole as it changes, and stay as `placed`
    /// shows it now: the person took the view over by something other than
    /// zooming or panning it.
    pub fn stop_following(&mut self, placed: &Placed) {
        self.scale = placed.scale;
        self.at = placed.at;
        self.follow = None;
    }

    #[must_use]
    pub const fn is_held(&self) -> bool {
        self.pan.is_some()
    }

    /// Whether the content is following the pointer: held, and past the
    /// travel that tells a pan from a click.
    #[must_use]
    pub fn is_panning(&self) -> bool {
        self.pan.is_some_and(|pan| pan.moving)
    }

    #[must_use]
    pub fn cursor(&self) -> Option<CursorShape> {
        self.is_panning().then_some(CursorShape::Grabbing)
    }

    /// Lays the view over area (logical pixels) with content (required for Keep::Inside,
    /// Keep::FromStart, or follow mode; may be None otherwise).
    #[must_use]
    pub fn place(&self, area: Rect, content: Option<Extent>) -> Placed {
        let (scale, at) = match (self.follow, content) {
            (Some(fit), Some(content)) => {
                fitted(self.setup, area, content, fit, self.scale).unwrap_or((self.scale, self.at))
            }
            _ => (self.scale, self.at),
        };
        let at = kept(self.setup, area, content, scale, at);
        Placed {
            area,
            content,
            scale,
            at,
            setup: self.setup,
        }
    }

    /// Make the view stand at `scale` and `at`, within its limits and what
    /// it keeps in view, laid over the area `placed` was: the view stops
    /// following its content. Answers whether what it shows changed.
    fn adopt(&mut self, placed: &Placed, scale: (f64, f64), at: (f64, f64)) -> bool {
        let scale = (
            self.setup.limit(scale.0),
            if self.setup.axes == Axes::Across {
                placed.scale.1
            } else {
                self.setup.limit(scale.1)
            },
        );
        let at = if self.setup.axes == Axes::Across {
            (at.0, placed.at.1)
        } else {
            at
        };
        if !(scale.0.is_finite() && scale.1.is_finite() && at.0.is_finite() && at.1.is_finite()) {
            return false;
        }
        let at = kept(self.setup, placed.area, placed.content, scale, at);
        self.follow = None;
        self.scale = scale;
        self.at = at;
        (scale, at) != (placed.scale, placed.at)
    }

    /// Zoom by `factor` about the window point `anchor`, which keeps showing
    /// what it showed. Answers whether anything changed.
    pub fn zoom(&mut self, placed: &Placed, factor: f64, anchor: (f64, f64)) -> bool {
        self.zoom_axes(placed, factor, anchor, Zoomed::Both)
    }

    pub fn zoom_axes(
        &mut self,
        placed: &Placed,
        factor: f64,
        anchor: (f64, f64),
        zoomed: Zoomed,
    ) -> bool {
        if !(factor.is_finite() && factor > 0.0) {
            return false;
        }
        let scale = (
            if zoomed.across() {
                placed.scale.0 * factor
            } else {
                placed.scale.0
            },
            if zoomed.down() {
                placed.scale.1 * factor
            } else {
                placed.scale.1
            },
        );
        self.zoom_to(placed, scale, anchor)
    }

    /// Show the content at `scale` pixels a unit, across and down, about the
    /// window point `anchor`, which keeps showing what it showed.
    pub fn zoom_to(&mut self, placed: &Placed, scale: (f64, f64), anchor: (f64, f64)) -> bool {
        let scale = (self.setup.limit(scale.0), self.setup.limit(scale.1));
        let held = placed.to_content(anchor);
        let at = placed.at_for(scale, held, anchor);
        self.adopt(placed, scale, at)
    }

    /// Move the content `dx` across and `dy` down the window, in logical
    /// pixels.
    pub fn pan_by(&mut self, placed: &Placed, dx: f64, dy: f64) -> bool {
        let (scale_x, scale_y) = placed.scale;
        let at = (
            placed.at.0 - dx / scale_x,
            placed.at.1 - dy / (scale_y * placed.down()),
        );
        self.adopt(placed, placed.scale, at)
    }

    /// Bring the point `content` of the content to the middle of the area.
    pub fn look_at(&mut self, placed: &Placed, content: (f64, f64)) -> bool {
        let middle = middle_of(placed.area);
        let at = placed.at_for(placed.scale, content, middle);
        self.adopt(placed, placed.scale, at)
    }

    pub fn fit(&mut self, placed: &Placed, whole: Extent, fit: Fit) -> bool {
        let Some((scale, at)) = fitted(self.setup, placed.area, whole, fit, placed.scale) else {
            return false;
        };
        let changed = self.adopt(placed, scale, at);
        if fit.follow {
            self.follow = Some(fit);
        }
        changed
    }

    pub fn actual_size(&mut self, placed: &Placed, anchor: (f64, f64)) -> bool {
        let Some(actual) = self.setup.actual else {
            return false;
        };
        let down = if self.setup.axes == Axes::Across {
            placed.scale.1
        } else {
            actual
        };
        self.zoom_to(placed, (actual, down), anchor)
    }

    /// Runs command about window point anchor (conventionally pointer if hovering, else area middle
    /// or caller-chosen point), using whole and fit for Fit.
    pub fn carry_out(
        &mut self,
        placed: &Placed,
        command: Command,
        anchor: (f64, f64),
        whole: Option<(Extent, Fit)>,
    ) -> bool {
        match command {
            Command::ZoomIn => self.zoom(placed, STEP, anchor),
            Command::ZoomOut => self.zoom(placed, 1.0 / STEP, anchor),
            Command::ActualSize if self.setup.actual.is_some() => self.actual_size(placed, anchor),
            Command::ActualSize | Command::Fit => {
                whole.is_some_and(|(whole, fit)| self.fit(placed, whole, fit))
            }
        }
    }

    fn zoomed_by(&self, modifiers: TextFieldModifiers) -> Zoomed {
        match self.setup.axes {
            Axes::Together => Zoomed::Both,
            Axes::Across => Zoomed::Across,
            Axes::Apart if modifiers.control => Zoomed::Across,
            Axes::Apart if modifiers.shift => Zoomed::Down,
            Axes::Apart => Zoomed::Both,
        }
    }

    pub fn wheel(
        &mut self,
        placed: &Placed,
        at: (f64, f64),
        horizontal: &AxisScroll,
        vertical: &AxisScroll,
        modifiers: TextFieldModifiers,
    ) -> bool {
        let notches = |notches: f64| -notches.clamp(-MOST_NOTCHES, MOST_NOTCHES);
        if horizontal.discrete == 0 && vertical.discrete == 0 {
            // A touchpad, in pixels: it pans, as two fingers do everywhere,
            // and zooms with the modifier a zoom is asked with.
            let (across, down) = (horizontal.absolute, vertical.absolute);
            if across == 0.0 && down == 0.0 {
                return false;
            }
            let zooming = modifiers.control || (self.setup.axes == Axes::Apart && modifiers.shift);
            if zooming {
                let factor = STEP.powf(notches(down / TOUCHPAD_NOTCH));
                return self.zoom_axes(placed, factor, at, self.zoomed_by(modifiers));
            }
            if self.setup.axes == Axes::Across {
                let along = if across.abs() > f64::EPSILON {
                    across
                } else {
                    down
                };
                return self.pan_by(placed, -along, 0.0);
            }
            return self.pan_by(placed, -across, -down);
        }
        let (across, down) = (f64::from(horizontal.discrete), f64::from(vertical.discrete));
        match self.setup.wheel {
            Wheel::Zooms => {
                let mut changed = false;
                if down != 0.0 {
                    let factor = STEP.powf(notches(down));
                    changed |= self.zoom_axes(placed, factor, at, self.zoomed_by(modifiers));
                }
                if across != 0.0 {
                    let placed = self.place(placed.area, placed.content);
                    changed |= self.pan_by(&placed, -across * WHEEL_PAN, 0.0);
                }
                changed
            }
            Wheel::Scrolls if modifiers.control => {
                let turned = if down == 0.0 { across } else { down };
                let factor = STEP.powf(notches(turned));
                self.zoom_axes(placed, factor, at, self.zoomed_by(modifiers))
            }
            Wheel::Scrolls => {
                if self.setup.axes == Axes::Across || modifiers.shift {
                    let along = if across == 0.0 { down } else { across };
                    self.pan_by(placed, -along * WHEEL_PAN, 0.0)
                } else {
                    self.pan_by(placed, -across * WHEEL_PAN, -down * WHEEL_PAN)
                }
            }
        }
    }

    /// Starts pointer hold with button at window point at; pans only once pointer travels threshold
    /// logical pixels, otherwise reports a click on release.
    pub fn start_pan(&mut self, placed: &Placed, button: u32, at: (f64, f64), threshold: f64) {
        self.pinch = None;
        self.pan = Some(Pan {
            button,
            from: at,
            scale: placed.scale,
            at: placed.at,
            threshold: threshold.max(0.0),
            moving: threshold <= 0.0,
        });
    }

    pub fn drop_hold(&mut self) {
        self.pan = None;
    }

    /// Handles wheel, middle-button pan, and active hold motion/release; callers must pass pointer
    /// events here first and skip own handling when Pointed::taken is true.
    pub fn pointer(
        &mut self,
        placed: &Placed,
        event: &PointerEvent,
        modifiers: TextFieldModifiers,
    ) -> Pointed {
        self.pointer_at(placed, event.position, &event.kind, modifiers)
    }

    pub fn pointer_at(
        &mut self,
        placed: &Placed,
        position: (f64, f64),
        kind: &PointerEventKind,
        modifiers: TextFieldModifiers,
    ) -> Pointed {
        let (x, y) = position;
        match kind {
            PointerEventKind::Axis {
                horizontal,
                vertical,
                ..
            } => {
                if !placed.area.holds(x, y) {
                    return Pointed::default();
                }
                Pointed {
                    taken: true,
                    redraw: self.wheel(placed, (x, y), horizontal, vertical, modifiers),
                    click: None,
                }
            }
            PointerEventKind::Press { button, .. }
                if *button == BTN_MIDDLE && self.pan.is_none() && placed.area.holds(x, y) =>
            {
                self.start_pan(placed, BTN_MIDDLE, (x, y), 0.0);
                Pointed {
                    taken: true,
                    redraw: true,
                    click: None,
                }
            }
            PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. } => {
                let Some(pan) = self.pan.as_mut() else {
                    return Pointed::default();
                };
                let (dx, dy) = (x - pan.from.0, y - pan.from.1);
                if !pan.moving {
                    if dx.hypot(dy) < pan.threshold {
                        return Pointed {
                            taken: true,
                            redraw: false,
                            click: None,
                        };
                    }
                    pan.moving = true;
                }
                let pan = *pan;
                let at = (
                    pan.at.0 - dx / pan.scale.0,
                    pan.at.1 - dy / (pan.scale.1 * placed.down()),
                );
                Pointed {
                    taken: true,
                    redraw: self.adopt(placed, pan.scale, at),
                    click: None,
                }
            }
            PointerEventKind::Release { button, .. } => {
                let Some(pan) = self.pan.filter(|pan| pan.button == *button) else {
                    return Pointed::default();
                };
                self.pan = None;
                Pointed {
                    taken: true,
                    redraw: true,
                    click: (!pan.moving).then_some(*button),
                }
            }
            PointerEventKind::Press { .. } | PointerEventKind::Leave { .. } => Pointed::default(),
        }
    }

    pub fn pinch(&mut self, placed: &Placed, pinch: &Pinch) -> bool {
        match *pinch {
            Pinch::Began { at } => {
                self.pinch = placed.area.holds(at.0, at.1).then(|| PinchStart {
                    scale: placed.scale,
                    at: placed.at,
                    anchor: at,
                    content: placed.to_content(at),
                    moved: (0.0, 0.0),
                });
                false
            }
            Pinch::Moved { scale, moved } => {
                let Some(start) = self.pinch.as_mut() else {
                    return false;
                };
                if !(scale.is_finite() && scale > 0.0) {
                    return false;
                }
                start.moved.0 += moved.0;
                start.moved.1 += moved.1;
                let start = *start;
                let wanted = (
                    self.setup.limit(start.scale.0 * scale),
                    self.setup.limit(start.scale.1 * scale),
                );
                let target = (
                    start.anchor.0 + start.moved.0,
                    start.anchor.1 + start.moved.1,
                );
                let at = placed.at_for(wanted, start.content, target);
                self.adopt(placed, wanted, at)
            }
            Pinch::Ended { cancelled } => match self.pinch.take() {
                Some(start) if cancelled => self.adopt(placed, start.scale, start.at),
                _ => false,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pointed {
    pub taken: bool,
    pub redraw: bool,
    /// The button a press that held the content was let go of without the
    /// pointer having travelled: a click, which is the window's to answer.
    pub click: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub area: Rect,
    pub content: Option<Extent>,
    scale: (f64, f64),
    at: (f64, f64),
    setup: Setup,
}

impl Placed {
    #[must_use]
    pub const fn scale(&self) -> (f64, f64) {
        self.scale
    }

    #[must_use]
    pub const fn at(&self) -> (f64, f64) {
        self.at
    }

    #[must_use]
    pub fn anchor(&self) -> (f64, f64) {
        match self.setup.anchor {
            Anchor::Corner => (f64::from(self.area.x), f64::from(self.area.y)),
            Anchor::Middle => middle_of(self.area),
        }
    }

    const fn down(&self) -> f64 {
        if self.setup.y_up {
            -1.0
        } else {
            1.0
        }
    }

    #[must_use]
    pub fn to_window(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let (anchor_x, anchor_y) = self.anchor();
        (
            (x - self.at.0).mul_add(self.scale.0, anchor_x),
            ((y - self.at.1) * self.down()).mul_add(self.scale.1, anchor_y),
        )
    }

    #[must_use]
    pub fn to_content(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let (anchor_x, anchor_y) = self.anchor();
        (
            self.at.0 + (x - anchor_x) / self.scale.0,
            self.at.1 + (y - anchor_y) / (self.scale.1 * self.down()),
        )
    }

    #[must_use]
    pub fn across(&self, length: f64) -> f64 {
        length * self.scale.0
    }

    #[must_use]
    pub fn visible(&self) -> Extent {
        let (left, top) = self.to_content((f64::from(self.area.x), f64::from(self.area.y)));
        let (right, bottom) =
            self.to_content((f64::from(self.area.right()), f64::from(self.area.bottom())));
        Extent::new(
            left.min(right),
            top.min(bottom),
            (right - left).abs(),
            (bottom - top).abs(),
        )
    }

    /// The box `extent` of the content is drawn as, in the window's logical
    /// pixels: left, top, width and height.
    #[must_use]
    pub fn drawn(&self, extent: Extent) -> (f64, f64, f64, f64) {
        let (x0, y0) = self.to_window((extent.x, extent.y));
        let (x1, y1) = self.to_window((extent.right(), extent.bottom()));
        (x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }

    /// How large the content is shown against its actual size, in hundredths
    /// across; nothing for content that has no actual size.
    #[must_use]
    pub fn percent(&self) -> Option<f64> {
        self.setup
            .actual
            .filter(|actual| *actual > 0.0)
            .map(|actual| self.scale.0 / actual * 100.0)
    }

    /// The point of the content at the anchor that puts the point `content`
    /// at the window point `window`, at `scale`.
    fn at_for(&self, scale: (f64, f64), content: (f64, f64), window: (f64, f64)) -> (f64, f64) {
        let (anchor_x, anchor_y) = self.anchor();
        (
            content.0 - (window.0 - anchor_x) / scale.0,
            content.1 - (window.1 - anchor_y) / (scale.1 * self.down()),
        )
    }

    /// Adds a **Point at...** viewport node with label and zoom into nodes if point is inside area;
    /// returns whether hit so caller can populate child details.
    pub fn inspect(
        &self,
        nodes: &mut Hierarchy,
        label: impl Into<String>,
        placed: WidgetSource,
        x: f64,
        y: f64,
    ) -> bool {
        if !self.area.holds(x, y) {
            return false;
        }
        nodes.push(
            label,
            ROLE,
            true,
            WidgetRegion::logical(self.area),
            &[placed, LAYOUT, ZOOM, PAN],
        );
        true
    }
}

/// What an inventory states about a view: it is dragged, zoomed and turned
/// the wheel over rather than pressed.
#[must_use]
pub fn interaction() -> Interaction {
    Interaction {
        interactive: true,
        enabled: true,
        supports_press: false,
        focused: None,
        checked: None,
        selected: None,
        expanded: None,
    }
}

fn middle_of(area: Rect) -> (f64, f64) {
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

/// The scale and position that show `whole` in `area` as `fit` says, or
/// nothing for a box that has no size.
fn fitted(
    setup: Setup,
    area: Rect,
    whole: Extent,
    fit: Fit,
    current: (f64, f64),
) -> Option<((f64, f64), (f64, f64))> {
    let usable = |length: i32| (f64::from(length) - fit.margin * 2.0).max(1.0);
    let fill = |room: f64, length: f64| (length.is_finite() && length > 0.0).then(|| room / length);
    let across = fill(usable(area.width), whole.width)?;
    let (mut scale_x, mut scale_y) = match setup.axes {
        Axes::Across => (across, current.1),
        Axes::Together => {
            let down = fill(usable(area.height), whole.height)?;
            let both = across.min(down);
            (both, both)
        }
        Axes::Apart => {
            let down = fill(usable(area.height), whole.height)?;
            if fit.alike {
                let both = across.min(down);
                (both, both)
            } else {
                (across, down)
            }
        }
    };
    if !fit.magnify {
        let actual = setup.actual.unwrap_or(1.0);
        scale_x = scale_x.min(actual);
        if setup.axes != Axes::Across {
            scale_y = scale_y.min(actual);
        }
    }
    scale_x = setup.limit(scale_x);
    if setup.axes != Axes::Across {
        scale_y = setup.limit(scale_y);
    }
    let placed = Placed {
        area,
        content: Some(whole),
        scale: (scale_x, scale_y),
        at: (0.0, 0.0),
        setup,
    };
    let down = placed.down();
    let (content, window) = match fit.align {
        Align::Middle => (whole.middle(), middle_of(area)),
        Align::Start => (
            (whole.x, if down < 0.0 { whole.bottom() } else { whole.y }),
            (
                f64::from(area.x) + fit.margin,
                f64::from(area.y) + fit.margin,
            ),
        ),
    };
    let mut at = placed.at_for((scale_x, scale_y), content, window);
    if setup.axes == Axes::Across {
        at.1 = 0.0;
    }
    Some(((scale_x, scale_y), at))
}

fn kept(
    setup: Setup,
    area: Rect,
    content: Option<Extent>,
    scale: (f64, f64),
    at: (f64, f64),
) -> (f64, f64) {
    let placed = Placed {
        area,
        content,
        scale,
        at,
        setup,
    };
    let (anchor_x, anchor_y) = placed.anchor();
    let down = placed.down();
    let across = Line {
        start: f64::from(area.x),
        room: f64::from(area.width),
        anchor: anchor_x,
        scale: scale.0,
        direction: 1.0,
        at: at.0,
    };
    let along = Line {
        start: f64::from(area.y),
        room: f64::from(area.height),
        anchor: anchor_y,
        scale: scale.1,
        direction: down,
        at: at.1,
    };
    let span = |extent: Extent, first: bool| {
        if first {
            (extent.x, extent.right())
        } else {
            (extent.y, extent.bottom())
        }
    };
    let keep = |line: Line, first: bool| -> f64 {
        match setup.keep {
            Keep::Free => line.at,
            Keep::Near(reach) => {
                let reach = (reach / line.scale).abs();
                line.at.clamp(-reach, reach)
            }
            Keep::Inside => content.map_or(line.at, |extent| line.inside(span(extent, first))),
            Keep::FromStart => {
                let start = content.map_or(0.0, |extent| span(extent, first).0);
                if first {
                    line.from_start(start)
                } else {
                    line.at
                }
            }
        }
    };
    let x = keep(across, true);
    let y = if setup.axes == Axes::Across {
        at.1
    } else {
        keep(along, false)
    };
    (x, y)
}

#[derive(Clone, Copy, Debug)]
struct Line {
    start: f64,
    room: f64,
    anchor: f64,
    scale: f64,
    direction: f64,
    at: f64,
}

impl Line {
    fn window(self, content: f64) -> f64 {
        ((content - self.at) * self.direction).mul_add(self.scale, self.anchor)
    }

    /// `at` with the span `(from, to)` covering the line where it is longer,
    /// and in its middle where it is shorter.
    fn inside(self, (from, to): (f64, f64)) -> f64 {
        let (a, b) = (self.window(from), self.window(to));
        let low = a.min(b);
        let shown = (b - a).abs();
        let wanted = if shown <= self.room {
            self.start + (self.room - shown) / 2.0
        } else {
            low.clamp(self.start + self.room - shown, self.start)
        };
        self.at - (wanted - low) / (self.scale * self.direction)
    }

    /// `at` with nothing before `first` shown at the line's start.
    #[allow(clippy::wrong_self_convention)]
    fn from_start(self, first: f64) -> f64 {
        let shown = self.at + (self.start - self.anchor) / (self.scale * self.direction);
        if shown < first {
            self.at + (first - shown)
        } else {
            self.at
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::{MOD_CTRL as CTRL, MOD_PLAIN as PLAIN, MOD_SHIFT as SHIFT};
    use smithay_client_toolkit::seat::pointer::{BTN_LEFT, BTN_RIGHT};

    const AREA: Rect = Rect::new(100, 50, 400, 300);

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9 * (1.0 + a.abs().max(b.abs()))
    }
    fn near(a: (f64, f64), b: (f64, f64)) -> bool {
        close(a.0, b.0) && close(a.1, b.1)
    }
    fn picture() -> Setup {
        Setup::new(Axes::Together, 0.05, 32.0)
            .actual_at(1.0)
            .keeping(Keep::Inside)
    }
    fn plot() -> Setup {
        Setup::new(Axes::Apart, 1e-9, 1e12)
            .from_the_middle()
            .upwards()
    }
    fn timeline() -> Setup {
        Setup::new(Axes::Across, 1.0, 2000.0)
            .scrolled()
            .keeping(Keep::FromStart)
    }
    fn notches(discrete: i32) -> AxisScroll {
        AxisScroll {
            discrete,
            ..AxisScroll::default()
        }
    }
    fn pixels(absolute: f64) -> AxisScroll {
        AxisScroll {
            absolute,
            ..AxisScroll::default()
        }
    }
    fn press(button: u32) -> PointerEventKind {
        PointerEventKind::Press {
            time: 0,
            button,
            serial: 1,
        }
    }
    fn release(button: u32) -> PointerEventKind {
        PointerEventKind::Release {
            time: 0,
            button,
            serial: 2,
        }
    }
    fn motion() -> PointerEventKind {
        PointerEventKind::Motion { time: 0 }
    }

    #[test]
    fn coordinates_zoom_limits_axes_wheel_touchpad_and_timeline() {
        let placed = ZoomPan::new(Setup::new(Axes::Together, 0.1, 10.0))
            .showing((2.0, 2.0), (5.0, 7.0))
            .place(AREA, None);
        assert_eq!(
            (placed.to_window((5.0, 7.0)), placed.to_window((6.0, 8.0))),
            ((100.0, 50.0), (102.0, 52.0))
        );
        assert!([(0.0, 0.0), (123.5, -4.25), (5.0, 7.0)]
            .into_iter()
            .all(|pt| near(placed.to_content(placed.to_window(pt)), pt)));
        let p = ZoomPan::new(plot())
            .showing((40.0, 20.0), (1.0, 2.0))
            .place(AREA, None);
        assert_eq!(
            (
                p.to_window((1.0, 2.0)),
                p.to_window((1.0, 3.0)),
                p.to_window((2.0, 2.0))
            ),
            ((300.0, 200.0), (300.0, 180.0), (340.0, 200.0))
        );
        let s = p.visible();
        assert!(near((s.x, s.width), (-4.0, 10.0)) && near((s.y, s.height), (-5.5, 15.0)));

        let mut v = ZoomPan::new(Setup::new(Axes::Together, 0.2, 3.0));
        let anchor = (230.0, 140.0);
        let p = v.place(AREA, None);
        let held = p.to_content(anchor);
        assert!(v.zoom(&p, STEP, anchor));
        let p = v.place(AREA, None);
        assert!(close(p.scale().0, 1.2) && near(p.to_window(held), anchor));
        for _ in 0..40 {
            let p = v.place(AREA, None);
            v.zoom(&p, STEP, anchor);
        }
        let p = v.place(AREA, None);
        assert!(p.scale() == (3.0, 3.0) && near(p.to_window(held), anchor));
        assert!(
            !v.zoom(&p, STEP, anchor) && !v.zoom(&p, f64::NAN, anchor) && !v.zoom(&p, 0.0, anchor)
        );

        let mut v = ZoomPan::new(plot()).showing((40.0, 40.0), (0.0, 0.0));
        for (nv, mods, exp) in [
            (-1, CTRL, (48.0, 40.0)),
            (-1, SHIFT, (48.0, 48.0)),
            (1, PLAIN, (40.0, 40.0)),
        ] {
            let p = v.place(AREA, None);
            assert!(v.wheel(&p, (300.0, 200.0), &notches(0), &notches(nv), mods));
            assert!(near(v.place(AREA, None).scale(), exp));
        }
        let mut time = ZoomPan::new(timeline()).showing((60.0, 1.0), (0.0, 0.0));
        let p = time.place(AREA, None);
        assert!(
            time.zoom(&p, 2.0, (100.0, 60.0)) && time.place(AREA, None).scale() == (120.0, 1.0)
        );

        let mut v = ZoomPan::new(Setup::new(Axes::Together, 0.01, 100.0));
        let at = (250.0, 100.0);
        let p = v.place(AREA, None);
        let held = p.to_content(at);
        assert!(v.wheel(&p, at, &notches(0), &notches(-2), PLAIN));
        let p = v.place(AREA, None);
        assert!(close(p.scale().0, STEP * STEP) && near(p.to_window(held), at));
        assert!(v.wheel(&p, at, &notches(0), &notches(50), PLAIN));
        assert!(close(
            v.place(AREA, None).scale().0,
            STEP.powi(2) / STEP.powi(8)
        ));
        let p = v.place(AREA, None);
        let before = p.to_window((0.0, 0.0));
        assert!(v.wheel(&p, at, &notches(1), &notches(0), PLAIN));
        assert!(near(
            v.place(AREA, None).to_window((0.0, 0.0)),
            (before.0 - WHEEL_PAN, before.1)
        ));

        let mut tp = ZoomPan::new(Setup::new(Axes::Together, 0.01, 100.0));
        let p = tp.place(AREA, None);
        assert!(tp.wheel(&p, at, &pixels(10.0), &pixels(-30.0), PLAIN));
        let p = tp.place(AREA, None);
        assert!(p.scale() == (1.0, 1.0) && near(p.to_window((0.0, 0.0)), (90.0, 80.0)));
        let held = p.to_content(at);
        assert!(tp.wheel(&p, at, &pixels(0.0), &pixels(-TOUCHPAD_NOTCH), CTRL));
        let p = tp.place(AREA, None);
        assert!(close(p.scale().0, STEP) && near(p.to_window(held), at));
        assert!(!tp.wheel(&p, at, &pixels(0.0), &pixels(0.0), PLAIN));

        let mut time = ZoomPan::new(timeline()).showing((60.0, 1.0), (10.0, 0.0));
        let content = Some(Extent::new(0.0, 0.0, 600.0, 1.0));
        let p = time.place(AREA, content);
        assert!(time.wheel(&p, (200.0, 100.0), &notches(0), &notches(1), PLAIN));
        let p = time.place(AREA, content);
        assert!(close(p.at().0, 10.0 + WHEEL_PAN / 60.0));
        assert!(time.wheel(&p, (200.0, 100.0), &notches(-1), &notches(0), PLAIN));
        assert!(close(time.place(AREA, content).at().0, 10.0));
        for _ in 0..30 {
            let p = time.place(AREA, content);
            time.wheel(&p, (200.0, 100.0), &notches(0), &notches(-3), PLAIN);
        }
        assert_eq!(time.place(AREA, content).at().0, 0.0);
        let p = time.place(AREA, content);
        assert!(time.wheel(&p, (300.0, 100.0), &notches(0), &notches(-1), CTRL));
        assert!(close(time.place(AREA, content).scale().0, 72.0));
        let p = time.place(AREA, content);
        assert!(time.wheel(&p, (300.0, 100.0), &pixels(0.0), &pixels(24.0), PLAIN));
        assert!(close(
            time.place(AREA, content).at().0,
            p.at().0 + 24.0 / 72.0
        ));
    }

    #[test]
    fn keep_bounds_fit_following_and_actual_size() {
        let content = Some(Extent::new(0.0, 0.0, 200.0, 100.0));
        assert_eq!(
            ZoomPan::new(picture())
                .place(AREA, content)
                .to_window((0.0, 0.0)),
            (200.0, 150.0)
        );
        let mut large = ZoomPan::new(picture()).showing((4.0, 4.0), (0.0, 0.0));
        let p = large.place(AREA, content);
        assert!(p.to_window((0.0, 0.0)) == (100.0, 50.0) && !large.pan_by(&p, 30.0, 30.0));
        assert!(large.pan_by(&p, -10_000.0, -10_000.0));
        assert_eq!(
            large.place(AREA, content).to_window((200.0, 100.0)),
            (500.0, 350.0)
        );

        let mut nv = ZoomPan::new(Setup::new(Axes::Together, 0.2, 3.0).keeping(Keep::Near(1e6)));
        for _ in 0..1000 {
            let p = nv.place(AREA, None);
            nv.pan_by(&p, 1e5, -1e5);
        }
        assert!(near(
            nv.place(AREA, None).to_window((0.0, 0.0)),
            (100.0 + 1e6, 50.0 - 1e6)
        ));

        let whole = Extent::new(0.0, 0.0, 800.0, 300.0);
        let mut v = ZoomPan::new(picture());
        let p = v.place(AREA, Some(whole));
        assert!(
            v.fit(
                &p,
                whole,
                Fit::new().with_margin(20.0).no_larger().following()
            ) && v.follows()
        );
        let p = v.place(AREA, Some(whole));
        let (left, top, width, height) = p.drawn(whole);
        assert!(
            close(p.scale().0, 360.0 / 800.0)
                && close(left, 120.0)
                && close(width, 360.0)
                && close(top + height / 2.0, 200.0)
        );
        assert_eq!(
            v.place(AREA, Some(Extent::new(0.0, 0.0, 20.0, 10.0)))
                .scale(),
            (1.0, 1.0)
        );
        assert!(close(
            v.place(Rect::new(0, 0, 1640, 900), Some(whole)).scale().0,
            1.0
        ));
        assert!(v.zoom(&p, 2.0, (300.0, 200.0)) && !v.follows());
        let p = v.place(AREA, Some(whole));
        v.fit(&p, whole, Fit::new().following());
        let fitted = v.place(AREA, Some(whole));
        v.stop_following(&fitted);
        assert!(!v.follows() && v.place(AREA, Some(whole)) == fitted);

        let mut time = ZoomPan::new(timeline());
        let p = time.place(AREA, None);
        assert!(time.fit(
            &p,
            Extent::new(0.0, 0.0, 20.0, 1.0),
            Fit::new().at_the_start()
        ));
        let p = time.place(AREA, None);
        assert_eq!((p.scale(), p.at().0), ((20.0, 1.0), 0.0));

        let mut graph = ZoomPan::new(plot());
        let p = graph.place(AREA, None);
        let curve = Extent::new(-10.0, -1.0, 20.0, 2.0);
        assert!(graph.fit(&p, curve, Fit::new().stretched()));
        let p = graph.place(AREA, None);
        assert!(near(p.scale(), (20.0, 150.0)) && near(p.to_content((300.0, 200.0)), (0.0, 0.0)));
        assert!(
            graph.fit(&p, curve, Fit::new()) && near(graph.place(AREA, None).scale(), (20.0, 20.0))
        );
        assert!(!graph.fit(&p, Extent::new(0.0, 0.0, 0.0, 1.0), Fit::new()));

        let big = Extent::new(0.0, 0.0, 2000.0, 2000.0);
        let mut v = ZoomPan::new(picture()).fitted(Fit::new());
        let p = v.place(AREA, Some(big));
        assert!(
            p.scale().0 < 1.0
                && v.carry_out(
                    &p,
                    Command::ActualSize,
                    (300.0, 200.0),
                    Some((big, Fit::new()))
                )
        );
        let p = v.place(AREA, Some(big));
        assert!(
            p.scale() == (1.0, 1.0)
                && p.percent() == Some(100.0)
                && near(p.to_content((300.0, 200.0)), (1000.0, 1000.0))
        );
        assert!(v.carry_out(&p, Command::ZoomIn, (300.0, 200.0), None));
        assert!(close(
            v.place(AREA, Some(big)).percent().unwrap_or(0.0),
            120.0
        ));

        let mut graph = ZoomPan::new(plot());
        let p = graph.place(AREA, None);
        assert!(graph.carry_out(
            &p,
            Command::ActualSize,
            (0.0, 0.0),
            Some((Extent::new(-1.0, -1.0, 2.0, 2.0), Fit::new()))
        ));
        assert_eq!(
            (
                graph.place(AREA, None).scale(),
                graph.place(AREA, None).percent()
            ),
            ((150.0, 150.0), None)
        );
        assert!(!graph.carry_out(&p, Command::Fit, (0.0, 0.0), None));
    }

    #[test]
    fn pointer_drag_pinch_zoom_keys_and_inspection() {
        let mut v =
            ZoomPan::new(Setup::new(Axes::Together, 0.1, 10.0)).showing((2.0, 2.0), (0.0, 0.0));
        let p = v.place(AREA, None);
        assert!(
            v.pointer_at(&p, (200.0, 100.0), &press(BTN_MIDDLE), PLAIN)
                .taken
        );
        assert!(v.is_panning() && v.cursor() == Some(CursorShape::Grabbing));
        let moved = v.pointer_at(&p, (230.0, 90.0), &motion(), PLAIN);
        assert!(
            moved.taken
                && moved.redraw
                && near(v.place(AREA, None).to_window((0.0, 0.0)), (130.0, 40.0))
        );
        let p = v.place(AREA, None);
        v.pointer_at(&p, (-500.0, 100.0), &motion(), PLAIN);
        assert!(near(
            v.place(AREA, None).to_window((0.0, 0.0)),
            (-600.0, 50.0)
        ));
        assert!(
            v.pointer_at(&p, (-500.0, 100.0), &release(BTN_MIDDLE), PLAIN)
                .click
                .is_none()
                && !v.is_held()
        );

        let p = v.place(AREA, None);
        v.start_pan(&p, BTN_RIGHT, (300.0, 200.0), 5.0);
        let short = v.pointer_at(&p, (303.0, 202.0), &motion(), PLAIN);
        assert!(short.taken && !short.redraw && v.cursor().is_none());
        assert_eq!(
            v.pointer_at(&p, (303.0, 202.0), &release(BTN_RIGHT), PLAIN)
                .click,
            Some(BTN_RIGHT)
        );
        assert!(near(
            v.place(AREA, None).to_window((0.0, 0.0)),
            (-600.0, 50.0)
        ));

        let p = v.place(AREA, None);
        v.start_pan(&p, BTN_RIGHT, (300.0, 200.0), 5.0);
        v.pointer_at(&p, (310.0, 200.0), &motion(), PLAIN);
        assert!(near(
            v.place(AREA, None).to_window((0.0, 0.0)),
            (-590.0, 50.0)
        ));
        assert!(
            !v.pointer_at(&p, (310.0, 200.0), &release(BTN_LEFT), PLAIN)
                .taken
        );
        assert_eq!(
            v.pointer_at(&p, (310.0, 200.0), &release(BTN_RIGHT), PLAIN)
                .click,
            None
        );
        assert!(
            !v.pointer_at(&p, (10.0, 10.0), &press(BTN_MIDDLE), PLAIN)
                .taken
        );
        let axis = PointerEventKind::Axis {
            time: 0,
            horizontal: notches(0),
            vertical: notches(1),
            source: None,
        };
        assert!(!v.pointer_at(&p, (10.0, 10.0), &axis, PLAIN).taken);

        let mut v = ZoomPan::new(Setup::new(Axes::Together, 0.1, 10.0));
        let at = (200.0, 150.0);
        let p = v.place(AREA, None);
        let held = p.to_content(at);
        assert!(!v.pinch(&p, &Pinch::Began { at }));
        assert!(v.pinch(
            &p,
            &Pinch::Moved {
                scale: 2.0,
                moved: (0.0, 0.0)
            }
        ));
        let p = v.place(AREA, None);
        assert!(p.scale() == (2.0, 2.0) && near(p.to_window(held), at));
        assert!(v.pinch(
            &p,
            &Pinch::Moved {
                scale: 3.0,
                moved: (10.0, -5.0)
            }
        ));
        let p = v.place(AREA, None);
        assert!(p.scale() == (3.0, 3.0) && near(p.to_window(held), (210.0, 145.0)));
        assert!(
            !v.pinch(&p, &Pinch::Ended { cancelled: false })
                && v.place(AREA, None).scale() == (3.0, 3.0)
        );
        let p = v.place(AREA, None);
        v.pinch(&p, &Pinch::Began { at });
        v.pinch(
            &p,
            &Pinch::Moved {
                scale: 0.5,
                moved: (0.0, 0.0),
            },
        );
        let p = v.place(AREA, None);
        assert!(
            v.pinch(&p, &Pinch::Ended { cancelled: true })
                && v.place(AREA, None).scale() == (3.0, 3.0)
        );
        let p = v.place(AREA, None);
        v.pinch(&p, &Pinch::Began { at: (5.0, 5.0) });
        assert!(!v.pinch(
            &p,
            &Pinch::Moved {
                scale: 2.0,
                moved: (0.0, 0.0)
            }
        ));

        use Command as C;
        const KEY_CASES: &[(u32, bool, bool, Option<C>)] = &[
            (0x2b, true, false, Some(C::ZoomIn)),
            (0x3d, true, false, Some(C::ZoomIn)),
            (0xffab, true, false, Some(C::ZoomIn)),
            (0x2d, true, false, Some(C::ZoomOut)),
            (0x30, true, false, Some(C::ActualSize)),
            (0x39, true, false, Some(C::Fit)),
            (0x30, false, false, None),
            (0x30, false, true, Some(C::ActualSize)),
            (0x2d, false, true, Some(C::ZoomOut)),
            (0x61, true, true, None),
        ];
        for &(keysym, control, bare, expected) in KEY_CASES {
            let press = KeyPress::read_as_command(
                keysym,
                None,
                TextFieldModifiers {
                    control,
                    ..Default::default()
                },
            );
            assert_eq!(
                command(&press, bare),
                expected,
                "{keysym:#x} ctrl={control} bare={bare}"
            );
        }
        let alt = KeyPress::read(
            0x30,
            None,
            TextFieldModifiers {
                control: true,
                alt: true,
                ..Default::default()
            },
        );
        assert_eq!(command(&alt, true), None);

        let placed = ZoomPan::new(picture()).place(AREA, None);
        let source = widget_source!(Definition);
        let mut nodes = Hierarchy::new();
        assert!(!placed.inspect(&mut nodes, "Picture", source, 10.0, 10.0));
        assert!(placed.inspect(&mut nodes, "Picture, shown at 100%", source, 150.0, 60.0));
        let n = &nodes.finish(150.0, 60.0).unwrap().nodes[0];
        assert_eq!(
            (n.label.as_str(), n.role, n.sources[0]),
            ("Picture, shown at 100%", ROLE, source)
        );
        assert!(!interaction().supports_press);
    }
}
