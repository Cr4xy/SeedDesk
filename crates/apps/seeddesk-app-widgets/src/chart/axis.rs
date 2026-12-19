//! Number axes step only by 1, 2, or 5 × 10^n (avoiding steps like 3); moment axes align to local
//! midnight, 1st of month, or new year.
//! Labels format to the step's precision (e.g. `0.25`, never `100.00` for step 100) so label
//! columns keep a stable width while panning.

use crate::localtime::{self, Civil, TimeZone};
use crate::regional::{self, DateStyle};

pub const MINUS: char = '\u{2212}';

/// Above this a label is written as a power of ten rather than as digits.
const LARGEST_PLAIN: f64 = 1e12;
/// And below this step, for the same reason at the other end.
const SMALLEST_PLAIN: f64 = 1e-5;
/// The most ticks one axis lays out. A span that would need more is one whose
/// grid is not worth drawing: it was zoomed out past its own arithmetic.
const MOST_TICKS: usize = 1000;
/// Include both ends, the aligned candidate before the span and one after it.
const MAXIMUM_MOMENT_CANDIDATES: usize = MOST_TICKS + 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub low: f64,
    pub high: f64,
}

impl Span {
    #[must_use]
    pub const fn new(low: f64, high: f64) -> Self {
        Self { low, high }
    }

    #[must_use]
    pub fn of(values: impl IntoIterator<Item = f64>) -> Option<Self> {
        values.into_iter().filter(|value| value.is_finite()).fold(
            None,
            |span: Option<Self>, value| {
                Some(span.map_or(Self::new(value, value), |span| span.including(value)))
            },
        )
    }

    #[must_use]
    pub fn length(self) -> f64 {
        self.high - self.low
    }

    #[must_use]
    pub fn middle(self) -> f64 {
        (self.low + self.high) / 2.0
    }

    #[must_use]
    pub fn contains(self, value: f64) -> bool {
        value >= self.low.min(self.high) && value <= self.low.max(self.high)
    }

    #[must_use]
    pub fn including(self, value: f64) -> Self {
        if !value.is_finite() {
            return self;
        }
        Self::new(self.low.min(value), self.high.max(value))
    }

    #[must_use]
    pub fn padded(self, share: f64) -> Self {
        let margin = self.length().abs() * share;
        Self::new(self.low - margin, self.high + margin)
    }

    #[must_use]
    pub fn at_least(self, length: f64) -> Self {
        if self.length().abs() >= length {
            return self;
        }
        let half = length / 2.0;
        Self::new(self.middle() - half, self.middle() + half)
    }

    #[must_use]
    pub fn rounded_out(self, step: f64) -> Self {
        if !step.is_finite() || step <= 0.0 {
            return self;
        }
        Self::new(
            (self.low / step).floor() * step,
            (self.high / step).ceil() * step,
        )
    }

    #[must_use]
    pub fn share(self, value: f64) -> f64 {
        let length = self.length();
        if length == 0.0 || !length.is_finite() {
            return 0.0;
        }
        (value - self.low) / length
    }

    #[must_use]
    pub fn at_share(self, share: f64) -> f64 {
        share.mul_add(self.length(), self.low)
    }

    #[must_use]
    pub fn shifted(self, by: f64) -> Self {
        Self::new(self.low + by, self.high + by)
    }

    #[must_use]
    pub fn scaled_about(self, at: f64, factor: f64) -> Self {
        Self::new(
            (self.low - at).mul_add(factor, at),
            (self.high - at).mul_add(factor, at),
        )
    }
}

/// Maps a `Span` to logical pixels; vertical scales put `low` at the bottom because charts count up
/// while screen coordinates count down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    pub span: Span,
    /// Where the low and the high value are drawn, in logical pixels.
    from: f64,
    to: f64,
}

impl Scale {
    #[must_use]
    pub fn across(span: Span, left: f64, right: f64) -> Self {
        Self {
            span,
            from: left,
            to: right,
        }
    }

    #[must_use]
    pub fn up(span: Span, bottom: f64, top: f64) -> Self {
        Self {
            span,
            from: bottom,
            to: top,
        }
    }

    #[must_use]
    pub fn place(self, value: f64) -> f64 {
        self.span
            .share(value)
            .mul_add(self.to - self.from, self.from)
    }

    #[must_use]
    pub fn value_at(self, pixel: f64) -> f64 {
        let length = self.to - self.from;
        if length == 0.0 {
            return self.span.low;
        }
        self.span.at_share((pixel - self.from) / length)
    }

    #[must_use]
    pub fn pixels_per_unit(self) -> f64 {
        let length = self.span.length();
        if length == 0.0 || !length.is_finite() {
            return 0.0;
        }
        ((self.to - self.from) / length).abs()
    }

    #[must_use]
    pub fn pixels(self) -> f64 {
        (self.to - self.from).abs()
    }
}

/// Nearest 1, 2, or 5 × 10^n step dividing `span` into about `wanted` pieces; avoids 2.5 or 3 steps
/// that hinder mental grid reading.
#[must_use]
pub fn number_step(span: f64, wanted: f64) -> f64 {
    if !span.is_finite() || span <= 0.0 || !wanted.is_finite() || wanted <= 0.0 {
        return 1.0;
    }
    let rough = span / wanted;
    let power = 10.0_f64.powf(rough.log10().floor());
    let leading = rough / power;
    let rounded = if leading <= 1.5 {
        1.0
    } else if leading <= 3.5 {
        2.0
    } else if leading <= 7.5 {
        5.0
    } else {
        10.0
    };
    rounded * power
}

#[must_use]
pub fn number_step_for(span: Span, pixels: f64, spacing: f64) -> f64 {
    number_step(span.length().abs(), pixels / spacing.max(1.0))
}

/// Smallest 1, 2, or 5 × 10^n step dividing `span` into at most `most` pieces so outer labels do
/// not crowd.
#[must_use]
pub fn number_step_within(span: f64, most: f64) -> f64 {
    if !span.is_finite() || span == 0.0 {
        return 1.0;
    }
    let most = if most.is_finite() { most.max(1.0) } else { 1.0 };
    nice_at_least(span.abs() / most)
}

#[must_use]
pub fn multiples(span: Span, step: f64) -> Vec<f64> {
    let mut marks = Vec::new();
    if !(span.low.is_finite() && span.high.is_finite() && step.is_finite()) || step <= 0.0 {
        return marks;
    }
    let (from, to) = (span.low.min(span.high), span.low.max(span.high));
    let mut first = (from / step).ceil();
    let mut last = (to / step).floor();
    // Division can round an edge past its index. Check the adjacent multiple
    // with the same multiplication used to emit ticks before widening a bound.
    if (first - 1.0) * step >= from {
        first -= 1.0;
    }
    if (last + 1.0) * step <= to {
        last += 1.0;
    }
    for offset in tick_offsets(first, last) {
        // The integer offset advances even when first + 1 == first. Form
        // each multiple anew to preserve the inclusive ends and exact zero.
        let index = first + offset as f64;
        let value = index * step;
        // Multiplication can round an inclusive edge just past the span.
        if index <= last
            && value.is_finite()
            && marks.last().is_none_or(|previous| value > *previous)
        {
            // Never write negative nought.
            marks.push(if value == 0.0 { 0.0 } else { value });
        }
    }
    marks
}

