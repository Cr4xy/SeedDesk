//! A slider: a rail with a handle on it that sets a value between two ends.
//!
//! One slider is the same everywhere: its handle travels inside the rail,
//! so the lowest value has the handle at the left end and the
//! highest at the right end, and the value under a point is the value the
//! handle would stand at there.
//!
//! Holding is the shared scrollbar's ([`crate::scrollbar`]). A press on the
//! handle takes hold of it where it was pressed and moves nothing; a press on
//! the rail beside it brings the handle's middle to the pointer at once.
//! Either way the handle then follows the pointer, keeping the grip it was
//! taken by, for as long as the button is down — past either end and outside
//! the window as well, where it holds that end.
//!
//! A slider knows nothing about what it sets. Its [`Range`] is in whatever
//! unit the caller keeps the value in — a percentage, decibels, notches of a
//! scale, a share of the whole — and every value it answers is in that unit,
//! on a whole step of it when the range has steps. The keys and the wheel are
//! answered here as well, so a slider moves by the same steps whichever way it
//! is moved: [`Range::key`] and [`Range::wheel`].
//!
//! A window keeps the value and lays a [`Slider`] out over it each time it
//! paints or reads the pointer, as it does a scrollbar.
//!
//! A playhead is a slider too: where something that plays over time has got,
//! which the pointer takes hold of to jump about in it. A song's position and
//! a video's playhead on its timeline use the same dragging behavior.
//! Here a playhead is a [`SliderStyle`]: the
//! [`playhead`](SliderStyle::playhead) one runs along a thin rail filled as
//! far as it has played, with a small knob that swells under the pointer;
//! the [`timeline`](SliderStyle::timeline) one runs along a ruler with ticks
//! on it, as a [`Marker::Line`] reaching down across the timeline's tracks.
//! A timeline shows only part of what it runs over, so a slider can be told
//! which part its rail shows ([`Slider::showing`]); a value off either end is
//! still one it can stand at, and a pointer held past an end reads on past
//! it, so a playhead dragged past the edge of a timeline carries on along it.

use seeddesk_ui::{hover_tint_argb, ButtonState};

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::geom::{whole_pixel, Rect};
use crate::keys::Key;
use crate::looks;
use crate::text::Text;
use crate::theme;
use crate::widget::{WidgetInteractionState, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

/// The role a **Point at...** answer and an inventory give a slider, a
/// playhead's included.
pub const ROLE: &str = "slider";

const MARK_REACH: i32 = 3;

const TICK_LENGTH: i32 = 5;

const TICK_LABEL_GAP: i32 = 3;

const FLAG_INSET: i32 = 1;

/// The red a timeline's playhead is drawn in, which nothing else on a
/// timeline wears, so the moment it stands at is found at a glance.
#[allow(dead_code)] // Compiled Original fallback.
const PLAYHEAD: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .slider_playhead
    .argb();

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub low: f64,
    pub high: f64,
    /// The whole step every value is a multiple of, counted from `low`, or
    /// nothing for a slider that sets any value at all.
    pub step: Option<f64>,
}

impl Range {
    #[must_use]
    pub const fn new(low: f64, high: f64) -> Self {
        Self {
            low,
            high,
            step: None,
        }
    }

    #[must_use]
    pub const fn stepped(self, step: f64) -> Self {
        Self {
            step: Some(step),
            ..self
        }
    }

    #[must_use]
    pub fn settle(self, value: f64) -> f64 {
        let (low, high) = self.ends();
        if value.is_nan() {
            return low;
        }
        let value = value.clamp(low, high);
        match self.step {
            Some(step) if step > 0.0 => {
                let stepped = (low + ((value - low) / step).round() * step).min(high);
                // The last step may stop short of the high end; the high end
                // is still somewhere the handle can go, and the nearer of the
                // two is where it goes.
                if high - value < (value - stepped).abs() {
                    high
                } else {
                    stepped
                }
            }
            _ => value,
        }
    }

