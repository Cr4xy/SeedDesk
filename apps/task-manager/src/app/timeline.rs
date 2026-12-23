//! The one stretch of time every performance graph shows.
//!
//! All seven graphs are drawn from the same recorded samples against the same
//! clock, so a spike stands at the same place in each of them whatever any one
//! of them could not measure. A sample names the second it was taken in and
//! describes the time since the sample before it.
//!
//! A graph with more seconds than pixel columns puts several samples into one
//! column and draws the highest of them, so a spike that lasted one second is
//! still there with three hours on the screen. Which samples share a column is
//! decided by the clock and not by how far they are from the newest one: the
//! picture moves to the left as time passes, and its columns keep their heights.

use std::collections::VecDeque;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::locale;
use crate::record::Sample;

/// How far apart two samples may be, in seconds, for the later one to speak for
/// the time between them. The recorder looks once a second and writes whole
/// seconds, so a second without a sample of its own is ordinary; a longer gap
/// is time nobody recorded.
const BRIDGED_SECONDS: u64 = 3;

/// How much time the performance graphs show. Its serialized names are what a
/// preference file keeps, whatever language the labels are in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeWindow {
    #[default]
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "30m")]
    ThirtyMinutes,
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "3h")]
    ThreeHours,
}

impl TimeWindow {
    pub const ALL: [Self; 4] = [
        Self::FiveMinutes,
        Self::ThirtyMinutes,
        Self::OneHour,
        Self::ThreeHours,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::FiveMinutes => 0,
            Self::ThirtyMinutes => 1,
            Self::OneHour => 2,
            Self::ThreeHours => 3,
        }
    }

    #[must_use]
    pub const fn seconds(self) -> u32 {
        match self {
            Self::FiveMinutes => 5 * 60,
            Self::ThirtyMinutes => 30 * 60,
            Self::OneHour => 60 * 60,
            Self::ThreeHours => 3 * 60 * 60,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        locale::text(match self {
            Self::FiveMinutes => "5 min",
            Self::ThirtyMinutes => "30 min",
            Self::OneHour => "1 h",
            Self::ThreeHours => "3 h",
        })
    }

    #[must_use]
    pub fn command(self) -> &'static str {
        locale::text(match self {
            Self::FiveMinutes => "Show the last 5 minutes",
            Self::ThirtyMinutes => "Show the last 30 minutes",
            Self::OneHour => "Show the last hour",
            Self::ThreeHours => "Show the last 3 hours",
        })
    }
}

/// The seconds after `end - span` up to and including `end`, laid out across a
/// plot `width` pixels wide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeline {
    pub end: u64,
    pub span: u32,
}

impl Timeline {
    /// Where the left edge of the graphs stands, in seconds since the epoch.
    #[must_use]
    pub fn start(self) -> f64 {
        self.end as f64 - f64::from(self.span)
    }

    #[must_use]
    pub const fn shows(self, second: u64) -> bool {
        second <= self.end && self.end - second < self.span as u64
    }

    #[must_use]
    pub fn across(self, width: i32) -> Columns {
        let width = u32::try_from(width).unwrap_or(0);
        let count = width.min(self.span);
        Columns {
            timeline: self,
            width,
            count,
            newest: place(self.end, count, self.span),
        }
    }
}

/// The columns of one graph: as many as it has pixels, or as it has seconds
/// where those are fewer, so that each is at least one second long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Columns {
    timeline: Timeline,
    width: u32,
    count: u32,
    /// [`place`] of the newest second.
    newest: u64,
}

/// Which column `second` falls in, counted from the epoch, where `count` of
/// them last `span` seconds.
fn place(second: u64, count: u32, span: u32) -> u64 {
    second.saturating_mul(u64::from(count)) / u64::from(span.max(1))
}

impl Columns {
    /// The column `second` is drawn in, from the left.
    #[must_use]
    pub fn of(self, second: u64) -> Option<usize> {
        if self.count == 0 || !self.timeline.shows(second) {
            return None;
        }
        let back = self.newest - place(second, self.count, self.timeline.span);
        let back = usize::try_from(back).ok()?;
        // The oldest column is cut off by the left edge of the graph wherever
        // the newest one has only begun; what it loses stays in the next one.
        Some((self.count as usize - 1).saturating_sub(back))
    }

