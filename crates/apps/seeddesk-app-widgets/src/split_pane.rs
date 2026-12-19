//! Logical pixels are used for Sizes and Memory, while layout() and its returned coordinates use
//! the window's scaled units. Memory shares one Session per document so a background writer merges
//! updates off the UI thread, and adopt_recalled() never overrides a divider the user already
//! touched.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};

use seeddesk_app_ui::inventory::Interaction;
use seeddesk_app_ui::CursorShape;
use serde::{Deserialize, Serialize};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::homes::Home;
use crate::input::PointerEvent;
use crate::keys::Key;
use crate::saved::{Document, Format, Saved};
use crate::theme;
use crate::widget::{Hierarchy, WidgetRegion, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const MOVE: WidgetSource = widget_source!(Action);

/// The role a **Point at...** answer and an inventory give a divider: the
/// separator a person moves, as every accessibility vocabulary names a
/// window splitter.
pub const ROLE: &str = "separator";

/// How long after one press on the divider a second one is a double click,
/// in the milliseconds the pointer's events are stamped with, and how far it
/// may land from the first.
const DOUBLE_CLICK_MILLISECONDS: u32 = 400;
const DOUBLE_CLICK_SLACK: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    SideBySide,
    Stacked,
}

impl Orientation {
    const fn along(self, area: Rect) -> (i32, i32) {
        match self {
            Self::SideBySide => (area.x, area.width),
            Self::Stacked => (area.y, area.height),
        }
    }

    const fn of(self, x: f64, y: f64) -> f64 {
        match self {
            Self::SideBySide => x,
            Self::Stacked => y,
        }
    }

    #[must_use]
    pub const fn cursor(self) -> CursorShape {
        match self {
            Self::SideBySide => CursorShape::ColumnResize,
            Self::Stacked => CursorShape::RowResize,
        }
    }

    const fn part(self, area: Rect, start: i32, length: i32) -> Rect {
        match self {
            Self::SideBySide => Rect::new(start, area.y, length, area.height),
            Self::Stacked => Rect::new(area.x, start, area.width, length),
        }
    }
}

/// Which of the two panes the divider sets the size of. That pane keeps its
/// size when the window grows or shrinks; the other takes what is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    First,
    Second,
}

/// Where the window places the kept pane before the person moves the divider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placing {
    /// So many logical pixels.
    Pixels(i32),
    /// Fraction in [0.0, 1.0] of available room, clamped between least and most logical pixels.
    Share { share: f64, least: i32, most: i32 },
}

impl Placing {
    fn size(self, room: i32) -> i32 {
        match self {
            Self::Pixels(size) => size,
            Self::Share { share, least, most } => {
                let share = if share.is_finite() {
                    share.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ((f64::from(room) * share).round() as i32).clamp(least.min(most), most.max(least))
            }
        }
    }
}

/// How large the pane a divider sets may be, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub default: Placing,
    pub least: i32,
    /// The most it may be made, or nothing for as much as the other pane's
    /// least leaves.
    pub most: Option<i32>,
    pub other_least: i32,
}

impl Sizes {
    #[must_use]
    pub const fn new(default: i32, least: i32, other_least: i32) -> Self {
        Self {
            default: Placing::Pixels(default),
            least,
            most: None,
            other_least,
        }
    }

    /// Uses share of room clamped to [from, to] for the initial default, while least and
    /// other_least bound all resizing.
    #[must_use]
    pub const fn share(share: f64, from: i32, to: i32, least: i32, other_least: i32) -> Self {
        Self {
            default: Placing::Share {
                share,
                least: from,
                most: to,
            },
            least,
            most: None,
            other_least,
        }
    }

    #[must_use]
    pub const fn at_most(self, most: i32) -> Self {
        Self {
            most: Some(most),
            ..self
        }
    }
}

/// How a divider is drawn and how far its grip reaches, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitStyle {
    /// The room the divider takes between the two panes. Its line is drawn
    /// there; nothing is drawn for a divider that takes none, which lies on
    /// the edge the panes share.
    pub thickness: i32,
    /// Grip reach past a 1px line on each side; thicker dividers reach less by half their thickness
    /// so a gap matching the grip width takes nothing from adjacent pane edges (e.g. scrollbars).
    pub reach: i32,
    /// The line, or nothing for a divider drawn only while it is in use.
    pub line: Option<u32>,
    /// The band drawn over the divider while the pointer is on it or holds
    /// it, how wide that band is, and its colour while it has the keys.
    pub active: u32,
    pub active_width: i32,
    pub focused: u32,
}