fn tick_offsets(first: f64, last: f64) -> std::ops::Range<usize> {
    let distance = last - first;
    if !first.is_finite() || !last.is_finite() || !(0.0..=MOST_TICKS as f64).contains(&distance) {
        return 0..0;
    }
    0..distance as usize + 1
}

/// Formats `value` to `step`'s decimal precision (e.g. `71.0`, `71.5`, never `100.00` for step 100)
/// with `MINUS` or power-of-ten notation so axis labels keep uniform width.
#[must_use]
pub fn number_label(value: f64, step: f64) -> String {
    if !value.is_finite() || !step.is_finite() || step <= 0.0 {
        return String::new();
    }
    if value != 0.0 && (value.abs() >= LARGEST_PLAIN || step < SMALLEST_PLAIN) {
        return scientific(value, 3);
    }
    let places = step_places(step, 12);
    let written = format!("{value:.places$}");
    // A value that rounds to nought is written as nought, never as a
    // negative one.
    if written.starts_with('-')
        && written
            .bytes()
            .all(|byte| matches!(byte, b'-' | b'0' | b'.'))
    {
        return regional::number_text(&written[1..], false);
    }
    minus(&regional::number_text(
        &written,
        regional::preferences().region.is_some(),
    ))
}

/// Retain the step's fractional digits, allowing for arithmetic noise in ticks.
fn step_places(step: f64, maximum: usize) -> usize {
    let first = (-step.log10().floor()).clamp(0.0, maximum as f64) as usize;
    (first..maximum)
        .find(|places| {
            let scaled = step * 10_f64.powi(*places as i32);
            (scaled - scaled.round()).abs() <= scaled.abs().max(1.0) * f64::EPSILON * 4.0
        })
        .unwrap_or(maximum)
}