    /// The column drawn at `pixel` pixels from the plot's left edge.
    #[must_use]
    pub fn at_pixel(self, pixel: i32) -> Option<usize> {
        let pixel = u32::try_from(pixel).ok().filter(|at| *at < self.width)?;
        usize::try_from(u64::from(pixel) * u64::from(self.count) / u64::from(self.width)).ok()
    }

    /// The pixels `column` is drawn across, from the plot's left edge: the
    /// first of them, and the one after the last.
    #[must_use]
    pub fn pixels(self, column: usize) -> (i32, i32) {
        let edge = |column: usize| {
            let count = u64::from(self.count.max(1));
            let pixel = (column as u64 * u64::from(self.width)).div_ceil(count);
            i32::try_from(pixel).unwrap_or(i32::MAX)
        };
        (edge(column), edge(column + 1))
    }

    /// How many seconds one pixel stands for.
    #[must_use]
    pub fn seconds_per_pixel(self) -> f64 {
        f64::from(self.timeline.span) / f64::from(self.width.max(1))
    }

    /// The highest value `read` gives in each column. A column nothing was
    /// measured in has none, which is not the same as a nought.
    pub fn peaks(
        self,
        samples: &VecDeque<Arc<Sample>>,
        read: impl Fn(&Sample) -> Option<f64>,
    ) -> Vec<Option<f64>> {
        let mut peaks: Vec<Option<f64>> = vec![None; self.count as usize];
        for covered in covered(samples, self.timeline) {
            let Some(value) = read(covered.sample) else {
                continue;
            };
            for column in covered.columns(self) {
                let peak = &mut peaks[column];
                *peak = Some(peak.map_or(value, |peak| peak.max(value)));
            }
        }
        peaks
    }

    /// `peaks` as the points of a chart whose bottom axis is the clock: one for
    /// every pixel, each [`Self::seconds_per_pixel`] wide.
    #[must_use]
    pub fn points(self, peaks: &[Option<f64>]) -> Vec<(f64, f64)> {
        let start = self.timeline.start();
        let each = self.seconds_per_pixel();
        (0..self.width)
            .map(|pixel| {
                let value = i32::try_from(pixel)
                    .ok()
                    .and_then(|pixel| self.at_pixel(pixel))
                    .and_then(|column| peaks.get(column).copied().flatten());
                (
                    f64::from(pixel).mul_add(each, start),
                    value.unwrap_or(f64::NAN),
                )
            })
            .collect()
    }

    /// The sample `rank` puts highest among those drawn in `column`, the
    /// newest of them where several are equal.
    pub fn peak_sample<'a>(
        self,
        samples: &'a VecDeque<Arc<Sample>>,
        column: usize,
        rank: impl Fn(&Sample) -> Option<(f64, f64)>,
    ) -> Option<Peak<'a>> {
        let mut found: Option<(Peak<'a>, (f64, f64))> = None;
        for covered in covered(samples, self.timeline) {
            if !covered.columns(self).any(|each| each == column) {
                continue;
            }
            let Some(ranked) = rank(covered.sample) else {
                continue;
            };
            let taken = covered.sample.taken;
            found = Some(match found {
                None => (
                    Peak {
                        sample: covered.sample,
                        first: taken,
                        last: taken,
                    },
                    ranked,
                ),
                Some((peak, highest)) => {
                    let higher = ranked
                        .0
                        .total_cmp(&highest.0)
                        .then(ranked.1.total_cmp(&highest.1))
                        .is_gt();
                    (
                        Peak {
                            sample: if higher { covered.sample } else { peak.sample },
                            first: peak.first.min(taken),
                            last: peak.last.max(taken),
                        },
                        if higher { ranked } else { highest },
                    )
                }
            });
        }
        found.map(|(peak, _)| peak)
    }
}