impl SplitStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            thickness: 1,
            reach: seeddesk_ui::appearance::metric(3),
            line: Some(theme::role_divider()),
            active: theme::progress(),
            active_width: seeddesk_ui::appearance::metric(3),
            focused: theme::row_focused(),
        }
    }

    /// The same, taking no room of its own and drawing no line: for panes
    /// whose own edges already say where one ends and the next begins.
    #[must_use]
    pub const fn on_the_edge(self) -> Self {
        Self {
            thickness: 0,
            line: None,
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Idle,
    Hovered,
    Held,
    Focused,
}

/// Stateful divider retained for the panes' lifetime; call layout() on paint/pointer reads and
/// forward pointer and focused key events to it.
#[derive(Clone, Debug)]
pub struct SplitPane {
    name: &'static str,
    orientation: Orientation,
    kept: Kept,
    /// How large the kept pane may be, asked whenever the divider is laid
    /// out, because sizes follow the person's text size.
    sizes: fn() -> Sizes,
    /// The size the person gave the kept pane, or nothing while it has the
    /// size the window gives it.
    chosen: Option<i32>,
    hovered: bool,
    held: Option<Hold>,
    /// While it has the keys: where it was before it took them.
    keys: Option<Option<i32>>,
    /// The last press on the grip — when and where — for the double click.
    last_press: Option<(u32, f64, f64)>,
    /// Whether the person took hold of it, gave it the keys or put it back:
    /// a recall that arrives later never moves it then.
    touched: bool,
    memory: Option<Memory>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Hold {
    /// How far past the divider's start, along it, the pointer took hold.
    grip: f64,
    moved: bool,
}

impl SplitPane {
    #[must_use]
    pub const fn new(
        name: &'static str,
        orientation: Orientation,
        kept: Kept,
        sizes: fn() -> Sizes,
    ) -> Self {
        Self {
            name,
            orientation,
            kept,
            sizes,
            chosen: None,
            hovered: false,
            held: None,
            keys: None,
            last_press: None,
            touched: false,
            memory: None,
        }
    }

    /// Attach memory and synchronously recall the saved size; windows should use
    /// Memory::recall_later instead to avoid blocking the UI thread.
    #[must_use]
    pub fn remembered_in(mut self, memory: &Memory) -> Self {
        self.chosen = memory.recall(self.name);
        self.memory = Some(memory.clone());
        self
    }

    /// Attach memory already recalled on a worker, without reading storage.
    /// `chosen` is the recalled size, or the current choice when a caller's
    /// startup fence says the person moved the divider while loading it.
    #[must_use]
    pub fn with_recalled_memory(mut self, memory: &Memory, chosen: Option<i32>) -> Self {
        self.chosen = chosen;
        self.memory = Some(memory.clone());
        self
    }

    /// The same divider, writing itself down in `memory` from now on but
    /// standing where it stands: for a window whose recall of that memory
    /// ([`Memory::recall_later`]) has not answered yet.
    #[must_use]
    pub fn attached_to(mut self, memory: &Memory) -> Self {
        self.memory = Some(memory.clone());
        self
    }

    /// Apply an async recall result and attach memory, ignoring the recall if the user already
    /// touched, held, or focused the divider since opening; returns whether the divider moved.
    pub fn adopt_recalled(&mut self, memory: &Memory, recalled: Option<i32>) -> bool {
        self.memory = Some(memory.clone());
        if self.touched || self.held.is_some() || self.keys.is_some() || self.chosen == recalled {
            return false;
        }
        self.chosen = recalled;
        true
    }

    /// Whether the person has taken hold of the divider, given it the keys
    /// or put it back since it was made.
    #[must_use]
    pub const fn touched(&self) -> bool {
        self.touched
    }

    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    #[must_use]
    pub const fn orientation(&self) -> Orientation {
        self.orientation
    }

    /// Desired kept-pane size in logical pixels for room (user choice or default placing), before
    /// SplitPane::layout clamping.
    #[must_use]
    pub fn size(&self, room: i32) -> i32 {
        match self.chosen {
            Some(chosen) => chosen,
            None => (self.sizes)().default.size(room),
        }
    }

    #[must_use]
    pub const fn chosen(&self) -> Option<i32> {
        self.chosen
    }

    #[must_use]
    pub fn sizes(&self) -> Sizes {
        (self.sizes)()
    }

    #[must_use]
    pub const fn is_held(&self) -> bool {
        self.held.is_some()
    }

    #[must_use]
    pub const fn has_keys(&self) -> bool {
        self.keys.is_some()
    }

    #[must_use]
    pub const fn look(&self) -> Look {
        if self.held.is_some() {
            Look::Held
        } else if self.keys.is_some() {
            Look::Focused
        } else if self.hovered {
            Look::Hovered
        } else {
            Look::Idle
        }
    }

    #[must_use]
    pub const fn cursor(&self) -> Option<CursorShape> {
        if self.held.is_some() || self.hovered {
            Some(self.orientation.cursor())
        } else {
            None
        }
    }

    /// Lay out panes and divider over area (in window units at scale per logical pixel), clamping
    /// to least, most, and other_least; if room is smaller than both minimums, the non-kept pane
    /// gets other_least first.
    #[must_use]
    pub fn layout(&self, area: Rect, scale: i32, style: &SplitStyle) -> Split {
        let scale = scale.max(1);
        let (start, extent) = self.orientation.along(area);
        let extent = extent.max(0);
        let thickness = (style.thickness * scale).clamp(0, extent);
        let room = extent - thickness;
        let sizes = self.sizes();
        let least = (sizes.least * scale).max(0);
        let other_least = (sizes.other_least * scale).max(0);
        let most = sizes
            .most
            .map_or(room, |most| (most * scale).min(room))
            .min(room - other_least);
        let wanted = self.size(room / scale).saturating_mul(scale);
        let size = if most >= least {
            wanted.clamp(least, most)
        } else {
            most.clamp(0, room)
        };
        let first_size = match self.kept {
            Kept::First => size,
            Kept::Second => room - size,
        };
        let divider_start = start + first_size;
        let first = self.orientation.part(area, start, first_size);
        let divider = self.orientation.part(area, divider_start, thickness);
        let second_start = divider_start + thickness;
        let second = self
            .orientation
            .part(area, second_start, start + extent - second_start);
        let reach = (style.reach - style.thickness.max(0) / 2).max(0) * scale;
        let grip_start = (divider_start - reach).max(start);
        let grip_end = (divider_start + thickness + reach).min(start + extent);
        let grip = self
            .orientation
            .part(area, grip_start, (grip_end - grip_start).max(0));
        Split {
            area,
            first,
            divider,
            second,
            grip,
            orientation: self.orientation,
            kept: self.kept,
            scale,
            least: least.min(size),
            most: most.max(least.min(size)).max(size),
            room,
        }
    }

    /// Handle a PointerEvent (in logical pixels) against split; callers must pass events here first
    /// and ignore the event if Pointed::taken is true.
    pub fn pointer(&mut self, split: &Split, event: &PointerEvent) -> Pointed {
        self.pointer_at(split, event.position, &event.kind)
    }

    pub fn pointer_at(
        &mut self,
        split: &Split,
        position: (f64, f64),
        kind: &PointerEventKind,
    ) -> Pointed {
        let scale = f64::from(split.scale);
        let (x, y) = (position.0 * scale, position.1 * scale);
        match *kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.motion(split, x, y)
            }
            PointerEventKind::Leave { .. } => Pointed {
                taken: false,
                redraw: self.leave(),
            },
            PointerEventKind::Press { button, time, .. } if button == BTN_LEFT => {
                self.press(split, x, y, time)
            }
            PointerEventKind::Press { .. } => {
                let redraw = self.held.is_some();
                if redraw {
                    // Another button while the divider is held changes
                    // nothing about where it is, and is not the window's.
                    return Pointed {
                        taken: true,
                        redraw: false,
                    };
                }
                Pointed {
                    taken: false,
                    redraw: self.give_keys_back(),
                }
            }
            PointerEventKind::Release { button, .. } if button == BTN_LEFT => self.release(),
            PointerEventKind::Release { .. } | PointerEventKind::Axis { .. } => Pointed {
                taken: self.held.is_some(),
                redraw: false,
            },
        }
    }

    /// The pointer moved to `(x)`, `(y)`, in the window's unit.
    pub fn motion(&mut self, split: &Split, x: f64, y: f64) -> Pointed {
        if let Some(hold) = self.held.as_mut() {
            hold.moved = true;
            let grip = hold.grip;
            let moved = self.move_to(split, self.orientation.of(x, y) - grip);
            return Pointed {
                taken: true,
                redraw: moved,
            };
        }
        let hovered = split.grip.holds(x, y);
        let redraw = hovered != self.hovered;
        self.hovered = hovered;
        Pointed {
            taken: false,
            redraw,
        }
    }

    /// The left button went down at `(x)`, `(y)`, in the window's unit, at
    /// `time` in the pointer's milliseconds.
    pub fn press(&mut self, split: &Split, x: f64, y: f64, time: u32) -> Pointed {
        if !split.grip.holds(x, y) {
            self.last_press = None;
            return Pointed {
                taken: false,
                redraw: self.give_keys_back(),
            };
        }
        let double = self.last_press.is_some_and(|(last, last_x, last_y)| {
            time.wrapping_sub(last) <= DOUBLE_CLICK_MILLISECONDS
                && (x - last_x).abs() <= DOUBLE_CLICK_SLACK
                && (y - last_y).abs() <= DOUBLE_CLICK_SLACK
        });
        if double {
            self.last_press = None;
            self.held = None;
            self.keys = None;
            self.put_back();
            return Pointed {
                taken: true,
                redraw: true,
            };
        }
        let pointed = self.take_hold(split, x, y);
        self.last_press = Some((time, x, y));
        pointed
    }

    /// Like press() for windows without event timestamps: takes hold and keyboard focus on the grip
    /// without double-click detection; caller must call put_back() on double-click.
    pub fn take_hold(&mut self, split: &Split, x: f64, y: f64) -> Pointed {
        self.last_press = None;
        if !split.grip.holds(x, y) {
            return Pointed {
                taken: false,
                redraw: self.give_keys_back(),
            };
        }
        let (divider_start, _) = self.orientation.along(split.divider);
        self.touched = true;
        self.held = Some(Hold {
            grip: self.orientation.of(x, y) - f64::from(divider_start),
            moved: false,
        });
        // A press on the divider is the divider taking the keys, as a press
        // on any control is; where it stood before is where Escape puts it.
        if self.keys.is_none() {
            self.keys = Some(self.chosen);
        }
        Pointed {
            taken: true,
            redraw: true,
        }
    }

    /// The left button came up. A divider the pointer moved is written down
    /// where it was left.
    pub fn release(&mut self) -> Pointed {
        let Some(hold) = self.held.take() else {
            return Pointed {
                taken: false,
                redraw: false,
            };
        };
        if hold.moved {
            self.write_down();
            // What the press moved is what the person meant; Escape no longer
            // takes it back.
            if self.keys.is_some() {
                self.keys = Some(self.chosen);
            }
        }
        Pointed {
            taken: true,
            redraw: true,
        }
    }

    /// The pointer left the window. A held divider stays held: the button is
    /// still down, and its release comes back to this window.
    pub fn leave(&mut self) -> bool {
        let redraw = self.hovered;
        self.hovered = false;
        redraw
    }

    /// One key, while the divider has the keys; `control` when Control is
    /// held. Answers whether the divider took it: a key it does not take
    /// gives the keys back, and is the window's to read as it always would.
    pub fn key(&mut self, split: &Split, key: Key, control: bool) -> bool {
        let Some(before) = self.keys else {
            return false;
        };
        let fine = seeddesk_ui::appearance::metric(8) * split.scale;
        let coarse = seeddesk_ui::appearance::metric(48) * split.scale;
        let step = if control { coarse } else { fine };
        let (start, _) = self.orientation.along(split.divider);
        let start = f64::from(start);
        let far = f64::from(split.room) + f64::from(split.room);
        match key {
            // Left and Up are towards the first pane whichever way the
            // divider lies, so neither pair of arrows is a surprise.
            Key::Left | Key::Up => {
                self.move_to(split, start - f64::from(step));
            }
            Key::Right | Key::Down => {
                self.move_to(split, start + f64::from(step));
            }
            Key::PageUp => {
                self.move_to(split, start - f64::from(coarse));
            }
            Key::PageDown => {
                self.move_to(split, start + f64::from(coarse));
            }
            Key::Home => {
                self.move_to(split, start - far);
            }
            Key::End => {
                self.move_to(split, start + far);
            }
            Key::Enter | Key::Tab => {
                self.keys = None;
                if self.chosen != before {
                    self.write_down();
                }
            }
            Key::Escape => {
                self.keys = None;
                self.chosen = before;
            }
            _ => {
                self.give_keys_back();
                return false;
            }
        }
        true
    }

    pub fn take_keys(&mut self) {
        self.touched = true;
        if self.keys.is_none() {
            self.keys = Some(self.chosen);
        }
    }

    pub fn give_keys_back(&mut self) -> bool {
        let Some(before) = self.keys.take() else {
            return false;
        };
        if self.chosen != before {
            self.write_down();
        }
        true
    }

    /// Put the divider back where the window places it by itself, and take
    /// it out of the memory.
    pub fn put_back(&mut self) {
        self.touched = true;
        self.chosen = None;
        self.write_down();
    }

    /// Move the divider so that it starts at `start`, along it, in the
    /// window's unit — as far as the panes' sizes allow. Answers whether it
    /// moved.
    fn move_to(&mut self, split: &Split, start: f64) -> bool {
        let (area_start, _) = self.orientation.along(split.area);
        let first = start - f64::from(area_start);
        let size = match self.kept {
            Kept::First => first,
            Kept::Second => f64::from(split.room) - first,
        };
        let size = size
            .round()
            .clamp(f64::from(split.least), f64::from(split.most));
        let scale = f64::from(split.scale);
        let chosen = (size / scale).round() as i32;
        if self.chosen == Some(chosen) {
            return false;
        }
        let laid = split_size(split);
        self.chosen = Some(chosen);
        laid != chosen * split.scale
    }

    /// Persist current position asynchronously via Memory::write_later; write errors are logged to
    /// stderr rather than failing or blocking UI interaction.
    fn write_down(&self) {
        if let Some(memory) = &self.memory {
            memory.write_later(self.name, self.chosen);
        }
    }
}

