//! Single layout source shared by `paint`, `Layout::target` hit-testing, and `inspect` so painted
//! bounds and pointer hit-testing cannot diverge.

use crate::localization::text as t;
use crate::mouse::app::{App, Target};
use crate::mouse::geom::Rect;
use crate::mouse::model::{self, Switch, Touchpad};
use crate::mouse::theme;
use crate::mouse::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::chart::axis::Span;
use seeddesk_app_widgets::chart::series::{Look, Series};
use seeddesk_app_widgets::chart::{Axis, Chart, Ticks};
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::controls::Look as ButtonLook;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::slider::{self, Slider, SliderStyle};
use seeddesk_app_widgets::split_pane::{Split, SplitStyle};
use seeddesk_app_widgets::status_line::Style;

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const RAIL_SPLIT: WidgetSource = widget_source!(Definition);
/// The narrowest the header's buttons are drawn, however short their labels.
const REFRESH_WIDTH: i32 = 96;
const RESET_WIDTH: i32 = 148;
/// Everything the header's buttons may say, the busy words included: each button is as wide as its
/// longest label, so it never changes size under the pointer while the desktop answers.
pub const REFRESH_LABELS: [&str; 2] = ["Refresh", "Refreshing…"];
pub const ACTION_LABELS: [&str; 4] = [
    "Reset this device",
    "Resetting device…",
    "Forget device history",
    "Forgetting device history…",
];
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceRow {
    pub at: usize,
    pub device: u64,
    pub area: Rect,
    pub glyph: Rect,
    pub name: Rect,
    pub note: Rect,
    /// The mark that says this device has been given settings of its own.
    pub dot: Rect,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RailLayout {
    pub area: Rect,
    pub heading: Rect,
    pub filter: Rect,
    /// Where the rows are drawn, and the only part of them a press reaches.
    pub rows_area: Rect,
    /// Only the rows that are really on the window.
    pub rows: Vec<DeviceRow>,
    pub note: Rect,
    pub extent: Extent,
    pub bar: Scrollbar,
}

fn rail_capacity(rows_area: Rect) -> usize {
    if rows_area.height < theme::device_height() {
        return 0;
    }
    ((rows_area.height + theme::device_gap()) / (theme::device_height() + theme::device_gap()))
        as usize
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeedLayout {
    pub area: Rect,
    /// Heading line showing the card title and current speed reading; `dot` marks a chosen
    /// override.
    pub reading: Rect,
    pub dot: Rect,
    pub slower: Rect,
    pub faster: Rect,
    /// The shared slider the speed is set with, standing at the notch the
    /// speed is on — or, while it is dragged, the notch it is dragged to.
    pub slider: Slider,
    /// The notch SeedDesk itself gives this device, which its rail marks.
    pub standard: i32,
    pub slowest_label: Rect,
    pub fastest_label: Rect,
}

/// Two-answer choice card (switch, acceleration, or touchpad enable). The touchpad card is laid out
/// even for mice so switching devices never shifts controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChoiceCard {
    pub area: Rect,
    pub title: Rect,
    pub explanation: Rect,
    pub answers: [Rect; 2],
    /// The mark that says this answer was chosen rather than inherited.
    pub dot: Rect,
}

impl ChoiceCard {
    #[must_use]
    pub const fn row(&self) -> Rect {
        self.answers[0].union(self.answers[1])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SwitchLayout {
    pub switch: Switch,
    pub card: ChoiceCard,
}

/// How far each turn of the wheel scrolls: one row of answers, the last of which is the default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WheelLayout {
    pub area: Rect,
    pub reading: Rect,
    pub explanation: Rect,
    pub row: Rect,
    pub answers: [Rect; model::WHEEL_ANSWERS],
    pub dot: Rect,
}

/// Minimal vertical padding (4px) so all settings fit in the default window height without
/// scrolling.
const TOUCHPAD_PADDING: i32 = 4;

fn touchpad_height() -> i32 {
    theme::card_heading() + theme::switch_explanation() + 2 * theme::metric(TOUCHPAD_PADDING)
}

pub const FIGURE_LABEL: &str = "How the hand's speed becomes the pointer's";
const CURVE_STEPS: u32 = 24;
const CURVE_NAMES: [&str; 2] = [
    "Acceleration off: the pointer goes as far as the hand",
    "Acceleration on: quick movements go further",
];
pub const CURVE_REGIONS: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub struct AccelerationLayout {
    pub card: ChoiceCard,
    pub graph: Rect,
    pub chart: Chart,
    /// The two curves, flat and then adaptive, as (hand, pointer) pairs, and
    /// what each is called.
    pub curves: [Vec<(f64, f64)>; 2],
    pub names: [String; 2],
    pub in_force: Option<usize>,
    pub hand_label: Rect,
    pub pointer_label: Rect,
}

impl AccelerationLayout {
    #[must_use]
    pub fn series(&self) -> [Series<'_>; 2] {
        [0, 1].map(|index| {
            let in_force = self.in_force == Some(index);
            Series::new(
                &self.names[index],
                if in_force {
                    theme::accent()
                } else {
                    theme::curve_idle()
                },
                Look::line(theme::curve_width(in_force)),
                &self.curves[index],
            )
        })
    }
}

/// Computes `[flat, adaptive]` `(hand, pointer)` curves scaled by the current speed notch so moving
/// the slider steepens both.
fn acceleration_curves(app: &App) -> [Vec<(f64, f64)>; 2] {
    let steepness = app
        .speed_notch()
        .map_or(0.5, |notch| 0.30 + 0.70 * model::share_of(notch));
    [false, true].map(|accelerating| {
        (0..=CURVE_STEPS)
            .map(|step| {
                let along = f64::from(step) / f64::from(CURVE_STEPS);
                let height = if accelerating { along.powf(1.9) } else { along };
                (along, height * steepness)
            })
            .collect()
    })
}

fn quarters(name: &'static str) -> Axis {
    Axis::plain(Span::new(0.0, 1.0), name).ticked(Ticks::Given(
        [0.25, 0.5, 0.75]
            .into_iter()
            .map(|share| (share, String::new()))
            .collect(),
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PracticeLayout {
    pub area: Rect,
    pub heading: Rect,
    pub pad: Rect,
    pub lamps: [Rect; 3],
    pub wheel: Rect,
    /// The quickest the pointer has been seen moving in the pad.
    pub peak: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub window: Rect,
    pub header: Rect,
    pub title: Rect,
    pub subject: Rect,
    pub association: Rect,
    pub refresh: Rect,
    /// The header's second button, and what it does: [`App::header_action`].
    pub reset: Rect,
    pub header_action: Target,
    pub split: Split,
    pub rail: RailLayout,
    pub touchpad: ChoiceCard,
    pub speed: SpeedLayout,
    pub acceleration: AccelerationLayout,
    pub switches: Vec<SwitchLayout>,
    /// Only for a device whose wheel can be changed.
    pub wheel: Option<WheelLayout>,
    pub practice: PracticeLayout,
    pub note: Rect,
    pub note_detail: Rect,
    /// Settings viewport; controls lay out at natural height and scroll via offset so large session
    /// text sizes stay reachable instead of clipping off the bottom.
    pub settings: Rect,
    pub settings_extent: Extent,
    pub settings_bar: Scrollbar,
    pub status: Rect,
}

impl Layout {
    pub fn switch_cards(&self) -> impl Iterator<Item = (Switch, &ChoiceCard)> {
        std::iter::once((Switch::Acceleration, &self.acceleration.card)).chain(
            self.switches
                .iter()
                .map(|entry| (entry.switch, &entry.card)),
        )
    }

    #[must_use]
    pub const fn subtitle_area(&self) -> Rect {
        Rect::new(
            self.subject.x,
            self.subject.y,
            self.association.right() - self.subject.x,
            self.subject.height,
        )
    }

    pub fn hover_area(&self, target: Target) -> Rect {
        match target {
            Target::Refresh => self.refresh,
            Target::Reset | Target::ForgetHistory if self.header_action == target => self.reset,
            Target::Reset | Target::ForgetHistory => Rect::EMPTY,
            Target::Filter => self.rail.filter,
            Target::Device(id) => self
                .rail
                .rows
                .iter()
                .find(|row| row.device == id)
                .map_or(Rect::EMPTY, |row| row.area),
            Target::Step(step) => {
                if step < 0 {
                    self.speed.slower
                } else {
                    self.speed.faster
                }
            }
            Target::Enabled(enabled) => {
                self.touchpad.answers[Touchpad::answer_of(enabled)].intersect(self.settings)
            }
            Target::Answer(switch, answer) => self
                .switch_cards()
                .find(|(which, _)| *which == switch)
                .and_then(|(_, card)| card.answers.get(answer))
                .copied()
                .unwrap_or(Rect::EMPTY)
                .intersect(self.settings),
            Target::WheelAmount(_) | Target::ResetWheelAmount => self
                .wheel
                .and_then(|wheel| {
                    (0..model::WHEEL_ANSWERS)
                        .find(|answer| wheel_target(*answer) == target)
                        .map(|answer| wheel.answers[answer])
                })
                .unwrap_or(Rect::EMPTY)
                .intersect(self.settings),
            Target::RailScrollbar => self.rail.bar.track,
            Target::SettingsScrollbar => self.settings_bar.track,
            Target::Track | Target::Pad => Rect::EMPTY,
        }
    }

    /// Guards hit-testing against scrolled-out controls whose layout boxes lie outside the visible
    /// `settings` viewport.
    #[must_use]
    pub fn in_settings(&self, x: f64, y: f64) -> bool {
        self.settings.holds(x, y)
    }

    #[must_use]
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        for (area, target) in [
            (self.refresh, Target::Refresh),
            (self.reset, self.header_action),
            (self.rail.filter, Target::Filter),
        ] {
            if area.holds(x, y) {
                return Some(target);
            }
        }
        if self.rail.bar.press(x, y).is_some() {
            return Some(Target::RailScrollbar);
        }
        if self.settings_bar.press(x, y).is_some() {
            return Some(Target::SettingsScrollbar);
        }
        if let Some(row) = self.rail.rows.iter().find(|row| row.area.holds(x, y)) {
            return Some(Target::Device(row.device));
        }
        if !self.in_settings(x, y) {
            return None;
        }
        if let Some(answer) = self
            .touchpad
            .answers
            .iter()
            .position(|area| area.holds(x, y))
        {
            return Some(Target::Enabled(Touchpad::enabled_by(answer)));
        }
        // Hit-test the full `speed_strip` rather than only the thin groove or handle so dragging is
        // easy to grab.
        for (area, target) in [
            (self.speed.slower, Target::Step(-1)),
            (self.speed.faster, Target::Step(1)),
            (self.speed_strip(), Target::Track),
        ] {
            if area.holds(x, y) {
                return Some(target);
            }
        }
        for (switch, card) in self.switch_cards() {
            if let Some(answer) = card.answers.iter().position(|area| area.holds(x, y)) {
                return Some(Target::Answer(switch, answer));
            }
        }
        if let Some(answer) = self
            .wheel
            .and_then(|wheel| choice::hit(&wheel.answers, x, y))
        {
            return Some(wheel_target(answer));
        }
        self.practice.pad.holds(x, y).then_some(Target::Pad)
    }

    #[must_use]
    pub fn speed_strip(&self) -> Rect {
        if self.speed.slider.rail.is_empty() {
            return Rect::EMPTY;
        }
        self.speed.slider.area
    }

    /// Maps `x` along the slider (clamped at both ends) strictly within the offered
    /// `[SLOWEST_NOTCH, NOTCHES]` range.
    #[must_use]
    pub fn notch_at(&self, x: f64) -> i32 {
        notch(self.speed.slider.value_at(x))
    }

    #[must_use]
    pub fn enabled(&self, app: &App, target: Target) -> bool {
        match target {
            Target::Refresh
            | Target::Filter
            | Target::Device(_)
            | Target::Pad
            | Target::RailScrollbar
            | Target::SettingsScrollbar => true,
            Target::Reset => app.changeable() && app.overridden(),
            Target::ForgetHistory => app.offers_forget_history(),
            Target::Step(notches) => app.changeable() && app.can_step(notches),
            Target::Track => app.changeable() && app.offers_speed(),
            Target::Answer(switch, _) => app.changeable() && app.offers(switch),
            // Never whether the touchpad is on: a touchpad that is off is the
            // one that most needs its On to be pressable.
            Target::Enabled(_) => app.offers_enabled(),
            Target::WheelAmount(_) | Target::ResetWheelAmount => app.offers_wheel_scroll_factor(),
        }
    }
}

/// What pressing one answer of the wheel's row asks for.
#[must_use]
pub fn wheel_target(answer: usize) -> Target {
    model::WHEEL_PERCENTS
        .get(answer)
        .map_or(Target::ResetWheelAmount, |percent| {
            Target::WheelAmount(*percent)
        })
}

/// The scrollbar beside `area`, standing in the middle of the padding right of it.
fn bar_beside(area: Rect) -> Rect {
    let width = theme::scrollbar_width();
    Rect::new(
        area.right() + (theme::padding() - width) / 2,
        area.y,
        width,
        area.height,
    )
}

/// How wide a header button has to be for the longest of `labels` in the current language.
fn button_width(app: &App, labels: &[&'static str], least: i32) -> i32 {
    let style = crate::theme::button(ButtonLook::Plain, theme::text_size());
    let words = labels
        .iter()
        .map(|label| app.text.measure(t(label), style.label_size))
        .max()
        .unwrap_or(0);
    theme::metric(least).max(words + 2 * style.label_inset.max(theme::metric(10)))
}

fn wheel_in(app: &App, area: Rect) -> WheelLayout {
    let inner = area.inset(theme::switch_padding());
    let (words, row) = inner.split_bottom(theme::button_height());
    let (title, rest) = words.split_top(theme::card_heading());
    let (explanation, _) = rest.split_top(theme::switch_explanation());
    let (reading, dot) = title_with_dot(title, 10);
    let labels = std::array::from_fn::<_, { model::WHEEL_ANSWERS }, _>(model::wheel_answer);
    let width = choice::segmented_width(
        &app.text,
        &labels.each_ref().map(String::as_str),
        &theme::segmented(),
    )
    .max(theme::segment_width() * model::WHEEL_ANSWERS as i32)
    .min(row.width);
    let row = Rect { width, ..row };
    let placed = choice::segments(row, model::WHEEL_ANSWERS);
    WheelLayout {
        area,
        reading,
        explanation,
        row,
        answers: std::array::from_fn(|answer| placed[answer]),
        dot,
    }
}

fn speed_slider(band: Rect, notch: i32) -> Slider {
    Slider::new(
        band,
        slider::Range::new(f64::from(model::SLOWEST_NOTCH), f64::from(model::NOTCHES)).stepped(1.0),
        f64::from(notch),
        &SliderStyle::standard(),
    )
}

#[must_use]
pub fn notch(value: f64) -> i32 {
    #[allow(clippy::cast_possible_truncation)]
    model::settable(value.round() as i32)
}

fn split_gap_top(area: Rect, height: i32, gap: i32) -> (Rect, Rect) {
    let (top, rest) = area.split_top(height);
    (top, rest.split_top(gap).1)
}

fn split_gap_left(area: Rect, width: i32, gap: i32) -> (Rect, Rect) {
    let (left, rest) = area.split_left(width);
    (left, rest.split_left(gap).1)
}

fn trim_right(area: Rect, by: i32) -> Rect {
    Rect::new(area.x, area.y, (area.width - by).max(0), area.height)
}

fn title_with_dot(title: Rect, dot_right_inset: i32) -> (Rect, Rect) {
    let dot = Rect::new(
        title.right() - theme::metric(dot_right_inset),
        title.y + theme::metric(5),
        theme::metric(8),
        theme::metric(8),
    );
    (trim_right(title, theme::metric(14)), dot)
}

fn split_pair(row: Rect, half: i32) -> [Rect; 2] {
    let (first, rest) = row.split_left(half);
    [first, rest.split_left(first.width).0]
}

fn choice_card(area: Rect, words: Rect, answers: [Rect; 2]) -> ChoiceCard {
    let (title_row, rest) = words.split_top(theme::card_heading());
    let (explanation, _) = rest.split_top(theme::switch_explanation());
    let (title, dot) = title_with_dot(title_row, 10);
    ChoiceCard {
        area,
        title,
        explanation,
        answers,
        dot,
    }
}

/// Lays out the title from the top and answer segments from the bottom, reserving `reserved` px
/// below so the acceleration card (with its graph) and plain switch rows share one layout path.
fn switch_in(area: Rect, reserved: i32) -> (ChoiceCard, Rect) {
    let inner = area.inset(theme::switch_padding());
    let (rest, kept) = inner.split_bottom(reserved);
    let (_, row) = rest.split_bottom(
        theme::button_height()
            .min((rest.height - theme::card_heading() - theme::switch_explanation()).max(0)),
    );
    let answers = split_pair(row, theme::segment_width().min(row.width / 2));
    (choice_card(area, rest, answers), kept)
}

fn touchpad_in(area: Rect) -> ChoiceCard {
    let inner = area.inset_xy(theme::switch_padding(), theme::metric(TOUCHPAD_PADDING));
    let (words, row) = inner.split_right((theme::segment_width() * 2).min(inner.width / 2));
    let row = Rect::centred_in(row, row.width, theme::button_height().min(row.height));
    let answers = split_pair(row, row.width / 2);
    choice_card(area, trim_right(words, theme::gap()), answers)
}

#[must_use]
pub fn compute(app: &App) -> Layout {
    let window = Rect::new(0, 0, app.width, app.height);
    let (header, rest) = window.split_top(theme::header_height());
    let (body, status) = rest.split_bottom(Style::document().height);

    let inner = header.inset_xy(theme::padding(), 8);
    let refresh_width = button_width(app, &REFRESH_LABELS, REFRESH_WIDTH);
    let action_width = button_width(app, &ACTION_LABELS, RESET_WIDTH);
    let (naming, buttons) = inner.split_right(refresh_width + theme::gap() + action_width);
    let (refresh, reset) = split_gap_left(buttons, refresh_width, theme::gap());
    let refresh = Rect::centred_in(refresh, refresh.width, theme::button_height());
    let reset = Rect::centred_in(reset, reset.width, theme::button_height());
    let naming = trim_right(naming, theme::gap());
    let (title, under) = naming.split_top(theme::metric(26));
    let (subject, association) = split_gap_left(under, under.width * 2 / 5, theme::gap());

    let split = app.rail_split.layout(body, 1, &SplitStyle::standard());
    let (rail_area, content) = (split.first, split.second);
    let rail_inner = rail_area.inset(theme::padding());
    let (rail_body, filter) = rail_inner.split_bottom(theme::button_height());
    let (rail_body, _) = rail_body.split_bottom(theme::gap());
    let (rail_heading, rows_area) = rail_body.split_top(theme::card_heading() + theme::metric(6));
    let capacity = rail_capacity(rows_area);
    let extent = Extent::new(app.visible_devices().count(), capacity);
    let first = app.rail_scroll.within(extent);
    let rows = app
        .visible_devices()
        .enumerate()
        .skip(first)
        .take(capacity)
        .map(|(row_index, (index, device))| {
            let top = rows_area.y
                + (row_index - first) as i32 * (theme::device_height() + theme::device_gap());
            let area = Rect::new(rows_area.x, top, rows_area.width, theme::device_height());
            let (glyph, rest) = area
                .inset(theme::metric(10))
                .split_left(theme::device_glyph());
            let (name, note) = rest
                .split_left(theme::metric(10))
                .1
                .split_top(theme::metric(20));
            DeviceRow {
                at: index,
                device: device.device,
                area,
                glyph: Rect::centred_in(glyph, theme::device_glyph(), theme::device_glyph()),
                name: trim_right(name, theme::metric(12)),
                note,
                dot: Rect::new(
                    area.right() - theme::metric(16),
                    area.centre_y() - theme::metric(4),
                    theme::metric(8),
                    theme::metric(8),
                ),
            }
        })
        .collect();
    let rail = RailLayout {
        area: rail_area,
        heading: rail_heading,
        filter,
        rows_area,
        note: Rect::new(rows_area.x, rows_area.y, rows_area.width, 56),
        rows,
        extent,
        bar: app.rail_scroll.bar(bar_beside(rows_area), extent),
    };

    // Settings lay out at natural height and scroll via offset; at default text and window size
    // nothing scrolls, and when tight the practice pad shrinks to its minimum useful height first.
    let viewport = content.inset(theme::padding());
    let cards_height =
        theme::speed_card_height() + theme::gap() + theme::acceleration_card_height();
    let switches_height = theme::switch_height() * Switch::ROWS.len() as i32
        + theme::switch_gap() * (Switch::ROWS.len() as i32 - 1);
    let columns_height = cards_height.max(switches_height);
    // A card that only some devices have comes after the ones they all have, so choosing another
    // device moves none of those.
    let wheel_room = if app.offers_wheel_scroll_factor() {
        theme::gap() + theme::switch_height()
    } else {
        0
    };
    let wanted = touchpad_height() + theme::gap() + columns_height + wheel_room;
    let practice_height =
        (viewport.height - wanted - theme::gap()).max(theme::practice_min_height());
    let natural = wanted + theme::gap() + practice_height;
    let settings_extent = Extent::pixels(natural, viewport.height);
    let scroll = i32::try_from(app.settings_scroll.within(settings_extent)).unwrap_or(0);
    let inner = Rect::new(viewport.x, viewport.y - scroll, viewport.width, natural);
    let (top, practice_area) = split_gap_top(inner, wanted, theme::gap());
    let (touchpad_area, top) = split_gap_top(top, touchpad_height(), theme::gap());
    let touchpad = touchpad_in(touchpad_area);
    let (top, wheel_area) = top.split_top(columns_height);
    let wheel = (wheel_room > 0).then(|| wheel_in(app, wheel_area.split_top(theme::gap()).1));

    let (left, right) = split_gap_left(top, (top.width - theme::gap()) / 2, theme::gap());

    let (speed_area, rest) = split_gap_top(left, theme::speed_card_height(), theme::gap());
    let acceleration_area = rest.split_top(theme::acceleration_card_height()).0;

    let speed = {
        let inside = speed_area.inset(theme::card_padding());
        let (heading_row, rest) = inside.split_top(theme::card_heading());
        let (reading, dot) = title_with_dot(heading_row, 8);
        let (scale_row, labels) = rest.split_top(10).1.split_top(theme::step_size());
        let (slower, rest) = scale_row.split_left(theme::step_size());
        let (rest, faster) = rest.split_right(theme::step_size());
        let groove = rest.inset_xy(theme::metric(8), 0);
        // The handle is small and the groove is thin, so the whole strip they
        // stand in is what the pointer is read against.
        let reach = SliderStyle::standard().handle_height;
        let band = Rect::new(groove.x, groove.centre_y() - reach / 2, groove.width, reach);
        let notch = app.speed_notch().unwrap_or(model::NOTCHES / 2);
        let standard = app
            .device()
            .and_then(|device| device.defaults.speed)
            .map_or(model::NOTCHES / 2, model::notch_of);
        let (labels, _) = labels.split_top(4).1.split_top(14);
        let (slowest_label, fastest_label) = labels.split_left(labels.width / 2);
        SpeedLayout {
            area: speed_area,
            reading,
            dot,
            slower: Rect::centred_in(slower, theme::step_size(), theme::step_size()),
            faster: Rect::centred_in(faster, theme::step_size(), theme::step_size()),
            slider: speed_slider(band, notch),
            standard,
            slowest_label,
            fastest_label,
        }
    };

    let acceleration = {
        let (card, kept) = switch_in(
            acceleration_area,
            theme::graph_height() + theme::graph_caption(),
        );
        let (graph, captions) = kept.split_top((kept.height - theme::graph_caption()).max(0));
        let (pointer_label, hand_label) = captions.split_left(captions.width / 2);
        let in_force = app.answer(Switch::Acceleration);
        AccelerationLayout {
            card,
            graph,
            chart: Chart::lay_out(
                graph,
                quarters(t("How fast the hand moved")),
                quarters(t("How fast the pointer went")),
                false,
                0,
                &theme::graph_style(),
            ),
            curves: acceleration_curves(app),
            names: [0, 1].map(|index| {
                if in_force == Some(index) {
                    crate::localization::message(
                        "curve-in-force",
                        &[("curve", t(CURVE_NAMES[index]))],
                    )
                } else {
                    t(CURVE_NAMES[index]).to_owned()
                }
            }),
            in_force,
            hand_label,
            pointer_label,
        }
    };

    let switches = Switch::ROWS
        .iter()
        .copied()
        .enumerate()
        .map_while(|(index, switch)| {
            let top = right.y + index as i32 * (theme::switch_height() + theme::switch_gap());
            let area = Rect::new(right.x, top, right.width, theme::switch_height());
            (area.bottom() <= right.bottom()).then(|| SwitchLayout {
                switch,
                card: switch_in(area, 0).0,
            })
        })
        .collect();

    let practice = {
        let area = Rect::new(
            practice_area.x,
            practice_area.y,
            practice_area.width,
            practice_height,
        );
        let inside = area.inset(theme::card_padding());
        let (heading_row, rest) = inside.split_top(theme::card_heading());
        // Place the wheel reading on the heading line so the three button lamps get the full
        // vertical room below.
        let (heading, rest_of_line) = heading_row.split_left(heading_row.width / 4);
        let (wheel, peak) =
            rest_of_line.split_left(theme::wheel_reading_width().min(rest_of_line.width / 2));
        let (_, rest) = rest.split_top(6);
        let (readings, pad) =
            rest.split_right((rest.width - theme::lamp_width() - theme::gap()).max(0));
        let readings = Rect::new(readings.x, readings.y, theme::lamp_width(), readings.height);
        // The three lamps share whatever height the card really has, so a
        // short window makes all three shorter rather than losing one of them.
        let slot = ((readings.height - 2 * theme::lamp_gap()) / 3).min(theme::lamp_height());
        let mut lamps = [Rect::EMPTY; 3];
        for (index, lamp) in lamps.iter_mut().enumerate() {
            if slot >= theme::lamp_min_height() {
                *lamp = Rect::new(
                    readings.x,
                    readings.y + index as i32 * (slot + theme::lamp_gap()),
                    readings.width,
                    slot,
                );
            }
        }
        PracticeLayout {
            area,
            heading,
            pad,
            lamps,
            wheel,
            peak,
        }
    };

    let (note, note_detail) = {
        let (note, rest) = viewport.split_top(theme::metric(26));
        (note, rest.split_top(theme::metric(22)).0)
    };

    Layout {
        window,
        header,
        title,
        subject,
        association,
        refresh,
        reset,
        header_action: app.header_action(),
        split,
        rail,
        touchpad,
        speed,
        acceleration,
        switches,
        wheel,
        practice,
        note,
        note_detail,
        settings: viewport,
        settings_extent,
        settings_bar: app
            .settings_scroll
            .bar(bar_beside(viewport), settings_extent),
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::fixture;
    use crate::mouse::service::Inventory;

    fn holds(area: Rect) -> (f64, f64) {
        (
            f64::from(area.x + area.width / 2),
            f64::from(area.centre_y()),
        )
    }

    #[test]
    fn the_window_never_asks_for_less_room_than_its_parts_need() {
        let mut app = fixture::app(fixture::two_devices());
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        let layout = compute(&app);
        assert!(
            !layout.speed.slider.rail.is_empty(),
            "the scale must be draggable"
        );
        assert!(!layout.acceleration.graph.is_empty());
        assert_eq!(
            layout.switches.len(),
            Switch::ROWS.len(),
            "every switch must fit at the smallest size the window may be given"
        );
        assert!(
            layout.practice.pad.width >= 120 && layout.practice.pad.height >= 60,
            "{:?}",
            layout.practice.pad
        );
        for entry in &layout.switches {
            let card = &entry.card;
            assert!(!card.answers[0].is_empty() && !card.answers[1].is_empty());
            assert_eq!(card.answers[0].width, card.answers[1].width);
            assert_eq!(
                card.answers[0].right(),
                card.answers[1].x,
                "the two answers meet in one segmented row"
            );
            assert_eq!(card.row().width, card.answers[0].width * 2);
        }
    }

    #[test]
    fn nothing_drawn_on_the_window_stands_on_anything_else() {
        let app = fixture::app(fixture::two_devices());
        let layout = compute(&app);
        let mut boxes = vec![
            ("refresh", layout.refresh),
            ("reset", layout.reset),
            ("slower", layout.speed.slower),
            ("faster", layout.speed.faster),
            ("track", layout.speed_strip()),
            ("pad", layout.practice.pad),
        ];
        for row in &layout.rail.rows {
            boxes.push(("device", row.area));
        }
        for (_, card) in layout.switch_cards() {
            boxes.push(("answer", card.answers[0]));
            boxes.push(("answer", card.answers[1]));
        }
        for (index, (name, area)) in boxes.iter().enumerate() {
            assert!(!area.is_empty(), "{name} is not drawn at all");
            for (other_name, other) in boxes.iter().skip(index + 1) {
                assert!(
                    area.intersect(*other).is_empty(),
                    "{name} {area:?} stands on {other_name} {other:?}"
                );
            }
        }
    }

    #[test]
    fn every_control_is_found_where_it_is_drawn() {
        let app = fixture::app(fixture::two_devices());
        let layout = compute(&app);
        let at = |area: Rect| {
            let (x, y) = holds(area);
            layout.target(x, y)
        };
        assert_eq!(at(layout.refresh), Some(Target::Refresh));
        assert_eq!(at(layout.reset), Some(Target::Reset));
        assert_eq!(at(layout.speed.slower), Some(Target::Step(-1)));
        assert_eq!(at(layout.speed.faster), Some(Target::Step(1)));
        assert_eq!(at(layout.speed.slider.handle), Some(Target::Track));
        assert_eq!(at(layout.practice.pad), Some(Target::Pad));
        assert_eq!(
            at(layout.rail.rows[1].area),
            Some(Target::Device(layout.rail.rows[1].device))
        );
        for (switch, card) in layout.switch_cards() {
            for (answer, area) in card.answers.iter().enumerate() {
                assert_eq!(
                    at(*area),
                    Some(Target::Answer(switch, answer)),
                    "{switch:?} {answer}"
                );
            }
        }
        assert_eq!(at(layout.title), None, "a heading is not a control");
    }

    #[test]
    fn the_scale_reads_the_notch_the_handle_is_dragged_to() {
        let app = fixture::app(fixture::two_devices());
        let layout = compute(&app);
        let slider = layout.speed.slider;
        let track = slider.rail;
        // The groove runs from the slowest speed this window will set to the
        // fastest, so its slow end is that floor rather than a stopped pointer.
        assert_eq!(layout.notch_at(f64::from(track.x)), model::SLOWEST_NOTCH);
        assert_eq!(
            layout.notch_at(f64::from(track.x) - 500.0),
            model::SLOWEST_NOTCH
        );
        assert_eq!(layout.notch_at(f64::from(track.right())), model::NOTCHES);
        let halfway = f64::from(track.x) + f64::from(track.width) / 2.0;
        let span = f64::from(model::NOTCHES - model::SLOWEST_NOTCH);
        #[allow(clippy::cast_possible_truncation)]
        let middle = model::SLOWEST_NOTCH + (span / 2.0).round() as i32;
        assert_eq!(layout.notch_at(halfway), middle);
        for notch in model::SLOWEST_NOTCH..=model::NOTCHES {
            assert_eq!(
                layout.notch_at(f64::from(slider.x_of(f64::from(notch)))),
                notch
            );
        }
        for x in track.x - 50..track.right() + 50 {
            let notch = layout.notch_at(f64::from(x));
            assert!(
                (model::SLOWEST_NOTCH..=model::NOTCHES).contains(&notch),
                "{x}: {notch}"
            );
        }
        // A device an older session left below the scale sits at its slow end
        // rather than off it.
        for below in [0, model::SLOWEST_NOTCH - 1] {
            assert_eq!(speed_slider(slider.area, below).handle.x, track.x);
        }
        assert_eq!(layout.speed_strip(), slider.area);
        assert!(layout.speed_strip().height > track.height);
    }

    #[test]
    fn a_window_with_nothing_plugged_in_offers_only_the_refresh() {
        let app = fixture::app(Inventory::default());
        let layout = compute(&app);
        assert!(layout.rail.rows.is_empty());
        assert!(!layout.rail.note.is_empty());
        assert!(!layout.enabled(&app, Target::Reset));
        assert!(!layout.enabled(&app, Target::Track));
        assert!(!layout.enabled(&app, Target::Answer(Switch::PrimaryButton, 0)));
        assert!(layout.enabled(&app, Target::Refresh));
    }

    /// Guards against controls falling off-screen at 1.5x session text scaling or different
    /// interface fonts in the minimum-size window.
    #[test]
    fn every_control_stays_reachable_at_every_lettering_the_session_offers() {
        use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
        use std::collections::BTreeSet;

        let _restore = seeddesk_settings_ui::test_support::AppearanceGuard::reset_to_default();

        for size in TextSize::CHECKED {
            for face in InterfaceFont::ALL {
                let mut snapshot = Snapshot::default();
                snapshot.preferences.text_size = size;
                snapshot.preferences.interface_font = face;
                appearance::adopt(snapshot);

                let mut app = fixture::app(fixture::two_devices());
                app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
                let mut missing = Switch::ALL
                    .iter()
                    .flat_map(|switch| (0..2).map(|answer| switch.label(answer)))
                    .chain(["Pointer speed: slower".to_owned()])
                    .chain(["Pointer speed: faster".to_owned()])
                    .chain((0..model::WHEEL_ANSWERS).map(model::wheel_label))
                    .collect::<BTreeSet<_>>();

                for _ in 0..64 {
                    let layout = compute(&app);
                    let whole =
                        |area: Rect| !area.is_empty() && layout.settings.intersect(area) == area;
                    for (switch, card) in layout.switch_cards() {
                        for (answer, area) in card.answers.iter().enumerate() {
                            if whole(*area) {
                                missing.remove(&switch.label(answer));
                            }
                        }
                    }
                    let wheel = layout.wheel.expect("the mouse offers a wheel amount");
                    for (answer, area) in wheel.answers.iter().enumerate() {
                        if whole(*area) {
                            missing.remove(&model::wheel_label(answer));
                        }
                    }
                    if whole(layout.speed.slower) {
                        missing.remove("Pointer speed: slower");
                    }
                    if whole(layout.speed.faster) {
                        missing.remove("Pointer speed: faster");
                    }
                    if missing.is_empty() || !app.scroll_settings(1) {
                        break;
                    }
                }
                assert!(
                    missing.is_empty(),
                    "{size:?} with {face:?} lettering never showed {missing:?} in a \
                     {}x{} window",
                    theme::MINIMUM_WIDTH,
                    theme::MINIMUM_HEIGHT
                );
            }
        }
    }

    #[test]
    fn the_wheel_row_is_pressed_where_it_is_drawn_and_moves_no_other_card() {
        let mut devices = fixture::two_devices();
        devices.devices[1].defaults.wheel_scroll_factor = None;
        devices.devices[1].current.wheel_scroll_factor = None;
        let mut app = fixture::app(devices);
        let offered = compute(&app);
        let wheel = offered.wheel.expect("the mouse offers a wheel amount");
        for (answer, area) in wheel.answers.iter().enumerate() {
            let (x, y) = holds(*area);
            assert_eq!(offered.target(x, y), Some(wheel_target(answer)));
            assert_eq!(offered.hover_area(wheel_target(answer)), *area);
        }
        for card in [offered.acceleration.card.area, offered.practice.area] {
            assert!(wheel.area.intersect(card).is_empty());
        }
        app.select(2);
        let without = compute(&app);
        assert_eq!(without.wheel, None);
        assert_eq!(without.touchpad, offered.touchpad);
        assert_eq!(without.speed.area, offered.speed.area);
        assert_eq!(without.acceleration.card, offered.acceleration.card);
        assert_eq!(without.switches, offered.switches);
    }

    /// The buttons hold their longest words in both reviewed languages, busy or not, and stay
    /// where they are while those words change.
    #[test]
    fn the_headers_buttons_are_as_wide_as_everything_they_may_say() {
        use seeddesk_settings_ui::test_support::with_language;
        for language in [
            seeddesk_locale::Language::English,
            seeddesk_locale::Language::German,
        ] {
            with_language(language, || {
                let mut app = fixture::app(fixture::two_devices());
                app.resized(850, 622);
                let layout = compute(&app);
                for (area, labels) in [
                    (layout.refresh, REFRESH_LABELS.as_slice()),
                    (layout.reset, ACTION_LABELS.as_slice()),
                ] {
                    for label in labels {
                        let words = app.text.measure(t(label), theme::text_size());
                        assert!(words < area.width, "{} in {area:?}", t(label));
                    }
                }
                assert!(layout.header.intersect(layout.reset) == layout.reset);
                assert!(layout.title.right() < layout.refresh.x);
                assert!(layout.title.width > layout.header.width / 4);
            });
        }
    }

    #[test]
    fn the_scrollbars_stand_in_room_that_is_always_free() {
        let mut app = fixture::app(fixture::two_devices());
        let roomy = compute(&app);
        assert!(!roomy.settings_bar.is_shown() && !roomy.rail.bar.is_shown());
        app = fixture::app(fixture::many_devices(40));
        app.resized(850, 622);
        let tight = compute(&app);
        assert!(tight.settings_bar.is_shown() && tight.rail.bar.is_shown());
        for layout in [&roomy, &tight] {
            assert!(layout.settings_bar.track.x > layout.settings.right());
            assert!(layout.settings_bar.track.right() < layout.window.right());
            assert!(layout.rail.bar.track.x > layout.rail.rows_area.right());
            assert!(layout
                .rail
                .bar
                .track
                .intersect(layout.split.grip)
                .is_empty());
        }
    }

    #[test]
    fn the_settings_scroll_stops_at_both_ends() {
        let mut app = fixture::app(fixture::two_devices());
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        for _ in 0..64 {
            app.scroll_settings(1);
        }
        let limit = compute(&app).settings_extent.furthest();
        assert_eq!(app.settings_scroll.offset(), limit);
        assert!(!app.scroll_settings(1), "there is nothing past the end");
        for _ in 0..64 {
            app.scroll_settings(-1);
        }
        assert_eq!(app.settings_scroll.offset(), 0);
        assert!(!app.scroll_settings(-1));
    }

    #[test]
    fn the_size_this_window_asks_for_needs_no_scrolling_at_all() {
        let app = fixture::app(fixture::two_devices());
        assert!(!compute(&app).settings_extent.scrolls());
        let layout = compute(&app);
        assert!(!layout.practice.pad.is_empty());
    }

    #[test]
    fn the_rail_is_as_wide_as_its_divider_says() {
        let mut app = fixture::app(fixture::two_devices());
        let drag_grip = |app: &mut App, to_x: f64, at: u32| {
            let placed = compute(app);
            let (x, y) = holds(placed.split.grip);
            assert!(app.rail_split.press(&placed.split, x, y, at).taken);
            app.rail_split.motion(&placed.split, to_x, y);
            assert!(app.rail_split.release().taken);
        };
        let before = compute(&app);
        assert_eq!(before.rail.area.width, theme::metric(236));
        assert_eq!(before.split.divider.x, before.rail.area.right());
        assert_eq!(before.settings.x, before.split.second.x + theme::padding());
        drag_grip(&mut app, holds(before.split.grip).0 + 50.0, 0);
        let after = compute(&app);
        assert_eq!(after.rail.area.width, before.rail.area.width + 50);
        assert_eq!(after.settings.x, before.settings.x + 50);
        assert_eq!(after.settings.right(), before.settings.right());
        assert!(!after.practice.pad.is_empty());

        drag_grip(&mut app, 5_000.0, 1_000);
        assert_eq!(
            compute(&app).split.second.width,
            theme::rail_sizes().other_least,
            "the settings keep their least"
        );
        drag_grip(&mut app, -5_000.0, 2_000);
        assert_eq!(compute(&app).rail.area.width, theme::rail_sizes().least);
    }

    #[test]
    fn a_rail_too_short_for_every_device_shows_the_ones_it_is_scrolled_to() {
        let mut app = fixture::app(fixture::many_devices(40));
        let capacity = compute(&app).rail.extent.viewport;
        assert!(capacity > 0 && capacity < 40);
        assert_eq!(compute(&app).rail.rows.len(), capacity);
        let first = (40 - capacity).min(30);
        app.rail_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(first);
        let rows = compute(&app).rail.rows;
        assert_eq!(rows[0].at, first);
        assert!(rows
            .iter()
            .all(|row| row.area.intersect(compute(&app).rail.rows_area) == row.area));
    }
}