/// Formats `value` to `digits` significant digits (regional format), switching to powers of ten
/// beyond plain digit range.
#[must_use]
pub fn number_with_digits(value: f64, digits: usize) -> String {
    number_with_digits_in(value, digits, NumberFormat::Regional)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberFormat {
    /// The person's region, including its digit grouping.
    Regional,
    /// A decimal point and no grouping, for values copied into another tool.
    Fixed,
}

impl NumberFormat {
    fn localize(self, text: &str, grouping: bool) -> String {
        match self {
            Self::Regional => {
                regional::number_text(text, grouping && regional::preferences().region.is_some())
            }
            Self::Fixed => text.to_owned(),
        }
    }
}

#[must_use]
pub fn number_with_digits_in(value: f64, digits: usize, format: NumberFormat) -> String {
    if value.is_nan() {
        return "undefined".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "\u{221e}".to_owned()
        } else {
            format!("{MINUS}\u{221e}")
        };
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let magnitude = value.abs();
    if !(SMALLEST_PLAIN..LARGEST_PLAIN).contains(&magnitude) {
        return scientific_in(value, digits, format);
    }
    let digits = digits.max(1);
    let exponent = magnitude.log10().floor();
    let places = (digits as f64 - 1.0 - exponent).clamp(0.0, 17.0) as usize;
    minus(&format.localize(&trimmed(&format!("{value:.places$}")), true))
}

/// Formats a round-trip ASCII literal keeping every significant digit regardless of region or label
/// rounding.
/// Zero, ±1, and non-finite values keep `number_with_digits_in` spelling; others use ASCII
/// scientific notation with exponent sign.
#[must_use]
pub fn number_for_copy(value: f64) -> String {
    if !value.is_finite() || value == 0.0 || value.abs() == 1.0 {
        return number_with_digits_in(value, 1, NumberFormat::Fixed);
    }
    format!("{value:e}")
}

fn scientific(value: f64, digits: usize) -> String {
    scientific_in(value, digits, NumberFormat::Regional)
}

fn scientific_in(value: f64, digits: usize, format: NumberFormat) -> String {
    let places = digits.clamp(1, 17) - 1;
    let written = format!("{value:.places$e}");
    let Some((mantissa, exponent)) = written.split_once('e') else {
        return minus(&written);
    };
    let mantissa = format.localize(&trimmed(mantissa), false);
    // `10^-5` reads as a power; `10^+5` reads as a typing slip.
    let exponent = exponent.strip_prefix('+').unwrap_or(exponent);
    minus(&format!("{mantissa}\u{d7}10^{exponent}"))
}

fn trimmed(text: &str) -> String {
    if !text.contains('.') {
        return text.to_owned();
    }
    let trimmed = text.trim_end_matches('0');
    trimmed.strip_suffix('.').unwrap_or(trimmed).to_owned()
}

fn minus(text: &str) -> String {
    text.replace('-', &MINUS.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Unit {
    /// Its length in seconds, or about that for a month and a year: enough to
    /// choose a step by, never to step by.
    const fn seconds(self) -> i64 {
        match self {
            Self::Second => 1,
            Self::Minute => 60,
            Self::Hour => 3600,
            Self::Day => localtime::SECONDS_PER_DAY,
            Self::Week => 7 * localtime::SECONDS_PER_DAY,
            Self::Month => 30 * localtime::SECONDS_PER_DAY,
            Self::Year => 365 * localtime::SECONDS_PER_DAY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeStep {
    pub count: u32,
    pub unit: Unit,
}

impl TimeStep {
    #[must_use]
    pub const fn new(count: u32, unit: Unit) -> Self {
        Self { count, unit }
    }

    #[must_use]
    pub const fn seconds(self) -> i64 {
        self.count as i64 * self.unit.seconds()
    }
}

const TIME_STEPS: [TimeStep; 26] = [
    TimeStep::new(1, Unit::Second),
    TimeStep::new(2, Unit::Second),
    TimeStep::new(5, Unit::Second),
    TimeStep::new(10, Unit::Second),
    TimeStep::new(15, Unit::Second),
    TimeStep::new(30, Unit::Second),
    TimeStep::new(1, Unit::Minute),
    TimeStep::new(2, Unit::Minute),
    TimeStep::new(5, Unit::Minute),
    TimeStep::new(10, Unit::Minute),
    TimeStep::new(15, Unit::Minute),
    TimeStep::new(30, Unit::Minute),
    TimeStep::new(1, Unit::Hour),
    TimeStep::new(2, Unit::Hour),
    TimeStep::new(3, Unit::Hour),
    TimeStep::new(6, Unit::Hour),
    TimeStep::new(12, Unit::Hour),
    TimeStep::new(1, Unit::Day),
    TimeStep::new(2, Unit::Day),
    TimeStep::new(1, Unit::Week),
    TimeStep::new(1, Unit::Month),
    TimeStep::new(3, Unit::Month),
    TimeStep::new(6, Unit::Month),
    TimeStep::new(1, Unit::Year),
    TimeStep::new(5, Unit::Year),
    TimeStep::new(10, Unit::Year),
];

/// The shortest clock or calendar step that cuts `span` seconds into no more
/// than `wanted` pieces.
#[must_use]
pub fn time_step(span: f64, wanted: f64) -> TimeStep {
    let wanted = if wanted.is_finite() {
        wanted.max(1.0)
    } else {
        1.0
    };
    let rough = if span.is_finite() {
        span.abs() / wanted
    } else {
        0.0
    };
    TIME_STEPS
        .iter()
        .copied()
        .find(|step| step.seconds() as f64 >= rough)
        .unwrap_or_else(|| {
            let years = number_step(rough / Unit::Year.seconds() as f64, 1.0).max(10.0);
            TimeStep::new(years.min(f64::from(u32::MAX)) as u32, Unit::Year)
        })
}

#[must_use]
pub fn time_step_for(span: Span, pixels: f64, spacing: f64) -> TimeStep {
    time_step(span.length(), pixels / spacing.max(1.0))
}

#[must_use]
pub fn moments(span: Span, step: TimeStep, zone: &TimeZone) -> Vec<f64> {
    let mut marks = Vec::new();
    if !(span.low.is_finite() && span.high.is_finite()) || step.count == 0 {
        return marks;
    }
    let (from, to) = (span.low.min(span.high), span.low.max(span.high));
    if (to - from) / step.seconds() as f64 > MOST_TICKS as f64 {
        return marks;
    }
    // Only representable timestamps can have ticks. Intersect the span with
    // that range rather than saturating a coordinate into a fictitious tick.
    let first = from.max(i64::MIN as f64).ceil();
    let last = to.min((i64::MAX as f64).next_down()).floor();
    if first > last {
        return marks;
    }
    let (first, last) = (first as i64, last as i64);
    match step.unit {
        Unit::Second | Unit::Minute | Unit::Hour => {
            for at in clock_candidates(first, step, zone).flatten() {
                if at > last {
                    break;
                }
                push_moment(&mut marks, at, first, from, to);
            }
        }
        Unit::Day | Unit::Week | Unit::Month | Unit::Year => {
            for at in calendar_candidates(first, step, zone).flatten() {
                if at > last {
                    break;
                }
                push_moment(&mut marks, at, first, from, to);
            }
        }
    }
    marks
}

fn push_moment(marks: &mut Vec<f64>, at: i64, first: i64, from: f64, to: f64) {
    let value = at as f64;
    if at >= first
        && value >= from
        && value <= to
        && marks.last().is_none_or(|previous| value > *previous)
    {
        marks.push(if value == 0.0 { 0.0 } else { value });
    }
}

fn clock_candidates(
    first: i64,
    step: TimeStep,
    zone: &TimeZone,
) -> impl Iterator<Item = Option<i64>> + '_ {
    // Local alignment and relative offsets use wide integers: neither an
    // offset at i64's ends nor advancing past the final tick can overflow.
    let size = i128::from(step.seconds());
    let local = (i128::from(first) + i128::from(zone.offset_at(first))).div_euclid(size) * size;
    (0..MAXIMUM_MOMENT_CANDIDATES).map(move |offset| instant(local + offset as i128 * size, zone))
}

fn instant(local: i128, zone: &TimeZone) -> Option<i64> {
    let approximate = local.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    let mut offset = zone.offset_at(approximate);
    for _ in 0..2 {
        offset = zone.offset_at(i64::try_from(local - i128::from(offset)).ok()?);
    }
    i64::try_from(local - i128::from(offset)).ok()
}

fn calendar_candidates(
    first: i64,
    step: TimeStep,
    zone: &TimeZone,
) -> impl Iterator<Item = Option<i64>> + '_ {
    std::iter::successors(first_calendar_tick(first, step, zone), move |day| {
        next_calendar_tick(*day, step)
    })
    .take(MAXIMUM_MOMENT_CANDIDATES)
    .map(move |day| localtime::unix_from_civil(day, zone))
}

/// Start close to the span on an aligned calendar tick. Jump directly
/// to candidates rather than visiting every intervening day, month or year.
fn first_calendar_tick(first: i64, step: TimeStep, zone: &TimeZone) -> Option<Civil> {
    let start = localtime::civil(first, zone.offset_at(first));
    let days = localtime::days_from_civil(start.year, start.month, start.day)?;
    let count = i64::from(step.count);
    let day = Civil {
        hour: 0,
        minute: 0,
        ..start
    };
    Some(match step.unit {
        Unit::Day => calendar_day((days + count - 1).div_euclid(count) * count)?,
        Unit::Week => {
            let weekday = (days + 3).rem_euclid(7);
            let back = (weekday - i64::from(regional::first_weekday())).rem_euclid(7);
            calendar_day(days - back)?
        }
        Unit::Month => Civil {
            month: ((i64::from(day.month) - 1) / count * count + 1) as u32,
            day: 1,
            ..day
        },
        Unit::Year => Civil {
            year: (day.year + count - 1).div_euclid(count) * count,
            month: 1,
            day: 1,
            ..day
        },
        _ => return None,
    })
}

fn calendar_day(days: i64) -> Option<Civil> {
    Some(localtime::civil(
        days.checked_mul(localtime::SECONDS_PER_DAY)?,
        0,
    ))
}

fn next_calendar_tick(day: Civil, step: TimeStep) -> Option<Civil> {
    let count = i64::from(step.count);
    Some(match step.unit {
        Unit::Month => {
            // Alignment restarts in January, as the calendar's existing
            // month-count convention does, including counts above twelve.
            let month = i64::from(day.month) + count;
            if month <= 12 {
                Civil {
                    month: month as u32,
                    ..day
                }
            } else {
                Civil {
                    year: day.year.checked_add(1)?,
                    month: 1,
                    ..day
                }
            }
        }
        Unit::Year => Civil {
            year: day.year.checked_add(count)?,
            ..day
        },
        Unit::Day | Unit::Week => {
            let days = localtime::days_from_civil(day.year, day.month, day.day)?;
            // Preserve the existing week convention: every chosen weekday.
            let stride = if step.unit == Unit::Week { 7 } else { count };
            calendar_day(days.checked_add(stride)?)?
        }
        _ => return None,
    })
}

/// Formats a moment tick to `step` granularity (clock with optional seconds, day/month, month, or
/// year).
/// Clock ticks falling on local midnight format as the day instead so day boundaries stand out.
#[must_use]
pub fn moment_label(at: f64, step: TimeStep, zone: &TimeZone) -> String {
    if !at.is_finite() {
        return String::new();
    }
    let unix = at.floor() as i64;
    let offset = zone.offset_at(unix);
    let moment = localtime::civil(unix, offset);
    match step.unit {
        Unit::Second => clock_label(moment, unix, offset, true),
        Unit::Minute | Unit::Hour if moment.hour == 0 && moment.minute == 0 => {
            regional::named_date(moment, DateStyle::DayMonth)
        }
        Unit::Minute | Unit::Hour => regional::time(moment),
        Unit::Day | Unit::Week => regional::named_date(moment, DateStyle::DayMonth),
        Unit::Month if moment.month == 1 => regional::named_date(moment, DateStyle::MonthYear),
        Unit::Month => regional::named_date(moment, DateStyle::ShortMonth),
        Unit::Year => moment.year.to_string(),
    }
}

fn clock_label(moment: Civil, unix: i64, offset: i32, seconds: bool) -> String {
    let Some(mut civil) = regional::civil(moment) else {
        return "—".into();
    };
    civil.second = (unix + i64::from(offset)).rem_euclid(60) as u8;
    regional::preferences().display_time(civil, seconds)
}

/// Formats a run of moment ticks like `moment_label`, adding the day (sub-day steps) or year (day
/// steps) to the first tick so charts not crossing midnight or New Year still state their context.
#[must_use]
pub fn moment_labels(moments: &[f64], step: TimeStep, zone: &TimeZone) -> Vec<String> {
    moments
        .iter()
        .enumerate()
        .map(|(index, at)| {
            let label = moment_label(*at, step, zone);
            if index > 0 || !at.is_finite() {
                return label;
            }
            let unix = at.floor() as i64;
            let moment = localtime::civil(unix, zone.offset_at(unix));
            match step.unit {
                Unit::Second | Unit::Minute | Unit::Hour
                    if moment.hour != 0 || moment.minute != 0 || step.unit == Unit::Second =>
                {
                    format!(
                        "{} {label}",
                        regional::named_date(moment, DateStyle::DayMonth)
                    )
                }
                Unit::Minute | Unit::Hour | Unit::Day | Unit::Week => {
                    regional::named_date(moment, DateStyle::DayMonthYear)
                }
                Unit::Month if moment.month != 1 => {
                    regional::named_date(moment, DateStyle::MonthYear)
                }
                _ => label,
            }
        })
        .collect()
}

const DURATION_STEPS: [f64; 19] = [
    1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0,
    10_800.0, 21_600.0, 43_200.0, 86_400.0, 172_800.0,
];

/// Chooses a clock-aligned duration step cutting `span` into at most `wanted` pieces, never finer
/// than `finest`.
/// When `finest > 0`, sub-second steps are integer multiples of `finest` that evenly divide 1s
/// (e.g. whole frames) so every second gets a tick.
#[must_use]
pub fn duration_step(span: f64, wanted: f64, finest: f64) -> f64 {
    let wanted = if wanted.is_finite() {
        wanted.max(1.0)
    } else {
        1.0
    };
    let rough = if span.is_finite() {
        span.abs() / wanted
    } else {
        0.0
    };
    let finest = if finest.is_finite() && finest > 0.0 {
        finest
    } else {
        0.0
    };
    let step = if rough >= 1.0 {
        DURATION_STEPS
            .iter()
            .copied()
            .find(|step| *step >= rough)
            .unwrap_or_else(|| nice_at_least(rough / 86_400.0).max(2.0) * 86_400.0)
    } else if finest > 0.0 {
        let second = (1.0 / finest).round().clamp(1.0, 100_000.0) as u32;
        let least = rough / finest * (1.0 - 1e-9);
        (1..second)
            .find(|steps| second.is_multiple_of(*steps) && f64::from(*steps) >= least)
            .map_or(1.0, |steps| f64::from(steps) * finest)
    } else {
        nice_at_least(rough)
    };
    step.max(finest)
}

/// The smallest 1, 2 or 5 times a power of ten that is at least `rough`.
fn nice_at_least(rough: f64) -> f64 {
    if !rough.is_finite() || rough <= 0.0 {
        return 1.0;
    }
    let power = 10.0_f64.powf(rough.log10().floor());
    [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|multiple| multiple * power)
        .find(|step| *step >= rough * (1.0 - 1e-9))
        .unwrap_or(10.0 * power)
}

/// One label of a duration axis stepping by `step`, as a clock from nought:
/// `0:45`, `12:30`, `1:02:00`, and with the tenths or hundredths a step
/// shorter than a second needs, `0:01.5`.
#[must_use]
pub fn duration_label(seconds: f64, step: f64) -> String {
    if !seconds.is_finite() {
        return String::new();
    }
    let places = if step > 0.0 && step < 1.0 {
        step_places(step, 3).max(1)
    } else {
        0
    };
    let sign = if seconds < 0.0 { "\u{2212}" } else { "" };
    let factor = 10_f64.powi(places as i32);
    let scaled = (seconds.abs() * factor).round() as i64;
    let whole = scaled / factor as i64;
    let fraction = scaled % factor as i64;
    let (hours, minutes, secs) = (whole / 3600, (whole / 60) % 60, whole % 60);
    let clock = if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    };
    if places == 0 {
        format!("{sign}{clock}")
    } else {
        format!(
            "{sign}{clock}{}{fraction:0places$}",
            regional::decimal_mark()
        )
    }
}

#[must_use]
pub fn moment_readout(at: f64, zone: &TimeZone, seconds: bool) -> String {
    if !at.is_finite() {
        return String::new();
    }
    let unix = at.floor() as i64;
    let offset = zone.offset_at(unix);
    let moment = localtime::civil(unix, offset);
    format!(
        "{} {} {}",
        regional::named_date(moment, DateStyle::Weekday),
        regional::named_date(moment, DateStyle::DayMonthYear),
        clock_label(moment, unix, offset, seconds),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() <= 1e-9 * (1.0 + right.abs())
    }

    #[test]
    fn fixed_numbers_keep_decimal_points_and_precision_in_every_region() {
        for region in regional::Region::ALL {
            let preferences = regional::Preferences {
                region: Some(region),
                ..regional::Preferences::default()
            };
            regional::with_preferences(&preferences, || {
                let fixed =
                    |value| super::number_with_digits_in(value, 12, super::NumberFormat::Fixed);
                assert_eq!(fixed(1234.5), "1234.5");
                assert_eq!(fixed(1000.0), "1000");
                assert_eq!(fixed(1.0 / 3.0), "0.333333333333");
                assert_eq!(fixed(-2.5e-9), "−2.5×10^−9");
            });
        }
    }

    #[test]
    fn copied_numbers_retain_their_finite_bits_in_every_region() {
        let values = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            1.0_f64.next_up(),
            1.0_f64.next_down(),
            1.0 / 3.0,
            0.1 + 0.2,
            1234.5,
            -2.5e-9,
            f64::from_bits(1),
            -f64::from_bits(1),
            f64::MIN_POSITIVE,
            f64::MAX,
            -f64::MAX,
        ];
        for region in regional::Region::ALL {
            let preferences = regional::Preferences {
                region: Some(region),
                ..regional::Preferences::default()
            };
            regional::with_preferences(&preferences, || {
                for value in values {
                    let written = number_for_copy(value);
                    let parsed: f64 = written.replace(MINUS, "-").parse().unwrap();
                    let expected = if value == 0.0 { 0.0 } else { value };
                    assert_eq!(parsed.to_bits(), expected.to_bits(), "{written}");
                    if value != 0.0 && value.abs() != 1.0 {
                        assert!(written.is_ascii() && written.contains('e'), "{written}");
                    }
                }
                assert_eq!(number_for_copy(f64::NAN), "undefined");
                assert_eq!(number_for_copy(f64::INFINITY), "\u{221e}");
                assert_eq!(
                    number_for_copy(f64::NEG_INFINITY),
                    format!("{MINUS}\u{221e}")
                );
                assert_eq!(number_for_copy(-1.0), format!("{MINUS}1"));
            });
        }
    }

    #[test]
    fn a_number_step_is_always_a_one_a_two_or_a_five() {
        assert!(close(number_step(10.0, 10.0), 1.0));
        assert!(close(number_step(23.0, 10.0), 2.0));
        assert!(close(number_step(60.0, 10.0), 5.0));
        assert!(close(number_step(90.0, 10.0), 10.0));
        assert!(close(number_step(0.02, 10.0), 0.002));
        assert!(close(number_step(1e6, 10.0), 100_000.0));
        assert_eq!(number_step(0.0, 10.0), 1.0, "and nothing is one");
        assert_eq!(number_step(f64::NAN, 10.0), 1.0);
    }

    #[test]
    fn a_step_within_a_count_never_cuts_more_pieces_than_that() {
        assert!(close(number_step_within(300.0, 5.0), 100.0), "not fifty");
        assert!(close(number_step_within(5000.0, 4.0), 2000.0));
        assert!(close(number_step_within(1.7, 5.0), 0.5));
        assert!(close(number_step_within(10.0, 5.0), 2.0));
        assert_eq!(number_step_within(0.0, 5.0), 1.0);
        for (span, most) in [(37.0, 3.0), (0.004, 6.0), (91_000.0, 4.0)] {
            let step = number_step_within(span, most);
            assert!(
                span / step <= most + 1e-9,
                "{span} by {step} is more than {most}"
            );
        }
    }

    #[test]
    fn the_ticks_are_the_multiples_of_the_step_on_the_span() {
        assert_eq!(
            multiples(Span::new(-2.0, 2.0), 1.0),
            vec![-2.0, -1.0, 0.0, 1.0, 2.0]
        );
        assert_eq!(multiples(Span::new(0.5, 2.5), 1.0), vec![1.0, 2.0]);
        assert_eq!(
            multiples(Span::new(2.5, 0.5), 1.0),
            vec![1.0, 2.0],
            "whichever way round the span was given"
        );
        assert!(
            multiples(Span::new(-1e9, 1e9), 1.0).is_empty(),
            "a grid nobody could see is not drawn"
        );
        assert!(multiples(Span::new(0.0, 1.0), 0.0).is_empty());
        assert!(multiples(Span::new(f64::NAN, 1.0), 1.0).is_empty());
        assert!(multiples(Span::new(-0.5, 0.5), 1.0)[0].is_sign_positive());
    }

    #[test]
    fn the_one_point_seven_tick_survives_multiplication_rounding() {
        for span in [
            Span::new(0.0, 1.7),
            Span::new(1.7, 0.0),
            Span::new(-1.7, 0.0),
        ] {
            let marks = multiples(span, 0.1);
            assert_eq!(marks.len(), 18);
            assert!(close(marks[0], span.low.min(span.high)));
            assert!(close(marks[17], span.low.max(span.high)));
            assert!(marks.iter().all(|value| value.is_finite()));
            assert!(marks.windows(2).all(|pair| pair[0] < pair[1]));
        }
        let marks = multiples(Span::new(0.0, 1.7), 0.1);
        assert_eq!(number_label(marks[17], 0.1), "1.7");
        for value in [-1.7, 1.7] {
            let marks = multiples(Span::new(value, value), 0.1);
            assert_eq!(marks.len(), 1);
            assert!(close(marks[0], value));
        }
        assert!(multiples(Span::new(0.05, 0.05), 0.1).is_empty());
    }

    #[test]
    fn positive_edge_ticks_survive_division_rounding() {
        let marks = multiples(Span::new(0.0, 4.3), 0.1);
        assert_eq!(marks.len(), 44);
        assert_eq!(marks.first(), Some(&0.0));
        assert_eq!(marks.last(), Some(&4.3));
        assert_eq!(multiples(Span::new(4.3, 4.3), 0.1), [4.3]);
        assert_eq!(
            multiples(Span::new(0.0, 4.3_f64.next_down()), 0.1).last(),
            Some(&4.2),
            "a multiple beyond the span is not added"
        );
    }

    #[test]
    fn negative_edge_ticks_survive_division_rounding() {
        let marks = multiples(Span::new(-4.3, 0.0), 0.1);
        assert_eq!(marks.len(), 44);
        assert_eq!(marks.first(), Some(&-4.3));
        assert_eq!(marks.last(), Some(&0.0));
        assert_eq!(multiples(Span::new(-4.3, -4.3), 0.1), [-4.3]);
        assert_eq!(
            multiples(Span::new((-4.3_f64).next_up(), 0.0), 0.1).first(),
            Some(&-4.2),
            "a multiple before the span is not added"
        );
    }

    #[test]
    fn a_rounded_out_upper_edge_has_a_tick() {
        let span = Span::new(0.0, 4.25).rounded_out(0.1);
        assert_eq!(span, Span::new(0.0, 4.3));
        let marks = multiples(span, 0.1);
        assert_eq!(marks.last(), Some(&span.high));
    }

    #[test]
    fn multiplied_decimal_edges_keep_both_endpoint_ticks() {
        for step in [0.1, 0.01] {
            for k in 1..=2000 {
                let low = f64::from(k - 1) * step;
                let high = f64::from(k) * step;
                // Adjacent multiples exercise every edge without asking for
                // more ticks than the work cap permits.
                for span in [Span::new(low, high), Span::new(-high, -low)] {
                    let marks = multiples(span, step);
                    assert_eq!(marks.first(), Some(&span.low), "{span:?}, step {step}");
                    assert_eq!(marks.last(), Some(&span.high), "{span:?}, step {step}");
                    assert_eq!(marks.len(), 2, "{span:?}, step {step}");
                    assert!(marks.iter().all(|value| value.is_finite()));
                    assert!(marks.windows(2).all(|pair| pair[0] < pair[1]));
                }
            }
        }
    }

    #[test]
    fn numeric_candidates_are_bounded_even_when_the_index_cannot_increment() {
        let large = 2.0_f64.powi(53);
        assert_eq!(tick_offsets(large, large).len(), 1);
        assert_eq!(tick_offsets(large, large + 4.0).len(), 5);
        assert_eq!(tick_offsets(0.0, MOST_TICKS as f64).len(), MOST_TICKS + 1);
        assert!(tick_offsets(0.0, MOST_TICKS as f64 + 1.0).is_empty());
        assert!(tick_offsets(f64::INFINITY, f64::INFINITY).is_empty());
        assert_eq!(
            multiples(Span::new(large, large + 4.0), 1.0),
            [large, large + 2.0, large + 4.0]
        );
        assert_eq!(
            multiples(Span::new(-large - 4.0, -large), 1.0),
            [-large - 4.0, -large - 2.0, -large]
        );
        for value in [large, -large, 1e20, -1e20, f64::MAX, -f64::MAX] {
            assert_eq!(tick_offsets(value, value).len(), 1);
            assert_eq!(multiples(Span::new(value, value), 1.0), [value]);
        }
        assert_eq!(multiples(Span::new(0.0, 1000.0), 1.0).len(), MOST_TICKS + 1);
        assert_eq!(
            multiples(Span::new(-0.5, 0.5), 0.25),
            [-0.5, -0.25, 0.0, 0.25, 0.5]
        );
        let tenths = multiples(Span::new(-1.0, 1.0), 0.1);
        assert_eq!(tenths.len(), 21);
        assert_eq!(tenths.first(), Some(&-1.0));
        assert_eq!(tenths.last(), Some(&1.0));
        assert_eq!(tenths[10], 0.0);
        assert!(tenths[10].is_sign_positive());
        for (span, step) in [
            (Span::new(large, large + 32.0), 0.5),
            (Span::new(1e20, 1e20 + 65536.0), 1000.0),
            (Span::new(f64::MAX.next_down(), f64::MAX), f64::MAX / 2.0),
            (Span::new(0.0, 1.0), f64::from_bits(1)),
        ] {
            let marks = multiples(span, step);
            assert!(marks.len() <= MOST_TICKS + 1);
            assert!(marks
                .iter()
                .all(|value| value.is_finite() && span.contains(*value)));
            assert!(marks.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }

    #[test]
    fn moment_candidates_have_a_direct_work_bound_at_integer_limits() {
        for offset in [i32::MIN, -7200, 0, 7200, i32::MAX] {
            let zone = TimeZone::fixed(offset);
            for first in [i64::MIN, i64::MIN + 1024, 0, i64::MAX - 1024, i64::MAX] {
                for count in [1, 2, u32::MAX] {
                    for unit in [Unit::Second, Unit::Minute, Unit::Hour] {
                        let candidates = clock_candidates(first, TimeStep::new(count, unit), &zone);
                        assert_eq!(
                            candidates.size_hint(),
                            (MAXIMUM_MOMENT_CANDIDATES, Some(MAXIMUM_MOMENT_CANDIDATES))
                        );
                        assert_eq!(candidates.count(), MAXIMUM_MOMENT_CANDIDATES);
                    }
                    for unit in [Unit::Day, Unit::Week, Unit::Month, Unit::Year] {
                        let candidates =
                            calendar_candidates(first, TimeStep::new(count, unit), &zone);
                        assert!(candidates.size_hint().1.unwrap() <= MAXIMUM_MOMENT_CANDIDATES);
                        assert!(candidates.count() <= MAXIMUM_MOMENT_CANDIDATES);
                    }
                }
            }
            for value in [
                i64::MIN as f64,
                (i64::MAX as f64).next_down(),
                1e20,
                -1e20,
                f64::MAX,
                -f64::MAX,
            ] {
                for unit in [
                    Unit::Second,
                    Unit::Minute,
                    Unit::Hour,
                    Unit::Day,
                    Unit::Week,
                    Unit::Month,
                    Unit::Year,
                ] {
                    let span = Span::new(value, value);
                    let marks = moments(span, TimeStep::new(1, unit), &zone);
                    assert!(marks.len() <= MAXIMUM_MOMENT_CANDIDATES);
                    assert!(marks.iter().all(|at| at.is_finite() && span.contains(*at)));
                    assert!(marks.windows(2).all(|pair| pair[0] < pair[1]));
                    if value.abs() > i64::MAX as f64 {
                        assert!(marks.is_empty());
                    }
                }
            }
        }
        let zone = TimeZone::utc();
        let step = TimeStep::new(1, Unit::Second);
        assert_eq!(
            moments(Span::new(0.0, 1000.0), step, &zone).len(),
            MOST_TICKS + 1
        );
        assert_eq!(
            moments(Span::new(2.0, -2.0), step, &zone),
            [-2.0, -1.0, 0.0, 1.0, 2.0]
        );
        assert_eq!(
            moments(
                Span::new(-1.0, 1.0),
                TimeStep::new(u32::MAX, Unit::Day),
                &zone
            ),
            [0.0]
        );
        assert_eq!(moments(Span::new(0.25, 1.75), step, &zone), [1.0]);
        assert!(moments(Span::new(0.25, 0.75), step, &zone).is_empty());
        assert_eq!(
            moments(Span::new(i64::MIN as f64, i64::MIN as f64), step, &zone),
            [i64::MIN as f64]
        );
    }

    #[test]
    fn a_label_is_written_to_the_precision_its_own_step_needs() {
        assert_eq!(number_label(0.25, 0.25), "0.25");
        assert_eq!(number_label(1.125, 0.125), "1.125");
        assert_eq!(number_label(2.5, 2.5), "2.5");
        assert_eq!(number_label(0.6, 0.2 * 3.0), "0.6");
        assert_eq!(number_label(0.2, 0.2), "0.2");
        assert_eq!(number_label(0.4, 0.2), "0.4");
        assert_eq!(
            [71.0, 71.5, 72.0].map(|value| number_label(value, 0.5)),
            ["71.0", "71.5", "72.0"],
            "a set of labels keeps one number of decimals"
        );
        assert_eq!(number_label(100.0, 100.0), "100", "and never 100.00");
        assert_eq!(number_label(-5.0, 1.0), format!("{MINUS}5"));
        assert_eq!(number_label(0.0, 0.5), "0.0");
        assert_eq!(number_label(-0.04, 0.5), "0.0", "never a negative nought");
        assert_eq!(number_label(2e15, 1e14), "2\u{d7}10^15");
        assert_eq!(
            number_label(1.0, 0.0),
            "",
            "a step of nothing labels nothing"
        );
    }

    #[test]
    fn a_readout_number_keeps_the_digits_it_was_asked_for() {
        assert_eq!(number_with_digits(1.0 / 3.0, 6), "0.333333");
        assert_eq!(number_with_digits(-1234.5678, 6), format!("{MINUS}1234.57"));
        assert_eq!(number_with_digits(1.5e20, 6), "1.5\u{d7}10^20");
        assert_eq!(number_with_digits(f64::NAN, 6), "undefined");
        assert_eq!(
            number_with_digits(f64::NEG_INFINITY, 6),
            format!("{MINUS}\u{221e}")
        );
    }

    #[test]
    fn a_scale_puts_the_low_end_at_the_left_and_at_the_bottom() {
        let across = Scale::across(Span::new(-1.0, 3.0), 10.0, 410.0);
        assert!(close(across.place(-1.0), 10.0));
        assert!(close(across.place(3.0), 410.0));
        assert!(close(across.place(1.0), 210.0));
        assert!(close(across.value_at(110.0), 0.0));
        assert!(close(across.pixels_per_unit(), 100.0));
        let up = Scale::up(Span::new(0.0, 100.0), 200.0, 0.0);
        assert!(
            close(up.place(0.0), 200.0),
            "the low value is at the bottom"
        );
        assert!(close(up.place(100.0), 0.0));
        assert!(close(up.value_at(50.0), 75.0));
        assert!(close(up.pixels_per_unit(), 2.0));
    }

    #[test]
    fn a_span_is_found_padded_and_zoomed_about_a_point() {
        let span = Span::of([3.0, f64::NAN, -1.0, 2.0]).expect("finite values");
        assert_eq!(span, Span::new(-1.0, 3.0));
        assert_eq!(Span::of([f64::NAN]), None);
        assert_eq!(span.padded(0.25), Span::new(-2.0, 4.0));
        assert_eq!(Span::new(5.0, 5.0).at_least(2.0), Span::new(4.0, 6.0));
        assert_eq!(Span::new(0.3, 9.2).rounded_out(2.0), Span::new(0.0, 10.0));
        let zoomed = Span::new(0.0, 10.0).scaled_about(2.0, 0.5);
        assert_eq!(
            zoomed,
            Span::new(1.0, 6.0),
            "the point zoomed about stays put"
        );
        assert!(close(zoomed.share(2.0), Span::new(0.0, 10.0).share(2.0)));
    }

    /// `2026-10-04 00:00 UTC`.
    const SUNDAY: i64 = 1_791_072_000;

    #[test]
    fn chart_labels_follow_the_region_language_and_week_start() {
        let zone = TimeZone::utc();
        let at = (SUNDAY + 13 * 3600 + 65) as f64;
        let week_span = Span::new(SUNDAY as f64, (SUNDAY + 13 * 86_400) as f64);
        let week = TimeStep::new(1, Unit::Week);
        let german = regional::Preferences {
            language: regional::Language::German,
            region: Some(regional::Region::Germany),
            first_weekday: Some(regional::FirstWeekday::Wednesday),
            ..Default::default()
        };
        regional::with_preferences(&german, || {
            assert_eq!(number_with_digits(-1234.5, 6), "−1.234,5");
            assert_eq!(number_label(-0.04, 0.5), "0,0");
            assert_eq!(number_with_digits(2.5e-9, 6), "2,5×10^−9");
            assert_eq!(duration_label(1.5, 0.5), "0:01,5");
            assert_eq!(
                moment_label(at, TimeStep::new(1, Unit::Second), &zone),
                "13:01:05"
            );
            assert_eq!(
                moment_label(at, TimeStep::new(1, Unit::Day), &zone),
                "4. Okt."
            );
            assert_eq!(
                moment_label(at, TimeStep::new(1, Unit::Month), &zone),
                "Okt",
                "the standalone month uses the locale's standalone abbreviation"
            );
            assert_eq!(moment_readout(at, &zone, true), "So 4. Okt. 2026 13:01:05");
            let ticks = moments(week_span, week, &zone);
            assert_eq!(ticks.len(), 2);
            assert!(ticks
                .iter()
                .all(|at| localtime::weekday(*at as i64, 0) == 2));
        });
        let american = regional::Preferences {
            region: Some(regional::Region::UnitedStates),
            ..Default::default()
        };
        regional::with_preferences(&american, || {
            assert_eq!(number_label(1234.5, 0.5), "1,234.5");
            let clock = moment_label(at, TimeStep::new(1, Unit::Hour), &zone);
            assert!(
                clock.starts_with("1:01") && clock.ends_with("PM"),
                "{clock}"
            );
            assert_eq!(
                moment_label(at, TimeStep::new(1, Unit::Day), &zone),
                "Oct 4"
            );
            let readout = moment_readout(at, &zone, true);
            assert!(
                readout.contains("Oct 4, 2026") && readout.contains("1:01:05"),
                "{readout}"
            );
            let ticks = moments(week_span, week, &zone);
            assert_eq!(ticks.len(), 2);
            assert!(ticks
                .iter()
                .all(|at| localtime::weekday(*at as i64, 0) == 6));
        });
    }

    #[test]
    fn a_time_step_is_one_a_clock_or_a_calendar_has() {
        assert_eq!(time_step(60.0, 6.0), TimeStep::new(10, Unit::Second));
        assert_eq!(time_step(3600.0, 6.0), TimeStep::new(10, Unit::Minute));
        assert_eq!(time_step(86_400.0, 6.0), TimeStep::new(6, Unit::Hour));
        assert_eq!(time_step(86_400.0 * 7.0, 6.0), TimeStep::new(2, Unit::Day));
        assert_eq!(
            time_step(86_400.0 * 30.0, 6.0),
            TimeStep::new(1, Unit::Week)
        );
        assert_eq!(
            time_step(86_400.0 * 365.0, 6.0),
            TimeStep::new(3, Unit::Month)
        );
        assert_eq!(
            time_step(86_400.0 * 365.0 * 300.0, 6.0),
            TimeStep::new(50, Unit::Year),
            "past a decade it counts as a number axis does"
        );
    }

    #[test]
    fn clock_ticks_stand_on_the_local_clock_and_midnight_says_the_day() {
        let zone = TimeZone::fixed(2 * 3600);
        // From 21:50 to 02:10 local time, Saturday night into Sunday.
        let span = Span::new((SUNDAY - 3600 * 4 - 600) as f64, (SUNDAY + 600) as f64);
        let step = TimeStep::new(1, Unit::Hour);
        let ticks = moments(span, step, &zone);
        let labels: Vec<String> = ticks
            .iter()
            .map(|at| moment_label(*at, step, &zone))
            .collect();
        assert_eq!(labels, ["22:00", "23:00", "4 Oct", "01:00", "02:00"]);
        assert_eq!(ticks[2], (SUNDAY - 2 * 3600) as f64, "local midnight");
    }

    #[test]
    fn calendar_ticks_stand_on_local_midnights_and_firsts_of_the_month() {
        let zone = TimeZone::fixed(-5 * 3600);
        let days = moments(
            Span::new(SUNDAY as f64, (SUNDAY + 86_400 * 4) as f64),
            TimeStep::new(1, Unit::Day),
            &zone,
        );
        assert_eq!(days.len(), 4);
        for at in &days {
            assert_eq!(localtime::civil(*at as i64, -5 * 3600).hour, 0);
        }
        let step = TimeStep::new(3, Unit::Month);
        let quarters = moments(
            Span::new(SUNDAY as f64, (SUNDAY + 86_400 * 400) as f64),
            step,
            &zone,
        );
        let labels: Vec<String> = quarters
            .iter()
            .map(|at| moment_label(*at, step, &zone))
            .collect();
        assert_eq!(labels, ["Jan 2027", "Apr", "Jul", "Oct"]);
        let weeks = moments(
            Span::new(SUNDAY as f64, (SUNDAY + 86_400 * 13) as f64),
            TimeStep::new(1, Unit::Week),
            &TimeZone::utc(),
        );
        assert_eq!(weeks.len(), 2);
        assert_eq!(localtime::weekday(weeks[0] as i64, 0), 0, "a Monday");
    }

    #[test]
    fn a_summer_time_change_neither_doubles_nor_drops_a_tick() {
        // An hour forward at 02:00 local, one hour after midnight UTC+1.
        let change = SUNDAY + 3600;
        let zone = TimeZone::stated(3600, vec![(change, 7200)]);
        let ticks = moments(
            Span::new((SUNDAY - 3600) as f64, (SUNDAY + 4 * 3600) as f64),
            TimeStep::new(1, Unit::Hour),
            &zone,
        );
        let mut previous = f64::NEG_INFINITY;
        for at in &ticks {
            assert!(*at > previous, "ticks only move forward");
            previous = *at;
        }
        let step = TimeStep::new(1, Unit::Hour);
        let labels: Vec<String> = ticks
            .iter()
            .map(|at| moment_label(*at, step, &zone))
            .collect();
        assert!(labels.contains(&"03:00".to_owned()));
        assert!(
            !labels.contains(&"02:00".to_owned()),
            "the hour that never was"
        );
    }

    #[test]
    fn the_first_tick_says_which_day_or_which_year_the_rest_are_in() {
        let zone = TimeZone::utc();
        let hour = TimeStep::new(1, Unit::Hour);
        let afternoon = moments(
            Span::new(
                (SUNDAY + 13 * 3600 - 60) as f64,
                (SUNDAY + 16 * 3600) as f64,
            ),
            hour,
            &zone,
        );
        assert_eq!(
            moment_labels(&afternoon, hour, &zone),
            ["4 Oct 13:00", "14:00", "15:00", "16:00"]
        );
        let day = TimeStep::new(1, Unit::Day);
        let days = moments(
            Span::new(SUNDAY as f64, (SUNDAY + 2 * 86_400) as f64),
            day,
            &zone,
        );
        assert_eq!(
            moment_labels(&days, day, &zone),
            ["4 Oct 2026", "5 Oct", "6 Oct"]
        );
        let midnight = moments(
            Span::new(SUNDAY as f64, (SUNDAY + 3600) as f64),
            hour,
            &zone,
        );
        assert_eq!(
            moment_labels(&midnight, hour, &zone),
            ["4 Oct 2026", "01:00"]
        );
    }

    #[test]
    fn a_duration_steps_as_a_clock_does_and_by_whole_frames_below_a_second() {
        assert_eq!(duration_step(60.0, 6.0, 0.0), 10.0);
        assert_eq!(duration_step(600.0, 5.0, 0.0), 120.0);
        assert_eq!(duration_step(7200.0, 4.0, 0.0), 1800.0);
        assert_eq!(duration_step(1.0, 5.0, 0.0), 0.2);
        let frame = 0.04;
        let step = duration_step(0.5, 10.0, frame);
        assert!(
            (step / frame).fract().abs() < 1e-9,
            "{step} is whole frames"
        );
        assert!(step >= frame);
        assert_eq!(
            duration_step(0.01, 10.0, frame),
            frame,
            "never finer than a frame"
        );
        assert_eq!(duration_step(3.0, 3.0, frame), 1.0);
        for (rate, rough, frames) in [
            (60.0, 0.3, 20.0),
            (60.0, 0.6, 60.0),
            (30.0, 0.4, 15.0),
            (24.0, 0.2, 6.0),
            (25.0, 0.1, 5.0),
        ] {
            let step = duration_step(rough, 1.0, 1.0 / rate) * rate;
            assert!((step - frames).abs() < 1e-9, "{rate} fps: {step} frames");
        }
        // 29.97 frames a second: whole frames, as near to the clock as they come.
        let step = duration_step(0.4, 1.0, 1001.0 / 30_000.0) * 30_000.0 / 1001.0;
        assert!((step - 15.0).abs() < 1e-9, "{step} frames");
    }

    #[test]
    fn a_duration_is_written_as_a_clock_from_nought() {
        assert_eq!(duration_label(0.0, 10.0), "0:00");
        assert_eq!(duration_label(75.0, 15.0), "1:15");
        assert_eq!(duration_label(3725.0, 60.0), "1:02:05");
        assert_eq!(duration_label(1.5, 0.5), "0:01.5");
        assert_eq!(duration_label(0.25, 0.05), "0:00.25");
        assert_eq!(duration_label(0.25, 0.25), "0:00.25");
        assert_eq!(duration_label(-30.0, 10.0), "\u{2212}0:30");
    }

    #[test]
    fn a_readout_moment_says_the_day_and_the_clock() {
        assert_eq!(
            moment_readout((SUNDAY + 3600 * 13 + 65) as f64, &TimeZone::utc(), true),
            "Sun 4 Oct 2026 13:01:05"
        );
        assert_eq!(
            moment_readout((SUNDAY + 3600 * 13 + 65) as f64, &TimeZone::utc(), false),
            "Sun 4 Oct 2026 13:01"
        );
    }
}