fn split_size(split: &Split) -> i32 {
    let pane = match split.kept {
        Kept::First => split.first,
        Kept::Second => split.second,
    };
    split.orientation.along(pane).1
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pointed {
    pub taken: bool,
    pub redraw: bool,
}

/// Hand the keys on, as F8 does: to the first of a window's `dividers` when
/// none has them, from the one that has them to the next, and back to the
/// window after the last. Answers whether one of them has the keys now.
pub fn hand_keys(dividers: &mut [&mut SplitPane]) -> bool {
    let holder = dividers.iter().position(|divider| divider.has_keys());
    if let Some(holder) = holder {
        dividers[holder].give_keys_back();
    }
    let next = holder.map_or(0, |holder| holder + 1);
    match dividers.get_mut(next) {
        Some(divider) => {
            divider.take_keys();
            true
        }
        None => false,
    }
}

/// Route a key across a window's dividers before window handling: F8 cycles focus via hand_keys,
/// otherwise the focused divider handles movement keys; returns whether a divider consumed it.
pub fn key_in_window(dividers: &mut [(&mut SplitPane, &Split)], key: Key, control: bool) -> bool {
    if key == Key::F8 {
        let holder = dividers.iter().position(|(divider, _)| divider.has_keys());
        if let Some(holder) = holder {
            dividers[holder].0.give_keys_back();
        }
        if let Some((divider, _)) = dividers.get_mut(holder.map_or(0, |holder| holder + 1)) {
            divider.take_keys();
        }
        return !dividers.is_empty();
    }
    dividers
        .iter_mut()
        .find(|(divider, _)| divider.has_keys())
        .is_some_and(|(divider, split)| divider.key(split, key, control))
}

/// One divider laid out, with the two panes either side of it, in the
/// window's unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Split {
    pub area: Rect,
    pub first: Rect,
    /// The room the divider takes between them, empty for one on the edge.
    pub divider: Rect,
    pub second: Rect,
    /// Where a press takes hold of the divider: the divider and a few pixels
    /// either side of it, over the edges of both panes.
    pub grip: Rect,
    orientation: Orientation,
    kept: Kept,
    scale: i32,
    least: i32,
    most: i32,
    room: i32,
}

impl Split {
    #[must_use]
    pub const fn kept_pane(&self) -> Rect {
        match self.kept {
            Kept::First => self.first,
            Kept::Second => self.second,
        }
    }

    pub fn paint(&self, canvas: &mut Canvas, look: Look, style: &SplitStyle) {
        if let Some(line) = style.line {
            if !self.divider.is_empty() {
                canvas.fill(self.divider, line);
            }
        }
        let colour = match look {
            Look::Idle => return,
            Look::Hovered | Look::Held => style.active,
            Look::Focused => style.focused,
        };
        let width = (style.active_width.max(1) * self.scale).max(1);
        let (start, thickness) = self.orientation.along(self.divider);
        let middle = start * 2 + thickness;
        let band_start = (middle - width) / 2;
        let band = self
            .orientation
            .part(self.area, band_start, width)
            .intersect(self.grip);
        canvas.fill(band, colour);
    }