/// The highest sample of one column, and when the first and the last sample
/// drawn in that column were taken.
#[derive(Clone, Copy, Debug)]
pub struct Peak<'a> {
    pub sample: &'a Sample,
    pub first: u64,
    pub last: u64,
}

/// A sample, and the first second it speaks for.
struct Covered<'a> {
    sample: &'a Sample,
    from: u64,
}

impl Covered<'_> {
    fn columns(&self, columns: Columns) -> impl Iterator<Item = usize> {
        let mut last = None;
        (self.from..=self.sample.taken)
            .filter_map(move |second| columns.of(second))
            .filter(move |column| last.replace(*column) != Some(*column))
    }
}

/// The samples with something to draw on `timeline`, newest first.
fn covered(
    samples: &VecDeque<Arc<Sample>>,
    timeline: Timeline,
) -> impl Iterator<Item = Covered<'_>> {
    let newest_first = || samples.iter().rev().map(Arc::as_ref);
    newest_first()
        .zip(newest_first().skip(1).map(Some).chain([None]))
        // Samples from before a clock that was set back are later than the
        // newest one, and are passed over rather than ending the search.
        .take_while(move |(sample, _)| sample.taken > timeline.end || timeline.shows(sample.taken))
        .filter(move |(sample, _)| sample.taken <= timeline.end)
        .map(|(sample, before)| Covered {
            sample,
            from: before
                .map(|before| before.taken)
                .filter(|before| *before < sample.taken && sample.taken - before <= BRIDGED_SECONDS)
                .map_or(sample.taken, |before| before + 1),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(taken: impl IntoIterator<Item = (u64, Option<f64>)>) -> VecDeque<Arc<Sample>> {
        taken
            .into_iter()
            .map(|(taken, cpu)| {
                Arc::new(Sample {
                    taken,
                    cpu,
                    ..Sample::default()
                })
            })
            .collect()
    }

    fn last(end: u64, window: TimeWindow) -> Timeline {
        Timeline {
            end,
            span: window.seconds(),
        }
    }

    #[test]
    fn a_window_is_kept_by_a_name_that_no_language_changes() {
        for (window, name) in TimeWindow::ALL.into_iter().zip(["5m", "30m", "1h", "3h"]) {
            let kept = serde_json::to_value(window).unwrap();
            assert_eq!(kept, name);
            assert_eq!(serde_json::from_value::<TimeWindow>(kept).unwrap(), window);
            assert_eq!(TimeWindow::ALL[window.index()], window);
        }
        assert_eq!(TimeWindow::default(), TimeWindow::FiveMinutes);
        assert!(serde_json::from_value::<TimeWindow>("2h".into()).is_err());
    }

    #[test]
    fn every_second_in_sight_has_a_column_and_every_column_its_own_pixels() {
        for window in TimeWindow::ALL {
            for width in [1, 40, 187, 299, 300, 301, 722, 1800, 4000] {
                for end in [1_700_000_000, 1_700_000_001, 1_700_000_017] {
                    let timeline = last(end, window);
                    let columns = timeline.across(width);
                    let span = u64::from(window.seconds());
                    let newest = columns.count as usize - 1;
                    assert_eq!(columns.of(end), Some(newest));
                    assert_eq!(columns.of(end - span), None);
                    assert_eq!(columns.of(end + 1), None);
                    let mut previous = 0;
                    for second in end - span + 1..=end {
                        let column = columns.of(second).expect("a second in sight");
                        assert!(column == previous || column == previous + 1);
                        previous = column;
                    }
                    assert_eq!(previous, newest, "the newest second is at the right");

                    let mut edge = 0;
                    for column in 0..=newest {
                        let (from, to) = columns.pixels(column);
                        assert_eq!(from, edge, "no stripe is left between two columns");
                        assert!(to > from);
                        for pixel in from..to {
                            assert_eq!(columns.at_pixel(pixel), Some(column));
                        }
                        edge = to;
                    }
                    assert_eq!(edge, width, "the columns fill the plot");
                    assert_eq!(columns.at_pixel(width), None);
                    assert_eq!(columns.at_pixel(-1), None);
                }
            }
        }
        assert_eq!(last(10, TimeWindow::OneHour).across(0).of(10), None);
    }

    #[test]
    fn one_second_at_its_peak_is_still_drawn_with_three_hours_in_sight() {
        let end = 1_700_000_000;
        let spike = end - 7_321;
        let samples = samples((0..10_240).rev().map(|back| {
            let taken = end - back;
            (taken, Some(if taken == spike { 0.95 } else { 0.1 }))
        }));
        for width in [60, 187, 722] {
            let columns = last(end, TimeWindow::ThreeHours).across(width);
            let peaks = columns.peaks(&samples, |sample| sample.cpu);
            let column = columns.of(spike).unwrap();
            assert_eq!(peaks[column], Some(0.95));
            assert_eq!(
                peaks.iter().flatten().filter(|peak| **peak > 0.1).count(),
                1,
                "and it is drawn once"
            );
            let peak = columns
                .peak_sample(&samples, column, |sample| Some((sample.cpu?, 0.0)))
                .unwrap();
            assert_eq!(peak.sample.taken, spike);
            assert!(peak.first < peak.last && (peak.first..=peak.last).contains(&spike));
            // Three hours are a little more than the recorder keeps.
            assert_eq!(peaks[0], None, "time before the recorder is left blank");
        }
    }

    #[test]
    fn a_columns_height_does_not_depend_on_how_long_ago_it_was() {
        let end = 1_700_000_000;
        let samples = samples((0..4_000).rev().map(|back| {
            (
                end - back,
                Some(((end - back) * 7_919 % 1_000) as f64 / 1_000.0),
            )
        }));
        let drawn = |end: u64| {
            last(end, TimeWindow::ThirtyMinutes)
                .across(187)
                .peaks(&samples, |sample| sample.cpu)
        };
        let (mut stood, mut moved) = (false, false);
        for back in (1..60).rev() {
            let (before, after) = (drawn(end - back), drawn(end - back + 1));
            // The column at either end is only part of one.
            let last = before.len() - 2;
            let still = before[2..last] == after[2..last];
            let along = before[3..last] == after[2..last - 1];
            assert!(still || along, "{back} seconds back the columns changed");
            stood |= still;
            moved |= along;
        }
        assert!(stood && moved);
    }

    #[test]
    fn a_second_the_recorder_skipped_is_filled_and_a_real_gap_is_not() {
        let timeline = last(1_000, TimeWindow::FiveMinutes);
        let columns = timeline.across(300);
        let peaks = columns.peaks(
            &samples([
                (900, Some(0.1)),
                (902, Some(0.2)),
                (902, Some(0.3)),
                (903, None),
                (904, Some(0.4)),
                (950, Some(0.5)),
                (1_000, Some(0.6)),
            ]),
            |sample| sample.cpu,
        );
        let at = |second: u64| peaks[columns.of(second).unwrap()];
        assert_eq!(at(899), None, "the first sample speaks for its own second");
        assert_eq!(at(900), Some(0.1));
        assert_eq!(at(901), Some(0.2), "a skipped second belongs to the next");
        assert_eq!(at(902), Some(0.3), "two in one second keep the higher");
        assert_eq!(at(903), None, "a reading that failed is not a nought");
        assert_eq!(at(904), Some(0.4));
        assert!((905..950).all(|second| at(second).is_none()));
        assert_eq!(at(950), Some(0.5));
    }

    #[test]
    fn samples_from_before_the_clock_was_set_back_do_not_hide_older_ones() {
        let timeline = last(1_000, TimeWindow::FiveMinutes);
        let columns = timeline.across(300);
        let peaks = columns.peaks(
            &samples([
                (600, Some(0.9)),
                (950, Some(0.1)),
                (5_000, Some(0.8)),
                (999, Some(0.2)),
                (1_000, Some(0.3)),
            ]),
            |sample| sample.cpu,
        );
        assert_eq!(
            peaks.iter().flatten().copied().collect::<Vec<_>>(),
            [0.1, 0.2, 0.3]
        );
    }
}