    #[must_use]
    pub fn share(self, value: f64) -> f64 {
        let (low, high) = self.ends();
        if high <= low {
            return 0.0;
        }
        ((value - low) / (high - low)).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn at_share(self, share: f64) -> f64 {
        let (low, high) = self.ends();
        let share = if share.is_nan() {
            0.0
        } else {
            share.clamp(0.0, 1.0)
        };
        self.settle(low + (high - low) * share)
    }

    #[must_use]
    pub fn nudged(self, value: f64, by: f64) -> f64 {
        self.settle(value + by)
    }

    #[must_use]
    pub fn key(self, value: f64, key: Key, steps: Steps) -> Option<f64> {
        let (low, high) = self.ends();
        Some(match key {
            Key::Right | Key::Up => self.nudged(value, steps.fine),
            Key::Left | Key::Down => self.nudged(value, -steps.fine),
            Key::PageUp => self.nudged(value, steps.coarse),
            Key::PageDown => self.nudged(value, -steps.coarse),
            Key::Home => low,
            Key::End => high,
            _ => return None,
        })
    }

    /// Where the wheel takes a slider the pointer is over: `notches` turned
    /// towards the person — down a page — lower the value by `step` each, and
    /// turned away from them raise it, the way every mixer's wheel turns.
    #[must_use]
    pub fn wheel(self, value: f64, notches: i32, step: f64) -> f64 {
        self.nudged(value, -f64::from(notches) * step)
    }

    fn ends(self) -> (f64, f64) {
        if self.high < self.low {
            (self.high, self.low)
        } else {
            (self.low, self.high)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Steps {
    pub fine: f64,
    pub coarse: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Track {
    Rail,
    /// Timeline ruler filling the whole band with ticks along its foot; intentionally never filled.
    Ruler,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// A handle that travels inside the rail: its left edge is the rail's at
    /// the low end, and its right edge the rail's at the high end.
    Handle,
    /// A line through the value's very point, running from the top of the
    /// band down across whatever the slider is the playhead of, carrying the
    /// handle at the top of the band as the flag it is taken hold of by.
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SliderStyle {
    pub track: Track,
    pub marker: Marker,
    /// Rail height, face color, and edge color; rulers fill the full band and draw rail_edge along
    /// the foot.
    pub rail_height: i32,
    pub rail: u32,
    pub rail_edge: u32,
    pub fill: u32,
    /// The line across the rail at a value it marks, and a ruler's ticks.
    pub mark: u32,
    pub label: u32,
    pub handle_width: i32,
    pub handle_height: i32,
    pub handle_radius: i32,
    /// Extra padding added on every side of the handle while hovered or pressed.
    pub grow: i32,
    /// Handle colors (idle, pressed, disabled); hover uses the standard button hover tint, and
    /// Marker::Line shares its flag's color.
    pub handle: u32,
    pub handle_pressed: u32,
    pub handle_disabled: u32,
}

impl SliderStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            track: Track::Rail,
            marker: Marker::Handle,
            rail_height: seeddesk_ui::appearance::metric(6),
            rail: theme::role_field(),
            rail_edge: theme::role_field_edge(),
            fill: theme::progress(),
            mark: theme::role_text_disabled(),
            label: theme::role_text_muted(),
            handle_width: seeddesk_ui::appearance::metric(10),
            handle_height: seeddesk_ui::appearance::metric(18),
            handle_radius: seeddesk_ui::appearance::theme::with(|t| {
                t.shape.widgets.slider_handle_radius
            }),
            grow: 0,
            handle: theme::role_text(),
            handle_pressed: theme::progress(),
            handle_disabled: theme::role_text_disabled(),
        }
    }

    #[must_use]
    pub fn playhead() -> Self {
        let knob = seeddesk_ui::appearance::metric(6);
        Self {
            rail_height: 4,
            rail: theme::role_progress_track(),
            rail_edge: theme::role_progress_track(),
            handle_width: knob,
            handle_height: 4 + MARK_REACH * 2,
            handle_radius: knob / 2,
            grow: 1,
            handle_pressed: theme::role_text(),
            ..Self::standard()
        }
    }

    #[must_use]
    pub fn timeline() -> Self {
        Self {
            track: Track::Ruler,
            marker: Marker::Line,
            rail: theme::role_chrome(),
            rail_edge: theme::role_divider(),
            handle_width: 11,
            handle_height: 10,
            handle_radius: seeddesk_ui::appearance::theme::with(|t| {
                t.shape.widgets.slider_handle_radius
            }),
            handle: role_playhead(),
            handle_pressed: role_playhead(),
            ..Self::standard()
        }
    }

    #[must_use]
    pub const fn filled_with(self, fill: u32) -> Self {
        Self { fill, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub state: ButtonState,
    pub mark: Option<f64>,
    /// Start value for the filled segment; None fills from the low end.
    pub from: Option<f64>,
}

impl Look {
    #[must_use]
    pub const fn new(state: ButtonState) -> Self {
        Self {
            state,
            mark: None,
            from: None,
        }
    }

    #[must_use]
    pub const fn marked(self, value: f64) -> Self {
        Self {
            mark: Some(value),
            ..self
        }
    }

    #[must_use]
    pub const fn filled_from(self, value: f64) -> Self {
        Self {
            from: Some(value),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    pub start: f64,
    /// How many pixels along the rail one unit of value takes.
    pub per_unit: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slider {
    /// Hit-test bounds, intentionally larger than the drawn rail for easier dragging.
    pub area: Rect,
    pub rail: Rect,
    pub handle: Rect,
    range: Range,
    value: f64,
    marker: Marker,
    shown: Option<Shown>,
    reach: i32,
}

impl Slider {
    #[must_use]
    pub fn new(area: Rect, range: Range, value: f64, style: &SliderStyle) -> Self {
        let value = range.settle(value);
        let rail = match style.track {
            Track::Rail => {
                let rail_height = style.rail_height.clamp(1, area.height.max(1));
                Rect::new(
                    area.x,
                    area.centre_y() - rail_height / 2,
                    area.width.max(0),
                    rail_height,
                )
            }
            Track::Ruler => Rect::new(area.x, area.y, area.width.max(0), area.height.max(0)),
        };
        let handle_width = style.handle_width.clamp(1, area.width.max(1));
        let handle_height = style.handle_height.clamp(1, area.height.max(1));
        let handle_y = match style.marker {
            Marker::Handle => area.centre_y() - handle_height / 2,
            Marker::Line => area.y + FLAG_INSET.min(area.height - handle_height).max(0),
        };
        let mut slider = Self {
            area,
            rail,
            handle: Rect::new(0, handle_y, handle_width, handle_height),
            range,
            value,
            marker: style.marker,
            shown: None,
            reach: area.bottom(),
        };
        slider.place_handle();
        slider
    }

    /// Show only the sub-range starting at shown.start with shown.per_unit px/unit. Off-rail values
    /// stay valid (marker hidden) and dragging past either end extrapolates so timelines can
    /// scroll.
    #[must_use]
    pub fn showing(mut self, shown: Shown) -> Self {
        self.shown = Some(shown);
        self.place_handle();
        self
    }

    /// The same slider with its line marker running down to `bottom`, across
    /// whatever it is the playhead of, rather than stopping at its own band.
    #[must_use]
    pub fn reaching(self, bottom: i32) -> Self {
        Self {
            reach: bottom.max(self.area.bottom()),
            ..self
        }
    }

    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    #[must_use]
    pub const fn range(&self) -> Range {
        self.range
    }

    /// Whether the handle travels inside a rail that shows the whole range,
    /// which is how every setting's slider is measured.
    fn travels(&self) -> bool {
        self.marker == Marker::Handle && self.shown.is_none()
    }

    fn travel(&self) -> i32 {
        (self.rail.width - self.handle.width).max(0)
    }

    fn left_of(&self, value: f64) -> i32 {
        self.rail.x + (f64::from(self.travel()) * self.range.share(value)).round() as i32
    }

    fn place_handle(&mut self) {
        self.handle.x = if self.travels() {
            self.left_of(self.value)
        } else {
            self.x_of(self.value) - self.handle.width / 2
        };
    }

    /// Where `value` stands along the rail, to a fraction of a pixel: the
    /// handle's middle, or the very point a line marker runs through.
    #[must_use]
    pub fn point_of(&self, value: f64) -> f64 {
        let rail_x = f64::from(self.rail.x);
        if let Some(shown) = self.shown {
            return rail_x + (value - shown.start) * shown.per_unit;
        }
        match self.marker {
            Marker::Handle => f64::from(self.left_of(value)) + f64::from(self.handle.width) / 2.0,
            Marker::Line => rail_x + f64::from(self.rail.width) * self.range.share(value),
        }
    }

    #[must_use]
    pub fn x_of(&self, value: f64) -> i32 {
        if self.travels() {
            self.left_of(value) + self.handle.width / 2
        } else {
            whole_pixel(self.point_of(value).round())
        }
    }

    /// The value the handle's middle would stand at with the pointer at `x`.
    #[must_use]
    pub fn value_at(&self, x: f64) -> f64 {
        let rail_x = f64::from(self.rail.x);
        if let Some(shown) = self.shown {
            if shown.per_unit.is_nan() || shown.per_unit <= 0.0 {
                return self.range.settle(shown.start);
            }
            return self
                .range
                .settle(shown.start + (x - rail_x) / shown.per_unit);
        }
        match self.marker {
            Marker::Handle => {
                let travel = self.travel();
                if travel <= 0 {
                    return self.range.settle(self.range.low);
                }
                let left = x - f64::from(self.handle.width) / 2.0 - rail_x;
                self.range.at_share(left / f64::from(travel))
            }
            Marker::Line => {
                if self.rail.width <= 0 {
                    return self.range.settle(self.range.low);
                }
                self.range
                    .at_share((x - rail_x) / f64::from(self.rail.width))
            }
        }
    }

    #[must_use]
    pub fn marker_shown(&self) -> bool {
        if self.travels() {
            return true;
        }
        let at = self.x_of(self.value);
        at >= self.rail.x && at <= self.rail.right()
    }

    #[must_use]
    pub fn press(&self, x: f64, y: f64) -> Option<Press> {
        if !self.area.holds(x, y) {
            return None;
        }
        if self.marker_shown() && self.handle.holds(x, y) {
            return Some(Press {
                hold: Hold {
                    grip: x - self.point_of(self.value),
                },
                value: None,
            });
        }
        Some(Press {
            hold: Hold { grip: 0.0 },
            value: Some(self.value_at(x)),
        })
    }

    pub fn paint(&self, canvas: &mut Canvas, look: Look, style: &SliderStyle) {
        self.paint_track(canvas, look, style);
        self.paint_marker(canvas, look, style);
    }

    /// Draw only the track, fill, and mark (without the marker) so timeline callers can paint
    /// tracks between the ruler and playhead.
    pub fn paint_track(&self, canvas: &mut Canvas, look: Look, style: &SliderStyle) {
        if self.area.is_empty() {
            return;
        }
        let rail = self.rail;
        match style.track {
            Track::Rail => {
                let mut filled = Rect::EMPTY;
                if look.state != ButtonState::Disabled {
                    let at = self.x_of(self.value);
                    let from = match look.from {
                        Some(from) => self.x_of(from),
                        None => rail.x,
                    };
                    let left = from.min(at).max(rail.x);
                    let right = from.max(at).min(rail.right());
                    if right >= left {
                        filled = Rect::new(left, rail.y, (right - left).max(1), rail.height);
                    }
                }
                let track = looks::widget()
                    .rest(looks::colour(style.rail))
                    .edge(1, looks::colour(style.rail_edge))
                    .selected(looks::colour(style.fill));
                looks::paint(canvas, 1.0, |canvas, theme| {
                    skin::slider_track(
                        canvas,
                        theme,
                        looks::area(rail),
                        looks::area(filled),
                        &track,
                    );
                });
                if let Some(mark) = look.mark {
                    canvas.fill(
                        Rect::new(
                            self.x_of(mark),
                            rail.y - MARK_REACH,
                            1,
                            rail.height + MARK_REACH * 2,
                        ),
                        style.mark,
                    );
                }
            }
            Track::Ruler => {
                canvas.fill(rail, style.rail);
                canvas.fill(
                    Rect::new(rail.x, rail.bottom() - 1, rail.width, 1),
                    style.rail_edge,
                );
                if let Some(mark) = look.mark {
                    let x = self.x_of(mark);
                    if x >= rail.x && x < rail.right() {
                        canvas.fill(Rect::new(x, rail.y, 1, rail.height), style.mark);
                    }
                }
            }
        }
    }

    pub fn paint_marker(&self, canvas: &mut Canvas, look: Look, style: &SliderStyle) {
        if self.area.is_empty() || !self.marker_shown() {
            return;
        }
        let face = match look.state {
            ButtonState::Disabled => style.handle_disabled,
            ButtonState::Pressed => style.handle_pressed,
            ButtonState::Hovered => hover_tint_argb(style.handle),
            ButtonState::Idle => style.handle,
        };
        let grow = match look.state {
            ButtonState::Hovered | ButtonState::Pressed => style.grow.max(0),
            ButtonState::Idle | ButtonState::Disabled => 0,
        };
        if self.marker == Marker::Line {
            canvas.fill(
                Rect::new(
                    self.x_of(self.value),
                    self.area.y,
                    1,
                    (self.reach - self.area.y).max(1),
                ),
                face,
            );
        }
        let handle = looks::widget()
            .mark(looks::colour(face))
            .corners(looks::rounded(style.handle_radius + grow));
        looks::paint(canvas, 1.0, |canvas, theme| {
            skin::slider_handle(
                canvas,
                theme,
                looks::area(self.handle.inset(-grow)),
                &handle,
                looks::state(look.state),
            );
        });
    }

    /// Draw ruler ticks and labels (no-op for Track::Rail), skipping off-rail ticks; tick positions
    /// are chosen by crate::chart::axis.
    pub fn paint_ticks<S: AsRef<str>>(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        ticks: impl IntoIterator<Item = (f64, S)>,
        style: &SliderStyle,
    ) {
        if style.track != Track::Ruler || self.area.is_empty() {
            return;
        }
        let rail = self.rail;
        let size = theme::small_text_size();
        let baseline = text.centred_baseline(rail, size);
        canvas.clipped(rail, |canvas| {
            for (value, label) in ticks {
                let x = self.x_of(value);
                if x < rail.x || x >= rail.right() {
                    continue;
                }
                canvas.fill(
                    Rect::new(x, rail.bottom() - 1 - TICK_LENGTH, 1, TICK_LENGTH),
                    style.mark,
                );
                text.draw(
                    canvas,
                    x + TICK_LABEL_GAP,
                    baseline,
                    label.as_ref(),
                    size,
                    style.label,
                );
            }
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    pub hold: Hold,
    /// Where the value goes at once. A press on the rail beside the handle
    /// brings the handle to the pointer; a press on the handle itself moves
    /// nothing until the pointer does.
    pub value: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hold {
    /// How far right of the handle's middle, or of the point a line marker
    /// runs through, the pointer took hold of it.
    grip: f64,
}

impl Hold {
    #[must_use]
    pub fn value(self, slider: &Slider, x: f64) -> f64 {
        slider.value_at(x - self.grip)
    }
}

/// Inventory interaction state: sliders are dragged or key-stepped rather than pressed, and rely on
/// their adjacent label for the value.
#[must_use]
pub fn interaction(enabled: bool, focused: Option<bool>) -> WidgetInteractionState {
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: false,
        focused,
        checked: None,
        selected: None,
        expanded: None,
    }
}

/// The current theme's playhead; `PLAYHEAD` keeps Original available.
fn role_playhead() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.slider_playhead.argb())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> SliderStyle {
        SliderStyle {
            handle_width: 10,
            handle_height: 18,
            rail_height: 6,
            ..SliderStyle::standard()
        }
    }

    fn percent(value: f64) -> Slider {
        Slider::new(
            Rect::new(20, 10, 110, 24),
            Range::new(0.0, 100.0).stepped(1.0),
            value,
            &style(),
        )
    }

    #[test]
    fn the_handle_stays_on_the_rail_and_a_point_reads_where_it_stands() {
        let low = percent(0.0);
        assert_eq!(low.handle.x, low.rail.x);
        let high = percent(100.0);
        assert_eq!(high.handle.right(), high.rail.right());
        let half = percent(50.0);
        assert_eq!(half.handle.centre_x(), half.rail.centre_x());
        assert_eq!(half.handle.centre_y(), half.area.centre_y());
        for value in [0.0, 13.0, 50.0, 77.0, 100.0] {
            let slider = percent(value);
            assert_eq!(slider.value_at(f64::from(slider.x_of(value))), value);
        }
        assert_eq!(half.value_at(-500.0), 0.0, "past the left end holds it");
        assert_eq!(half.value_at(5000.0), 100.0, "past the right end holds it");
        assert_eq!(
            percent(250.0).value(),
            100.0,
            "a value past the end is drawn at it"
        );
    }

    #[test]
    fn a_press_on_the_handle_holds_it_where_it_was_taken() {
        let slider = percent(50.0);
        let beside = slider
            .press(f64::from(slider.x_of(20.0)), 22.0)
            .expect("on the rail");
        assert_eq!(beside.value, Some(20.0));
        let edge = f64::from(slider.handle.x + 1);
        let held = slider.press(edge, 22.0).expect("on the handle");
        assert_eq!(held.value, None, "taking hold moves nothing");
        assert_eq!(held.hold.value(&slider, edge), 50.0);
        let moved = held.hold.value(
            &slider,
            edge + f64::from(slider.x_of(60.0) - slider.x_of(50.0)),
        );
        assert_eq!(moved, 60.0, "it follows with the grip it was taken by");
        assert!(
            slider.press(5.0, 22.0).is_none(),
            "off the slider is nothing"
        );
        assert!(slider.press(60.0, 2.0).is_none());
    }

    #[test]
    fn values_land_on_whole_steps_and_inside_the_range() {
        let range = Range::new(0.0, 10.0).stepped(3.0);
        assert_eq!(range.settle(4.0), 3.0);
        assert_eq!(range.settle(5.0), 6.0);
        assert_eq!(
            range.settle(9.9),
            10.0,
            "the high end is somewhere it can go"
        );
        assert_eq!(range.settle(-3.0), 0.0);
        assert_eq!(range.settle(f64::NAN), 0.0);
        let free = Range::new(-1.0, 1.0);
        assert_eq!(free.settle(0.123), 0.123);
        assert_eq!(free.share(0.0), 0.5);
        assert_eq!(free.at_share(0.75), 0.5);
        assert_eq!(Range::new(5.0, 5.0).share(5.0), 0.0);
        let backwards = Range::new(1.0, -1.0);
        assert_eq!(backwards.settle(3.0), 1.0);
    }

    #[test]
    fn keys_and_the_wheel_step_the_value_and_stop_at_the_ends() {
        let range = Range::new(0.0, 100.0).stepped(1.0);
        let steps = Steps {
            fine: 2.0,
            coarse: 10.0,
        };
        assert_eq!(range.key(50.0, Key::Right, steps), Some(52.0));
        assert_eq!(range.key(50.0, Key::Up, steps), Some(52.0));
        assert_eq!(range.key(50.0, Key::Left, steps), Some(48.0));
        assert_eq!(range.key(50.0, Key::Down, steps), Some(48.0));
        assert_eq!(range.key(50.0, Key::PageUp, steps), Some(60.0));
        assert_eq!(range.key(50.0, Key::PageDown, steps), Some(40.0));
        assert_eq!(range.key(50.0, Key::Home, steps), Some(0.0));
        assert_eq!(range.key(50.0, Key::End, steps), Some(100.0));
        assert_eq!(range.key(99.0, Key::PageUp, steps), Some(100.0));
        assert_eq!(range.key(50.0, Key::Enter, steps), None);
        assert_eq!(range.key(50.0, Key::Character, steps), None);
        assert_eq!(
            range.wheel(50.0, 1, 4.0),
            46.0,
            "towards the person is lower"
        );
        assert_eq!(range.wheel(50.0, -2, 4.0), 58.0);
        assert_eq!(range.wheel(2.0, 3, 4.0), 0.0);
    }

    fn painted(slider: &Slider, look: Look) -> crate::test_harness::TestFrame {
        crate::test_harness::TestFrame::paint(150, 44, Some(theme::role_chrome()), |canvas| {
            slider.paint(canvas, look, &style());
        })
        .keep()
    }

    #[test]
    fn the_rail_is_filled_up_to_the_handle_and_carries_its_mark() {
        let slider = percent(70.0);
        let style = style();
        let y = slider.rail.centre_y();
        let bytes = painted(&slider, Look::new(ButtonState::Idle).marked(30.0));
        let filled = slider.x_of(50.0);
        assert_eq!(bytes.pixel(filled, y), style.fill);
        assert_eq!(bytes.pixel(slider.x_of(85.0), y), style.rail);
        let mark = slider.x_of(30.0);
        assert_eq!(bytes.pixel(mark, slider.rail.y - 1), style.mark);
        assert_eq!(
            bytes.pixel(slider.handle.centre_x(), slider.handle.y + 2),
            style.handle
        );

        let from = painted(&slider, Look::new(ButtonState::Hovered).filled_from(50.0));
        assert_eq!(
            from.pixel(slider.x_of(20.0), y),
            style.rail,
            "below the middle"
        );
        assert_eq!(from.pixel(slider.x_of(60.0), y), style.fill);
        assert_eq!(
            from.pixel(slider.handle.centre_x(), slider.handle.y + 2),
            hover_tint_argb(style.handle)
        );

        let held = painted(&slider, Look::new(ButtonState::Pressed));
        assert_eq!(
            held.pixel(slider.handle.centre_x(), slider.handle.y + 2),
            style.handle_pressed
        );
        let off = painted(&slider, Look::new(ButtonState::Disabled));
        assert_eq!(off.pixel(filled, y), style.rail, "nothing is filled");
        assert_eq!(
            off.pixel(slider.handle.centre_x(), slider.handle.y + 2),
            style.handle_disabled
        );
    }

    #[test]
    fn a_playhead_knob_swells_under_the_pointer_and_is_held_where_it_is_taken() {
        let style = SliderStyle::playhead();
        let slider = Slider::new(
            Rect::new(20, 12, 110, 20),
            Range::new(0.0, 1.0),
            0.5,
            &style,
        );
        assert_eq!(slider.rail.height, 4);
        assert_eq!(slider.rail.centre_y(), slider.area.centre_y());
        assert_eq!(slider.handle.centre_x(), slider.rail.centre_x());
        assert_eq!(slider.handle.height, slider.rail.height + MARK_REACH * 2);

        let paint = |look: Look| {
            crate::test_harness::TestFrame::paint(150, 44, Some(theme::role_chrome()), |canvas| {
                slider.paint(canvas, look, &style);
            })
            .keep()
        };
        let y = slider.rail.centre_y();
        let idle = paint(Look::new(ButtonState::Idle));
        assert_eq!(idle.pixel(slider.x_of(0.25), y), style.fill, "played");
        assert_eq!(idle.pixel(slider.x_of(0.75), y), style.rail, "not yet");
        let middle = slider.handle.centre_x();
        assert_eq!(idle.pixel(middle, slider.handle.y + 1), style.handle);
        let beside = (slider.handle.right(), slider.handle.centre_y());
        assert_eq!(idle.pixel(beside.0, beside.1), style.rail);
        let hovered = paint(Look::new(ButtonState::Hovered));
        assert_eq!(
            hovered.pixel(beside.0, beside.1),
            hover_tint_argb(style.handle),
            "the knob swells under the pointer"
        );

        let edge = f64::from(slider.handle.x) + 0.5;
        let held = slider
            .press(edge, f64::from(y))
            .expect("the knob is on the slider");
        assert_eq!(held.value, None);
        assert!((held.hold.value(&slider, edge) - 0.5).abs() < 1e-9);
        let beside = slider
            .press(f64::from(slider.rail.x), f64::from(slider.area.y))
            .expect("the whole band is read");
        assert_eq!(beside.value, Some(0.0), "the band jumps to the pointer");
    }

    fn timeline(value: f64) -> Slider {
        Slider::new(
            Rect::new(20, 4, 200, 22),
            Range::new(0.0, 1000.0),
            value,
            &SliderStyle::timeline(),
        )
        .showing(Shown {
            start: 100.0,
            per_unit: 2.0,
        })
        .reaching(60)
    }

    #[test]
    fn a_timeline_playhead_runs_through_its_point_and_reads_past_the_rail() {
        let slider = timeline(150.0);
        assert_eq!(slider.rail, slider.area, "a ruler fills its band");
        assert_eq!(slider.point_of(150.0), 120.0);
        assert_eq!(slider.x_of(150.0), 120);
        assert_eq!(slider.handle.centre_x(), 120);
        assert_eq!(slider.handle.y, slider.area.y + FLAG_INSET);
        assert!(slider.marker_shown());
        assert_eq!(slider.value_at(121.0), 150.5);
        assert_eq!(slider.value_at(20.0 + 400.0), 300.0, "past the right end");
        assert_eq!(slider.value_at(-1000.0), 0.0, "never before the range");
        assert!(!timeline(50.0).marker_shown(), "scrolled away from it");
        assert!(!timeline(250.0).marker_shown());

        let held = slider
            .press(122.0, f64::from(slider.handle.centre_y()))
            .expect("the flag is on the ruler");
        assert_eq!(held.value, None);
        assert_eq!(held.hold.value(&slider, 122.0), 150.0);
        assert_eq!(held.hold.value(&slider, 132.0), 155.0);
        assert_eq!(
            held.hold.value(&slider, 432.0),
            305.0,
            "and on past the end"
        );
        let beside = slider.press(60.0, 20.0).expect("on the ruler");
        assert_eq!(beside.value, Some(120.0));

        let style = SliderStyle::timeline();
        let look = Look::new(ButtonState::Idle);
        let frame =
            crate::test_harness::TestFrame::paint(240, 70, Some(theme::role_field()), |canvas| {
                slider.paint(canvas, look, &style);
                timeline(50.0).paint_marker(canvas, look, &style);
            })
            .keep();
        let at = |x: i32, y: i32| frame.pixel(x, y);
        assert_eq!(at(120, 40), style.handle, "the line runs down the tracks");
        assert_eq!(at(120, 59), style.handle);
        assert_eq!(
            at(120, 61),
            theme::role_field(),
            "and stops where it reaches"
        );
        assert_eq!(at(118, slider.handle.centre_y()), style.handle, "the flag");
        assert_eq!(at(60, 10), style.rail, "the ruler");
        assert_eq!(at(60, slider.area.bottom() - 1), style.rail_edge);
        assert_eq!(
            at(60, 40),
            theme::role_field(),
            "nothing for the value off it"
        );
    }

    #[test]
    fn a_ruler_draws_each_tick_on_its_foot_with_its_label_beside_it() {
        let slider = timeline(150.0);
        let style = SliderStyle::timeline();
        let (width, height) = (240, 30);
        let ticks = [50.0, 100.0, 150.0, 199.5, 210.0];
        let frame =
            crate::test_harness::TestFrame::paint_text(width, height, None, |canvas, text| {
                slider.paint_track(canvas, Look::new(ButtonState::Idle), &style);
                // The last stands one pixel inside the right end; the next is off it.
                slider.paint_ticks(
                    canvas,
                    text,
                    ticks.iter().map(|value| (*value, format!("{value}"))),
                    &style,
                );
            })
            .keep();
        let at = |x: i32, y: i32| frame.pixel(x, y);
        let foot = slider.rail.bottom() - 2;
        for value in [100.0, 150.0, 199.5] {
            assert_eq!(at(slider.x_of(value), foot), style.mark, "tick at {value}");
        }
        assert_eq!(slider.x_of(199.5), slider.rail.right() - 1);
        assert_eq!(at(slider.x_of(125.0), foot), style.rail, "between ticks");
        let label = (slider.x_of(100.0) + TICK_LABEL_GAP..slider.x_of(140.0))
            .flat_map(|x| (slider.rail.y..foot - TICK_LENGTH).map(move |y| (x, y)))
            .any(|(x, y)| at(x, y) != style.rail);
        assert!(label, "each tick carries its label");
        assert!(
            (slider.rail.right()..width).all(|x| (0..height).all(|y| at(x, y) == 0)),
            "a label stays on the ruler, and a tick off it is not drawn"
        );

        let plain =
            crate::test_harness::TestFrame::paint_text(width, height, None, |canvas, text| {
                let rail = Slider::new(
                    Rect::new(0, 0, 100, 20),
                    Range::new(0.0, 10.0),
                    0.0,
                    &SliderStyle::standard(),
                );
                rail.paint_ticks(canvas, text, [(5.0, "5")], &SliderStyle::standard());
            });
        assert!(
            plain.bytes.iter().all(|byte| *byte == 0),
            "a rail carries no ticks"
        );
    }

    #[test]
    fn an_inventory_says_a_slider_is_dragged_rather_than_pressed() {
        let state = interaction(true, Some(true));
        assert!(state.interactive && state.enabled && !state.supports_press);
        assert_eq!(state.focused, Some(true));
        assert_eq!(state.checked, None);
        assert!(!interaction(false, None).enabled);
    }
}