    /// Populate Point at... node for a hit on grip (in window units) using placed for sizing;
    /// returns true if hit so the caller skips describing underlying panes.
    pub fn inspect(&self, nodes: &mut Hierarchy, words: Described<'_>, x: f64, y: f64) -> bool {
        if !self.grip.holds(x, y) {
            return false;
        }
        nodes.push(
            words.label(),
            ROLE,
            true,
            WidgetRegion::device(self.grip, self.scale),
            &[words.placed, DRAW, HIT_TEST, MOVE],
        );
        true
    }
}

/// What a window calls the two panes a divider lies between, for the words
/// **Point at...** says about it, and where in the window it is placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Described<'a> {
    pub first: &'a str,
    pub second: &'a str,
    pub placed: WidgetSource,
}

impl Described<'_> {
    #[must_use]
    pub fn label(&self) -> String {
        format!("Divider between {} and {}", self.first, self.second)
    }
}

/// What an inventory states about a divider: it is moved by dragging or by
/// the keys rather than pressed, and whether it has the keys now.
#[must_use]
pub fn interaction(focused: bool) -> Interaction {
    Interaction {
        interactive: true,
        enabled: true,
        supports_press: false,
        focused: Some(focused),
        checked: None,
        selected: None,
        expanded: None,
    }
}

/// The file a window's dividers are written down in, in its app's own state
/// directory.
const MEMORY_FILE: &str = "panes.json";

/// The largest a pane may be written down as: past any screen, and a stop
/// for a file somebody wrote a nonsense number into.
const LARGEST_REMEMBERED: i32 = 1 << 16;

/// Where each of an app's dividers was left: the document [`Memory`] reads
/// and writes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Positions {
    /// Each divider's kept pane, by the name the window gives the divider,
    /// in logical pixels.
    #[serde(default)]
    pub panes: BTreeMap<String, i32>,
}

impl Saved for Positions {
    const FORMAT: Format = Format::versioned("schema", 1, 64 * 1024);

    /// A size no window could have is one nobody chose; it is left out, and
    /// that divider opens where the window places it.
    fn settled(mut self) -> Result<Self, String> {
        self.panes
            .retain(|_, size| (0..=LARGEST_REMEMBERED).contains(size));
        Ok(self)
    }
}

/// One divider's change waiting to be written down: its kept pane's size, or
/// nothing for a divider put back where the window places it.
type Changes = BTreeMap<String, Option<i32>>;

fn apply(positions: &mut Positions, changes: &Changes) {
    for (name, size) in changes {
        match size {
            Some(size) => {
                positions
                    .panes
                    .insert(name.clone(), (*size).clamp(0, LARGEST_REMEMBERED));
            }
            None => {
                positions.panes.remove(name);
            }
        }
    }
}

trait Store: Send + Sync {
    fn read(&self) -> Result<Option<Positions>, String>;
    fn write(&self, changes: &Changes) -> Result<(), String>;
}

impl Store for Document<Positions> {
    fn read(&self) -> Result<Option<Positions>, String> {
        self.load().map_err(String::from)
    }

    /// Merge changes under the document write lock to preserve other dividers; permanently
    /// unreadable files are set aside and replaced, while transient read errors leave the file
    /// intact.
    fn write(&self, changes: &Changes) -> Result<(), String> {
        self.update_recovering_waiting(|positions: &mut Positions| -> Result<(), String> {
            apply(positions, changes);
            Ok(())
        })
        .map(|_| ())
    }
}

trait Executor: Send + Sync {
    /// Write jobs pass drained = true so process exit waits for them to finish.
    fn run(&self, job: Box<dyn FnOnce() + Send>, drained: bool) -> Result<(), String>;
}

struct Threads;

impl Executor for Threads {
    fn run(&self, job: Box<dyn FnOnce() + Send>, drained: bool) -> Result<(), String> {
        let task = crate::saved::ReadTask::start_cancellable_named(
            "writing down where the dividers were left",
            move |_| {
                job();
                Ok(())
            },
        )?;
        if drained {
            seeddesk_app_storage::drains::finish_after_windows(task);
        }
        Ok(())
    }
}

/// Every memory of one document in this process: the changes waiting to be
/// written down, and whether something is writing them.
struct Session {
    /// The document's path, by which memories of it find this session; none
    /// for a test's stand-in.
    path: Option<PathBuf>,
    store: Box<dyn Store>,
    executor: Box<dyn Executor>,
    state: Mutex<Waiting>,
    idle: Condvar,
}

#[derive(Default)]
struct Waiting {
    /// The latest change for each divider, not yet taken by a writer.
    changes: Changes,
    /// Whether a writer holds the session: a worker that was started, or a
    /// waiting caller writing on its own thread.
    writing: bool,
}

/// The live sessions, by document; a session ends with its last memory.
static SESSIONS: Mutex<Vec<Weak<Session>>> = Mutex::new(Vec::new());

impl Session {
    fn of_document(document: Document<Positions>) -> Arc<Self> {
        let mut sessions = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.retain(|session| session.strong_count() != 0);
        if let Some(session) = sessions
            .iter()
            .filter_map(Weak::upgrade)
            .find(|session| session.path.as_deref() == Some(document.path()))
        {
            return session;
        }
        let session = Arc::new(Self {
            path: Some(document.path().to_owned()),
            store: Box::new(document),
            executor: Box::new(Threads),
            state: Mutex::default(),
            idle: Condvar::new(),
        });
        sessions.push(Arc::downgrade(&session));
        session
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep `size` as the divider `name`'s latest change and see it written
    /// down by a worker, starting one unless a writer already holds the
    /// session; that writer takes this change once it is done with its own.
    fn write_later(self: &Arc<Self>, name: &str, size: Option<i32>) {
        let mut waiting = self.waiting();
        waiting.changes.insert(name.to_owned(), size);
        if waiting.writing {
            return;
        }
        waiting.writing = true;
        drop(waiting);
        let session = self.clone();
        if let Err(error) = self
            .executor
            .run(Box::new(move || session.write_waiting()), true)
        {
            // The change keeps waiting for the next divider moved, or for a
            // caller that writes down on its own thread.
            self.waiting().writing = false;
            self.idle.notify_all();
            eprintln!("where a divider was left could not be written down: {error}");
        }
    }

    /// Drain queued changes in a loop as the active writer until empty; failed writes are logged to
    /// stderr and not retried until the next move.
    fn write_waiting(&self) {
        let _unwinding = Unwinding(self);
        loop {
            let changes = {
                let mut waiting = self.waiting();
                if waiting.changes.is_empty() {
                    waiting.writing = false;
                    self.idle.notify_all();
                    return;
                }
                std::mem::take(&mut waiting.changes)
            };
            if let Err(error) = self.store.write(&changes) {
                eprintln!("where a divider was left could not be written down: {error}");
            }
        }
    }

    /// Wait until no writer holds the session, then hold it: everything this
    /// process wrote down earlier is on the disk, or waiting to be taken.
    fn hold(&self) -> std::sync::MutexGuard<'_, Waiting> {
        let mut waiting = self.waiting();
        while waiting.writing {
            waiting = self
                .idle
                .wait(waiting)
                .unwrap_or_else(PoisonError::into_inner);
        }
        waiting.writing = true;
        waiting
    }

    /// Write `change`, after everything waiting before it, on this thread.
    fn write_now(&self, change: Option<(&str, Option<i32>)>) -> Result<(), String> {
        let mut waiting = self.hold();
        if let Some((name, size)) = change {
            waiting.changes.insert(name.to_owned(), size);
        }
        let changes = std::mem::take(&mut waiting.changes);
        drop(waiting);
        let _unwinding = Unwinding(self);
        let written = if changes.is_empty() {
            Ok(())
        } else {
            self.store.write(&changes)
        };
        // Whatever arrived meanwhile is this thread's to write as well.
        self.write_waiting();
        written
    }
}

/// A writer that unwinds lets the session go, so no caller waits for it for
/// ever and the next divider moved starts another.
struct Unwinding<'a>(&'a Session);

impl Drop for Unwinding<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.waiting().writing = false;
            self.0.idle.notify_all();
        }
    }
}

/// Persistent divider position store; all Memory handles for a document in a process share one
/// Session so writes across windows serialize on one worker.
#[derive(Clone)]
pub struct Memory {
    session: Arc<Session>,
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Memory")
            .field("path", &self.session.path)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Memory {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.session, &other.session)
    }
}

impl Eq for Memory {}

impl Memory {
    /// The memory of the app whose state directory is called `directory`
    /// in this session; nothing for a session that names no state directory
    /// and no home to find one below.
    #[must_use]
    pub fn of_session(directory: &str) -> Option<Self> {
        Document::of_session(Home::State, directory, MEMORY_FILE).map(Self::of_document)
    }

    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self::of_document(Document::at(path))
    }

    fn of_document(document: Document<Positions>) -> Self {
        Self {
            session: Session::of_document(document),
        }
    }

    /// Synchronously flush pending writes and read divider name's saved size; blocks on storage, so
    /// UI threads must use Memory::recall_later instead.
    #[must_use]
    pub fn recall(&self, name: &str) -> Option<i32> {
        if let Err(error) = self.session.write_now(None) {
            eprintln!("where a divider was left could not be written down: {error}");
        }
        self.session
            .store
            .read()
            .ok()
            .flatten()
            .and_then(|positions| positions.panes.get(name).copied())
    }

    /// Asynchronously read all saved divider positions on a worker, invoking wake when Recall::poll
    /// is ready or the worker stops; concurrent writes are not awaited and win via
    /// SplitPane::adopt_recalled.
    pub fn recall_later(&self, wake: impl FnOnce() + Send + 'static) -> Recall {
        let (send, answer) = std::sync::mpsc::channel();
        let session = self.session.clone();
        let started = self.session.executor.run(
            Box::new(move || {
                let positions = match session.store.read() {
                    Ok(positions) => positions.unwrap_or_default(),
                    Err(error) => {
                        eprintln!("where the dividers were left could not be read: {error}");
                        Positions::default()
                    }
                };
                let _ = send.send(positions);
                wake();
            }),
            false,
        );
        if let Err(error) = started {
            eprintln!("where the dividers were left could not be read: {error}");
        }
        Recall { answer }
    }

    /// Asynchronously persist name's size (or None to clear) on a worker without blocking; pending
    /// updates coalesce to the latest value per divider.
    pub fn write_later(&self, name: &str, size: Option<i32>) {
        self.session.write_later(name, size);
    }

    /// Synchronously write name's size (or None to clear) after flushing prior pending writes;
    /// unreadable files are quarantined and replaced. Returns Err if writing fails.
    pub fn remember(&self, name: &str, size: Option<i32>) -> Result<(), String> {
        self.session.write_now(Some((name, size)))
    }
}

pub struct Recall {
    answer: std::sync::mpsc::Receiver<Positions>,
}

impl Recall {
    /// Non-blocking check for the async recall result; returns empty Recalled (default placement)
    /// if the worker failed to read or stopped.
    #[must_use]
    pub fn poll(&self) -> Option<Recalled> {
        match self.answer.try_recv() {
            Ok(positions) => Some(Recalled { positions }),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Recalled {
                positions: Positions::default(),
            }),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recalled {
    positions: Positions,
}

impl Recalled {
    #[must_use]
    pub fn of(&self, name: &str) -> Option<i32> {
        self.positions.panes.get(name).copied()
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Condvar, Mutex, PoisonError};

    use super::{apply, Changes, Executor, Memory, Positions, Session, Store};

    type Job = Box<dyn FnOnce() + Send>;

    #[derive(Default)]
    struct Held {
        positions: Mutex<Positions>,
        jobs: Mutex<VecDeque<Job>>,
        writes: Mutex<Vec<Changes>>,
        reads: Mutex<usize>,
        refusing: Mutex<Option<String>>,
    }

    impl Store for Arc<Held> {
        fn read(&self) -> Result<Option<Positions>, String> {
            *self.reads.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            Ok(Some(
                self.positions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            ))
        }

        fn write(&self, changes: &Changes) -> Result<(), String> {
            self.writes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(changes.clone());
            if let Some(reason) = self
                .refusing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            {
                return Err(reason);
            }
            apply(
                &mut self
                    .positions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
                changes,
            );
            Ok(())
        }
    }

    impl Executor for Arc<Held> {
        fn run(&self, job: Job, _drained: bool) -> Result<(), String> {
            self.jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(job);
            Ok(())
        }
    }

    /// A panes document held in memory, whose reads and writes wait until
    /// the test runs them: storage that has not answered yet, for as long as
    /// a test likes.
    #[derive(Clone, Default)]
    pub struct SteppedStore {
        held: Arc<Held>,
    }

    impl SteppedStore {
        #[must_use]
        pub fn holding(panes: &[(&str, i32)]) -> Self {
            let store = Self::default();
            store
                .held
                .positions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .panes = panes
                .iter()
                .map(|(name, size)| ((*name).to_owned(), *size))
                .collect();
            store
        }

        /// A memory written down here. Each call is a session of its own, as
        /// each document is.
        #[must_use]
        pub fn memory(&self) -> Memory {
            Memory {
                session: Arc::new(Session {
                    path: None,
                    store: Box::new(self.held.clone()),
                    executor: Box::new(self.held.clone()),
                    state: Mutex::default(),
                    idle: Condvar::new(),
                }),
            }
        }

        #[must_use]
        pub fn waiting(&self) -> usize {
            self.held
                .jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
        }

        /// Run the oldest waiting work on this thread; answers whether there
        /// was any.
        pub fn step(&self) -> bool {
            let job = self
                .held
                .jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            let Some(job) = job else {
                return false;
            };
            job();
            true
        }

        pub fn settle(&self) {
            while self.step() {}
        }

        /// Throw away the waiting work unrun, as a worker that stopped.
        pub fn stop_waiting(&self) {
            let jobs = std::mem::take(
                &mut *self
                    .held
                    .jobs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
            drop(jobs);
        }

        /// Every write so far, in order, each with the changes it merged.
        #[must_use]
        pub fn writes(&self) -> Vec<BTreeMap<String, Option<i32>>> {
            self.held
                .writes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        #[must_use]
        pub fn reads(&self) -> usize {
            *self
                .held
                .reads
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        }

        #[must_use]
        pub fn panes(&self) -> BTreeMap<String, i32> {
            self.held
                .positions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .panes
                .clone()
        }

        /// Refuse every write from now on with `reason`, or take them again.
        pub fn refuse_writes(&self, reason: Option<&str>) {
            *self
                .held
                .refusing
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = reason.map(str::to_owned);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Directory;

    fn style() -> SplitStyle {
        SplitStyle {
            thickness: 1,
            reach: 3,
            line: Some(0xff11_2233),
            active: 0xff44_5566,
            active_width: 3,
            focused: 0xff77_8899,
        }
    }
    fn sidebar() -> SplitPane {
        SplitPane::new("sidebar", Orientation::SideBySide, Kept::First, || {
            Sizes::new(200, 120, 300)
        })
    }
    fn area() -> Rect {
        Rect::new(10, 20, 801, 400)
    }
    fn press(time: u32) -> PointerEventKind {
        PointerEventKind::Press {
            time,
            button: BTN_LEFT,
            serial: 1,
        }
    }
    fn release() -> PointerEventKind {
        PointerEventKind::Release {
            time: 0,
            button: BTN_LEFT,
            serial: 2,
        }
    }
    fn motion() -> PointerEventKind {
        PointerEventKind::Motion { time: 0 }
    }
    fn latest(pairs: &[(&str, Option<i32>)]) -> BTreeMap<String, Option<i32>> {
        pairs.iter().map(|(n, s)| ((*n).to_owned(), *s)).collect()
    }

    #[test]
    fn layout_grip_scale_min_max_share_and_recalled_memory() {
        let gap = |thickness| SplitStyle {
            thickness,
            ..style()
        };
        let s = sidebar().layout(area(), 1, &gap(10));
        assert_eq!((s.grip, s.divider.width), (s.divider, 10));
        assert_eq!(
            sidebar().layout(area(), 1, &gap(2)).grip,
            Rect::new(208, 20, 6, 400)
        );
        assert_eq!(
            sidebar().layout(area(), 1, &gap(0)).grip,
            Rect::new(207, 20, 6, 400)
        );

        let s = sidebar().layout(area(), 1, &style());
        assert_eq!(
            (s.first, s.divider),
            (Rect::new(10, 20, 200, 400), Rect::new(210, 20, 1, 400))
        );
        assert_eq!(
            (s.second, s.grip),
            (Rect::new(211, 20, 600, 400), Rect::new(207, 20, 7, 400))
        );
        let preview = SplitPane::new("preview", Orientation::SideBySide, Kept::Second, || {
            Sizes::new(250, 100, 200)
        })
        .layout(area(), 1, &style());
        assert_eq!(
            (
                preview.second.width,
                preview.second.right(),
                preview.first.width
            ),
            (250, area().right(), 550)
        );
        let reading = SplitPane::new("list", Orientation::Stacked, Kept::First, || {
            Sizes::new(150, 60, 100)
        })
        .layout(area(), 1, &style());
        assert_eq!(
            (reading.first, reading.divider, reading.second),
            (
                Rect::new(10, 20, 801, 150),
                Rect::new(10, 170, 801, 1),
                Rect::new(10, 171, 801, 249)
            )
        );
        let scaled = sidebar().layout(Rect::new(0, 0, 1602, 800), 2, &style());
        assert_eq!(
            (scaled.first.width, scaled.divider, scaled.grip),
            (400, Rect::new(400, 0, 2, 800), Rect::new(394, 0, 14, 800))
        );

        let mem = Memory::at("/a/path/that/cannot/be/read");
        let pane = SplitPane::new("laps", Orientation::Stacked, Kept::Second, || {
            Sizes::new(100, 40, 40)
        });
        assert_eq!(
            pane.clone().with_recalled_memory(&mem, Some(180)).chosen(),
            Some(180)
        );
        let moved = pane.with_recalled_memory(&mem, Some(220));
        assert_eq!((moved.chosen(), moved.memory), (Some(220), Some(mem)));

        let mut list = SplitPane::new("list", Orientation::SideBySide, Kept::First, || {
            Sizes::share(0.42, 300, 460, 200, 300)
        });
        let at = |l: &SplitPane, w: i32| {
            l.layout(Rect::new(0, 0, w + 1, 100), 1, &style())
                .first
                .width
        };
        assert_eq!(
            (at(&list, 900), at(&list, 600), at(&list, 1400)),
            (378, 300, 460)
        );
        list.chosen = Some(250);
        assert_eq!((at(&list, 900), at(&list, 1400)), (250, 250));

        let mut pane = sidebar();
        pane.chosen = Some(700);
        assert_eq!(pane.layout(area(), 1, &style()).first.width, 500);
        pane.chosen = Some(20);
        assert_eq!(pane.layout(area(), 1, &style()).first.width, 120);
        let narrow = sidebar().layout(Rect::new(0, 0, 351, 100), 1, &style());
        assert_eq!((narrow.first.width, narrow.second.width), (50, 300));
        let tiny = sidebar().layout(Rect::new(0, 0, 100, 100), 1, &style());
        assert_eq!((tiny.first.width, tiny.second.width), (0, 99));
        let most = SplitPane::new("sidebar", Orientation::SideBySide, Kept::First, || {
            Sizes::new(400, 100, 100).at_most(250)
        });
        assert_eq!(most.layout(area(), 1, &style()).first.width, 250);
    }

    #[test]
    fn pointer_drag_off_grip_double_click_hold_and_keys() {
        let scratch = Directory::new("split-pane-interact");
        let memory = Memory::at(scratch.join("panes.json"));
        let st = style();
        let lay = |p: &SplitPane| p.layout(area(), 1, &st);

        let mut pane = sidebar().remembered_in(&memory);
        let sp = lay(&pane);
        assert_eq!(
            pane.pointer_at(&sp, (212.0, 50.0), &motion()),
            Pointed {
                taken: false,
                redraw: true
            }
        );
        assert_eq!(
            (pane.cursor(), pane.look()),
            (Some(CursorShape::ColumnResize), Look::Hovered)
        );
        assert!(
            pane.pointer_at(&sp, (212.0, 50.0), &press(100)).taken
                && pane.is_held()
                && pane.look() == Look::Held
        );
        assert_eq!(
            pane.pointer_at(&sp, (262.0, 50.0), &motion()),
            Pointed {
                taken: true,
                redraw: true
            }
        );
        assert_eq!((pane.size(800), lay(&pane).first.width), (250, 250));
        let sp = lay(&pane);
        pane.pointer_at(&sp, (900.0, 50.0), &motion());
        assert_eq!(pane.size(800), 500);
        pane.pointer_at(&sp, (-50.0, 50.0), &motion());
        assert_eq!(pane.size(800), 120);
        pane.pointer_at(&sp, (302.0, 50.0), &motion());
        assert_eq!(memory.recall("sidebar"), None);
        assert!(pane.pointer_at(&sp, (302.0, 50.0), &release()).taken && !pane.is_held());
        assert_eq!((pane.size(800), memory.recall("sidebar")), (290, Some(290)));
        assert_eq!(lay(&sidebar().remembered_in(&memory)).first.width, 290);

        let mut p = sidebar();
        let sp = lay(&p);
        assert!(
            !p.pointer_at(&sp, (100.0, 50.0), &press(5)).taken
                && !p.is_held()
                && p.cursor().is_none()
        );
        let right = PointerEventKind::Press {
            time: 5,
            button: smithay_client_toolkit::seat::pointer::BTN_RIGHT,
            serial: 3,
        };
        assert!(!p.pointer_at(&sp, (212.0, 50.0), &right).taken);

        memory.remember("sidebar", Some(333)).unwrap();
        let mut p = sidebar().remembered_in(&memory);
        assert_eq!(p.size(800), 333);
        let sp = lay(&p);
        let on = f64::from(sp.divider.x);
        p.pointer_at(&sp, (on, 50.0), &press(1000));
        p.pointer_at(&sp, (on, 50.0), &release());
        assert_eq!(p.size(800), 333);
        p.pointer_at(&sp, (on + 1.0, 50.0), &press(1300));
        assert_eq!(
            (p.size(800), p.chosen(), memory.recall("sidebar")),
            (200, None, None)
        );
        p.pointer_at(&sp, (on, 50.0), &release());
        p.chosen = Some(300);
        let sp = lay(&p);
        let on = f64::from(sp.divider.x);
        p.pointer_at(&sp, (on, 50.0), &press(5000));
        p.pointer_at(&sp, (on, 50.0), &release());
        p.pointer_at(&sp, (on, 50.0), &press(5401));
        assert_eq!(p.size(800), 300);

        let mut p = sidebar();
        p.chosen = Some(300);
        let sp = lay(&p);
        let on = f64::from(sp.divider.x);
        for _ in 0..2 {
            assert!(p.take_hold(&sp, on, 50.0).taken && p.is_held() && p.has_keys());
            p.release();
        }
        assert_eq!(p.size(800), 300);
        p.pointer_at(&sp, (on, 50.0), &press(0));
        p.pointer_at(&sp, (on, 50.0), &release());
        assert!(p.size(800) == 300 && !p.take_hold(&sp, on + 40.0, 50.0).taken && !p.has_keys());
        p.put_back();
        assert_eq!(p.size(800), 200);

        let key_mem = Memory::at(scratch.join("keys.json"));
        let mut p = sidebar().remembered_in(&key_mem);
        let (fine, coarse) = (
            seeddesk_ui::appearance::metric(8),
            seeddesk_ui::appearance::metric(48),
        );
        assert!(!p.key(&lay(&p), Key::Right, false));
        assert!(hand_keys(&mut [&mut p]) && p.look() == Look::Focused);
        for (k, sh, exp) in [
            (Key::Right, false, 200 + fine),
            (Key::Right, true, 200 + fine + coarse),
            (Key::PageUp, false, 200 + fine),
            (Key::Up, false, 200),
            (Key::Down, false, 200 + fine),
            (Key::End, false, 500),
            (Key::Home, false, 120),
        ] {
            assert!(p.key(&lay(&p), k, sh) && p.size(800) == exp, "{k:?}");
        }
        assert!(
            p.key(&lay(&p), Key::Escape, false)
                && !p.has_keys()
                && p.chosen().is_none()
                && key_mem.recall("sidebar").is_none()
        );
        p.take_keys();
        p.key(&lay(&p), Key::Left, false);
        assert!(
            p.key(&lay(&p), Key::Enter, false)
                && !p.has_keys()
                && key_mem.recall("sidebar") == Some(200 - fine)
        );
        p.take_keys();
        assert!(!p.key(&lay(&p), Key::Character, false) && !p.has_keys());

        let mut stacked = SplitPane::new("reading", Orientation::Stacked, Kept::Second, || {
            Sizes::new(150, 60, 100)
        });
        stacked.take_keys();
        assert!(
            stacked.key(&lay(&stacked), Key::Up, false)
                && (stacked.size(800), stacked.cursor()) == (150 + fine, None)
        );
        stacked.hovered = true;
        assert_eq!(stacked.cursor(), Some(CursorShape::RowResize));

        let mk_second = || {
            SplitPane::new("preview", Orientation::SideBySide, Kept::Second, || {
                Sizes::new(200, 100, 100)
            })
        };
        let (mut first, mut second) = (sidebar(), mk_second());
        assert!(
            hand_keys(&mut [&mut first, &mut second]) && first.has_keys() && !second.has_keys()
        );
        assert!(
            hand_keys(&mut [&mut first, &mut second]) && !first.has_keys() && second.has_keys()
        );
        assert!(
            !hand_keys(&mut [&mut first, &mut second]) && !first.has_keys() && !second.has_keys()
        );
        first.take_keys();
        let sp = lay(&first);
        assert_eq!(
            first.pointer_at(&sp, (500.0, 50.0), &press(1)),
            Pointed {
                taken: false,
                redraw: true
            }
        );
        assert!(
            !first.has_keys()
                && first.pointer_at(&sp, (210.0, 50.0), &press(9)).taken
                && first.has_keys()
        );

        let (mut first, mut second) = (sidebar(), mk_second());
        let (one, two) = (lay(&first), lay(&second));
        assert!(!key_in_window(
            &mut [(&mut first, &one), (&mut second, &two)],
            Key::Right,
            false
        ));
        assert!(key_in_window(
            &mut [(&mut first, &one), (&mut second, &two)],
            Key::F8,
            false
        ));
        assert!(key_in_window(
            &mut [(&mut first, &one), (&mut second, &two)],
            Key::Right,
            false
        ));
        assert_eq!((first.size(800), second.chosen()), (200 + fine, None));
        assert!(
            key_in_window(
                &mut [(&mut first, &one), (&mut second, &two)],
                Key::F8,
                false
            ) && second.has_keys()
                && !first.has_keys()
        );
        assert!(
            key_in_window(
                &mut [(&mut first, &one), (&mut second, &two)],
                Key::F8,
                false
            ) && !second.has_keys()
        );
        assert!(!key_in_window(&mut [], Key::F8, false));
    }

    #[test]
    fn paint_looks_and_inspect() {
        let st = style();
        let paint_split = |split: &Split, look: Look| {
            crate::test_harness::TestFrame::paint(821, 440, Some(theme::role_background()), |c| {
                split.paint(c, look, &st)
            })
            .keep()
        };
        let split = sidebar().layout(area(), 1, &st);
        let bg = theme::role_background();
        let idle = paint_split(&split, Look::Idle);
        assert_eq!(
            (
                idle.pixel(210, 100),
                idle.pixel(209, 100),
                idle.pixel(211, 100)
            ),
            (0xff11_2233, bg, bg)
        );
        let hovered = paint_split(&split, Look::Hovered);
        assert!((209..=211).all(|x| hovered.pixel(x, 100) == 0xff44_5566));
        assert_eq!((hovered.pixel(208, 100), hovered.pixel(212, 100)), (bg, bg));
        assert_eq!(
            paint_split(&split, Look::Focused).pixel(210, 100),
            0xff77_8899
        );
        let edge = sidebar().layout(area(), 1, &st.on_the_edge());
        assert!(edge.divider.is_empty() && paint_split(&edge, Look::Idle).pixel(210, 100) == bg);

        let placed = widget_source!(Definition);
        let words = Described {
            first: "Folders",
            second: "Messages",
            placed,
        };
        let mut nodes = Hierarchy::new();
        assert!(
            !split.inspect(&mut nodes, words, 100.0, 50.0)
                && split.inspect(&mut nodes, words, 208.0, 50.0)
        );
        let ans = nodes.finish(208.0, 50.0).unwrap();
        assert_eq!(ans.nodes.len(), 1);
        let n = &ans.nodes[0];
        assert_eq!(
            (n.label.as_str(), n.role, n.interactive, n.sources[0]),
            ("Divider between Folders and Messages", ROLE, true, placed)
        );
        assert!(interaction(true).focused == Some(true) && !interaction(false).supports_press);
    }

    #[test]
    fn memory_persistence_stepped_store_async_merge_refusal_and_recalls() {
        let st = style();
        let lay = |p: &SplitPane| p.layout(area(), 1, &st);
        let scratch = Directory::new("split-pane-memory");
        let path = scratch.join("panes.json");
        #[allow(clippy::disallowed_methods)]
        std::fs::write(
            &path,
            r#"{"schema": 1, "panes": {"sidebar": 240, "list": -5, "wide": 99999999}}"#,
        )
        .unwrap();
        let mem = Memory::at(&path);
        assert_eq!(
            (
                mem.recall("sidebar"),
                mem.recall("list"),
                mem.recall("wide")
            ),
            (Some(240), None, None)
        );
        mem.remember("list", Some(80)).unwrap();
        assert_eq!(
            (mem.recall("list"), mem.recall("sidebar")),
            (Some(80), Some(240))
        );
        mem.remember("list", None).unwrap();
        assert_eq!(mem.recall("list"), None);
        #[allow(clippy::disallowed_methods)]
        std::fs::write(&path, "not a document").unwrap();
        assert_eq!(
            (
                mem.recall("sidebar"),
                sidebar().remembered_in(&mem).size(800)
            ),
            (None, 200)
        );
        mem.remember("sidebar", Some(260)).unwrap();
        assert_eq!(mem.recall("sidebar"), Some(260));
        assert_eq!(
            std::fs::read_to_string(scratch.join("panes.json.unreadable")).unwrap(),
            "not a document"
        );

        let spath = scratch.join("session.json");
        let smem = Memory::at(&spath);
        assert!(smem == Memory::at(&spath) && smem != Memory::at(scratch.join("other.json")));
        Document::<Positions>::at(&spath)
            .save(&Positions {
                panes: BTreeMap::from([("list".to_owned(), 80)]),
            })
            .unwrap();
        smem.write_later("sidebar", Some(250));
        smem.remember("sidebar", Some(260)).unwrap();
        assert_eq!(
            (smem.recall("sidebar"), smem.recall("list")),
            (Some(260), Some(80))
        );
        smem.write_later("sidebar", None);
        assert_eq!(
            (smem.recall("sidebar"), smem.recall("list")),
            (None, Some(80))
        );

        let store = test::SteppedStore::default();
        let mem = store.memory();
        let mut pane = sidebar().attached_to(&mem);
        let sp = lay(&pane);
        pane.pointer_at(&sp, (212.0, 50.0), &press(100));
        pane.pointer_at(&sp, (262.0, 50.0), &motion());
        pane.pointer_at(&sp, (262.0, 50.0), &release());
        assert_eq!(
            (pane.size(800), store.waiting(), store.writes().is_empty()),
            (250, 1, true)
        );
        pane.key(&lay(&pane), Key::Right, false);
        assert!(pane.key(&lay(&pane), Key::Enter, false));
        pane.take_keys();
        pane.key(&lay(&pane), Key::Right, false);
        assert!(pane.key(&lay(&pane), Key::Tab, false));
        pane.take_keys();
        pane.key(&lay(&pane), Key::Left, false);
        assert!(pane.give_keys_back());
        let sp = lay(&pane);
        let on = f64::from(sp.divider.x);
        pane.pointer_at(&sp, (on, 50.0), &press(5000));
        pane.pointer_at(&sp, (on, 50.0), &release());
        pane.pointer_at(&sp, (on, 50.0), &press(5100));
        assert!(
            pane.chosen().is_none()
                && store.waiting() == 1
                && store.writes().is_empty()
                && store.reads() == 0
        );
        store.settle();
        assert_eq!(store.writes(), vec![latest(&[("sidebar", None)])]);
        assert!(store.panes().is_empty());
        pane.take_keys();
        pane.key(&lay(&pane), Key::Right, false);
        pane.key(&lay(&pane), Key::Enter, false);
        assert_eq!(store.waiting(), 1);
        store.settle();
        assert_eq!(
            (store.panes().get("sidebar"), store.writes().len()),
            (Some(&(200 + seeddesk_ui::appearance::metric(8))), 2)
        );

        let store = test::SteppedStore::holding(&[("sidebar", 260)]);
        let mem = store.memory();
        let mut p = sidebar().with_recalled_memory(&mem, Some(260));
        p.take_keys();
        p.key(&lay(&p), Key::End, false);
        assert!(
            p.size(800) == 500 && p.key(&lay(&p), Key::Escape, false) && p.chosen() == Some(260)
        );
        assert!(store.waiting() == 0 && store.writes().is_empty());

        let store = test::SteppedStore::holding(&[("other", 90)]);
        let mem = store.memory();
        let mut first = sidebar().attached_to(&mem);
        let mut second = SplitPane::new("list", Orientation::Stacked, Kept::Second, || {
            Sizes::new(100, 40, 40)
        })
        .attached_to(&mem);
        first.chosen = Some(240);
        first.write_down();
        second.chosen = Some(120);
        second.write_down();
        first.chosen = Some(250);
        first.write_down();
        assert_eq!(store.waiting(), 1);
        store.settle();
        assert_eq!(
            store.writes(),
            vec![latest(&[("list", Some(120)), ("sidebar", Some(250))])]
        );
        assert_eq!(
            store.panes(),
            BTreeMap::from([
                ("list".into(), 120),
                ("other".into(), 90),
                ("sidebar".into(), 250)
            ])
        );

        let store = test::SteppedStore::default();
        let mem = store.memory();
        let mut p = sidebar().attached_to(&mem);
        store.refuse_writes(Some("the disk is full"));
        p.chosen = Some(240);
        p.write_down();
        store.settle();
        assert!(p.chosen() == Some(240) && store.panes().is_empty());
        store.refuse_writes(None);
        p.chosen = Some(250);
        p.write_down();
        store.settle();
        assert_eq!(
            (store.writes().last(), store.panes().get("sidebar")),
            (Some(&latest(&[("sidebar", Some(250))])), Some(&250))
        );

        let store = test::SteppedStore::holding(&[("sidebar", 300)]);
        let mem = store.memory();
        let mut untouched = sidebar().attached_to(&mem);
        let recall = mem.recall_later(|| {});
        assert!(recall.poll().is_none() && store.step());
        let recalled = recall.poll().unwrap();
        assert!(
            recalled.of("sidebar") == Some(300)
                && untouched.adopt_recalled(&mem, recalled.of("sidebar"))
                && untouched.size(800) == 300
        );

        let mut moved = sidebar().attached_to(&mem);
        let recall = mem.recall_later(|| {});
        let sp = lay(&moved);
        moved.pointer_at(&sp, (212.0, 50.0), &press(100));
        moved.pointer_at(&sp, (232.0, 50.0), &motion());
        moved.pointer_at(&sp, (232.0, 50.0), &release());
        store.settle();
        assert!(!moved.adopt_recalled(&mem, recall.poll().unwrap().of("sidebar")));
        assert_eq!(
            (moved.size(800), store.panes().get("sidebar")),
            (220, Some(&220))
        );

        let mut held = sidebar().attached_to(&mem);
        let sp = lay(&held);
        held.pointer_at(&sp, (212.0, 50.0), &press(100));
        assert!(!held.adopt_recalled(&mem, Some(300)) && held.chosen().is_none());

        let mut put_back = sidebar().attached_to(&mem);
        put_back.put_back();
        assert!(
            !put_back.adopt_recalled(&mem, Some(300))
                && put_back.chosen().is_none()
                && put_back.touched()
        );

        let store = test::SteppedStore::holding(&[("sidebar", 300)]);
        let recall = store.memory().recall_later(|| {});
        assert!(recall.poll().is_none());
        store.stop_waiting();
        assert_eq!(
            (recall.poll(), store.reads()),
            (Some(Recalled::default()), 0)
        );
    }
}
