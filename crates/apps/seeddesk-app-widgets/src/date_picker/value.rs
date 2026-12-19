//! Date, time, and duration values with field formatting; delegates calendar arithmetic to
//! `crate::localtime` (matching app timestamp handling) and adds weekday, month/year stepping, and
//! picker year bounds.

use std::ffi::OsStr;
use std::fmt;

use crate::localtime::{self, TimeZone};

/// The first and the last year a picker offers. A year is written with four
/// digits, as ISO 8601 writes one, and nobody picks a day outside them.
pub const FIRST_YEAR: i64 = 1;
pub const LAST_YEAR: i64 = 9999;

/// Validated calendar date (`Ord` matches chronological order); invalid dates like Feb 30 are
/// rejected by `Date::new` rather than rolling over to March.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: i64,
    month: u32,
    day: u32,
}

impl Date {
    pub const FIRST: Self = Self {
        year: FIRST_YEAR,
        month: 1,
        day: 1,
    };
    pub const LAST: Self = Self {
        year: LAST_YEAR,
        month: 12,
        day: 31,
    };

    #[must_use]
    pub fn new(year: i64, month: u32, day: u32) -> Option<Self> {
        ((FIRST_YEAR..=LAST_YEAR).contains(&year)
            && localtime::days_from_civil(year, month, day).is_some())
        .then_some(Self { year, month, day })
    }

    #[must_use]
    pub const fn year(self) -> i64 {
        self.year
    }

    /// January is one.
    #[must_use]
    pub const fn month(self) -> u32 {
        self.month
    }

    #[must_use]
    pub const fn day(self) -> u32 {
        self.day
    }

    #[must_use]
    pub fn of(unix: i64, zone: &TimeZone) -> Self {
        let moment = localtime::civil(unix, zone.offset_at(unix));
        Self::new(moment.year, moment.month, moment.day).unwrap_or(if moment.year < FIRST_YEAR {
            Self::FIRST
        } else {
            Self::LAST
        })
    }

    #[must_use]
    pub fn today(zone: &TimeZone) -> Self {
        Self::of(localtime::now(), zone)
    }

    /// The days from 1970-01-01 to this one.
    fn days(self) -> i64 {
        localtime::days_from_civil(self.year, self.month, self.day).unwrap_or(0)
    }

    fn from_days(days: i64) -> Self {
        let days = days.clamp(Self::FIRST.days(), Self::LAST.days());
        let moment = localtime::civil(days.saturating_mul(localtime::SECONDS_PER_DAY), 0);
        Self::new(moment.year, moment.month, moment.day).unwrap_or(Self::FIRST)
    }

    #[must_use]
    pub fn weekday(self) -> Weekday {
        // Unix epoch was a Thursday (index 3, Monday = 0).
        Weekday::from_index(usize::try_from((self.days() + 3).rem_euclid(7)).unwrap_or(0))
    }

    #[must_use]
    pub fn add_days(self, days: i64) -> Self {
        Self::from_days(self.days().saturating_add(days))
    }

    /// Shift by `months`, clamping to the last day of shorter target months (e.g. Jan 31 + 1 month
    /// yields the end of Feb).
    #[must_use]
    pub fn add_months(self, months: i64) -> Self {
        let first = FIRST_YEAR * 12;
        let last = LAST_YEAR * 12 + 11;
        let index = (self.year * 12 + i64::from(self.month) - 1)
            .saturating_add(months)
            .clamp(first, last);
        let year = index.div_euclid(12);
        let month = u32::try_from(index.rem_euclid(12)).unwrap_or(0) + 1;
        let day = self.day.min(localtime::days_in_month(year, month));
        Self::new(year, month, day).unwrap_or(self)
    }

    /// The same day `years` later or earlier, the twenty-ninth of February
    /// becoming the twenty-eighth in a year that has none.
    #[must_use]
    pub fn add_years(self, years: i64) -> Self {
        self.add_months(years.saturating_mul(12))
    }

    #[must_use]
    pub const fn first_of_month(self) -> Self {
        Self { day: 1, ..self }
    }

    #[must_use]
    pub const fn days_in_month(self) -> u32 {
        localtime::days_in_month(self.year, self.month)
    }

    #[must_use]
    pub fn days_until(self, other: Self) -> i64 {
        other.days() - self.days()
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('-');
        let year = number(parts.next()?)?;
        let month = u32::try_from(number(parts.next()?)?).ok()?;
        let day = u32::try_from(number(parts.next()?)?).ok()?;
        if parts.next().is_some() {
            return None;
        }
        Self::new(year, month, day)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.year, self.month, self.day
        )
    }
}

fn number(text: &str) -> Option<i64> {
    if text.is_empty() || text.len() > 9 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A day of the week, Monday first, in the order of
/// [`localtime::WEEKDAY_NAMES`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    pub const ALL: [Self; 7] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];

    /// Its place in the week, Monday being nought.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        Self::ALL[index % 7]
    }

    #[must_use]
    pub const fn after(self, days: usize) -> Self {
        Self::from_index(self.index() + days)
    }

    /// The word SeedDesk names it with between its programs:
    /// [`FIRST_WEEKDAY_VARIABLE`] carries one.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Monday => "monday",
            Self::Tuesday => "tuesday",
            Self::Wednesday => "wednesday",
            Self::Thursday => "thursday",
            Self::Friday => "friday",
            Self::Saturday => "saturday",
            Self::Sunday => "sunday",
        }
    }

    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|day| day.word() == word.trim())
    }
}

/// Env var carrying the user's preferred or regional first weekday (encoded as `Weekday::word`)
/// passed to apps when the week does not start on Monday.
pub const FIRST_WEEKDAY_VARIABLE: &str = "SEEDDESK_FIRST_WEEKDAY";

/// Returns the user's first day of the week via `crate::regional` (updating live in running apps),
/// falling back to `FIRST_WEEKDAY_VARIABLE` if the service is unavailable and Monday if unset.
#[must_use]
pub fn first_weekday() -> Weekday {
    if crate::regional::preferences_available() {
        Weekday::from_index(usize::from(crate::regional::first_weekday()))
    } else {
        first_weekday_from(std::env::var_os(FIRST_WEEKDAY_VARIABLE).as_deref())
    }
}

#[must_use]
pub fn first_weekday_from(value: Option<&OsStr>) -> Weekday {
    value
        .and_then(OsStr::to_str)
        .and_then(Weekday::from_word)
        .unwrap_or(Weekday::Monday)
}

/// Clock time (<24h) or elapsed duration (`hours` >= 24 up to `Kind::Length` limit), stored as
/// hours, minutes, and seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time {
    hours: u32,
    minutes: u32,
    seconds: u32,
}

impl Time {
    pub const MIDNIGHT: Self = Self {
        hours: 0,
        minutes: 0,
        seconds: 0,
    };

    #[must_use]
    pub const fn new(hours: u32, minutes: u32, seconds: u32) -> Option<Self> {
        if minutes < 60 && seconds < 60 {
            Some(Self {
                hours,
                minutes,
                seconds,
            })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn from_seconds(total: u64) -> Self {
        let hours = total / 3600;
        Self {
            hours: if hours > u32::MAX as u64 {
                u32::MAX
            } else {
                hours as u32
            },
            minutes: ((total / 60) % 60) as u32,
            seconds: (total % 60) as u32,
        }
    }

    #[must_use]
    pub const fn total_seconds(self) -> u64 {
        self.hours as u64 * 3600 + self.minutes as u64 * 60 + self.seconds as u64
    }

    #[must_use]
    pub const fn hours(self) -> u32 {
        self.hours
    }

    #[must_use]
    pub const fn minutes(self) -> u32 {
        self.minutes
    }

    #[must_use]
    pub const fn seconds(self) -> u32 {
        self.seconds
    }

    #[must_use]
    pub fn of(unix: i64, zone: &TimeZone) -> Self {
        let offset = i64::from(zone.offset_at(unix));
        let local = unix
            .saturating_add(offset)
            .rem_euclid(localtime::SECONDS_PER_DAY);
        Self::from_seconds(u64::try_from(local).unwrap_or(0))
    }

    #[must_use]
    pub const fn whole_minutes(self) -> Self {
        Self { seconds: 0, ..self }
    }
}

/// A day and a time on it: everything a picker holds. A picker that sets
/// only one of the two keeps the other as it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Value {
    pub date: Date,
    pub time: Time,
}

impl Value {
    #[must_use]
    pub fn now(zone: &TimeZone) -> Self {
        let unix = localtime::now();
        Self {
            date: Date::of(unix, zone),
            time: Time::of(unix, zone),
        }
    }

    #[must_use]
    pub fn unix(self, zone: &TimeZone) -> Option<i64> {
        localtime::unix_from_civil(
            localtime::Civil {
                year: self.date.year,
                month: self.date.month,
                day: self.date.day,
                hour: self.time.hours,
                minute: self.time.minutes,
            },
            zone,
        )
        .map(|unix| unix + i64::from(self.time.seconds))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Date,
    Time {
        seconds: bool,
    },
    DateTime {
        seconds: bool,
    },
    /// Duration or interval capped at `longest` seconds, shown as hours, minutes, and optionally
    /// seconds.
    Length {
        longest: u32,
        seconds: bool,
    },
}

impl Kind {
    #[must_use]
    pub const fn has_date(self) -> bool {
        matches!(self, Self::Date | Self::DateTime { .. })
    }

    #[must_use]
    pub const fn has_time(self) -> bool {
        !matches!(self, Self::Date)
    }

    #[must_use]
    pub const fn seconds(self) -> bool {
        match self {
            Self::Date => false,
            Self::Time { seconds } | Self::DateTime { seconds } | Self::Length { seconds, .. } => {
                seconds
            }
        }
    }

    #[must_use]
    pub const fn last_hour(self) -> u32 {
        match self {
            Self::Length { longest, .. } => longest / 3600,
            _ => 23,
        }
    }

    /// Whether steppers wrap around at range bounds (true for wall-clock times; `Kind::Length`
    /// clamps instead).
    #[must_use]
    pub const fn wraps(self) -> bool {
        !matches!(self, Self::Length { .. })
    }

    #[must_use]
    pub fn hold(self, time: Time) -> Time {
        let time = match self {
            Self::Length { longest, .. } => {
                Time::from_seconds(time.total_seconds().min(u64::from(longest)))
            }
            _ => Time {
                hours: time.hours % 24,
                ..time
            },
        };
        if self.seconds() {
            time
        } else {
            time.whole_minutes()
        }
    }
}

/// Field serialization trait for custom text formats without changing the picker; `Kind` defaults
/// to ISO-like dates, `HH:MM[:SS]`, and `H:MM:SS` / `MM:SS` lengths.
pub trait Writing {
    /// Parse `text` into a `Value`, filling any omitted half (e.g. date for a time-only field) from
    /// `now`, or return `None` if unreadable.
    fn read(&self, text: &str, now: Value) -> Option<Value>;

    fn write(&self, value: Value) -> String;
}

impl Writing for Kind {
    fn read(&self, text: &str, now: Value) -> Option<Value> {
        let text = text.trim();
        match *self {
            Self::Date => Some(Value {
                date: Date::parse(text)?,
                time: now.time,
            }),
            Self::Time { .. } => Some(Value {
                date: now.date,
                time: clock(text, 23)?,
            }),
            Self::DateTime { .. } => {
                let (date, time) = match text.split_once(char::is_whitespace) {
                    Some((date, time)) => (date, clock(time.trim(), 23)?),
                    // A day with no time is its midnight, as everywhere else
                    // a written moment is read.
                    None => (text, Time::MIDNIGHT),
                };
                Some(Value {
                    date: Date::parse(date)?,
                    time,
                })
            }
            Self::Length { longest, seconds } => {
                let parts = text.split(':').map(number).collect::<Option<Vec<_>>>()?;
                let total = match (parts.as_slice(), seconds) {
                    (&[hours, minutes, seconds], _) if minutes < 60 && seconds < 60 => {
                        hours * 3600 + minutes * 60 + seconds
                    }
                    (&[minutes, seconds], true) if seconds < 60 => minutes * 60 + seconds,
                    (&[hours, minutes], false) if minutes < 60 => hours * 3600 + minutes * 60,
                    _ => return None,
                };
                let total = u64::try_from(total).ok()?;
                (total <= u64::from(longest)).then_some(Value {
                    date: now.date,
                    time: Time::from_seconds(total),
                })
            }
        }
    }

    fn write(&self, value: Value) -> String {
        let time = self.hold(value.time);
        let clock = || {
            if self.seconds() {
                format!("{:02}:{:02}:{:02}", time.hours, time.minutes, time.seconds)
            } else {
                format!("{:02}:{:02}", time.hours, time.minutes)
            }
        };
        match *self {
            Self::Date => value.date.to_string(),
            Self::Time { .. } => clock(),
            Self::DateTime { .. } => format!("{} {}", value.date, clock()),
            Self::Length { seconds: true, .. } if time.hours == 0 => {
                format!("{}:{:02}", time.minutes, time.seconds)
            }
            Self::Length { seconds: true, .. } => {
                format!("{}:{:02}:{:02}", time.hours, time.minutes, time.seconds)
            }
            Self::Length { seconds: false, .. } => format!("{}:{:02}", time.hours, time.minutes),
        }
    }
}

fn clock(text: &str, last_hour: u32) -> Option<Time> {
    let mut parts = text.split(':');
    let hours = u32::try_from(number(parts.next()?)?).ok()?;
    let minutes = u32::try_from(number(parts.next()?)?).ok()?;
    let seconds = match parts.next() {
        Some(seconds) => u32::try_from(number(seconds)?).ok()?,
        None => 0,
    };
    if parts.next().is_some() || hours > last_hour {
        return None;
    }
    Time::new(hours, minutes, seconds)
}

#[cfg(test)]
mod tests {
    use super::{first_weekday_from, Date, Kind, Time, Value, Weekday, Writing};
    use std::ffi::OsStr;

    fn day(year: i64, month: u32, day: u32) -> Date {
        Date::new(year, month, day).expect("a day the calendar has")
    }

    const NOW: Value = Value {
        date: Date {
            year: 2026,
            month: 10,
            day: 4,
        },
        time: Time {
            hours: 14,
            minutes: 23,
            seconds: 35,
        },
    };

    #[test]
    fn a_day_the_calendar_does_not_have_is_refused_rather_than_moved_on() {
        assert!(Date::new(2026, 2, 29).is_none());
        assert!(Date::new(2024, 2, 29).is_some(), "a leap year has one");
        assert!(Date::new(2026, 4, 31).is_none());
        assert!(Date::new(2026, 13, 1).is_none());
        assert!(Date::new(2026, 1, 0).is_none());
        assert!(
            Date::new(0, 12, 31).is_none(),
            "before the first year offered"
        );
        assert!(Date::new(10_000, 1, 1).is_none(), "past the last");
        assert_eq!(Date::parse("2026-02-30"), None);
        assert_eq!(Date::parse(" 2026-10-04 "), Some(day(2026, 10, 4)));
        for refused in [
            "",
            "2026-10",
            "2026-10-04-01",
            "2026/10/04",
            "-2026-10-04",
            "2026-1o-04",
        ] {
            assert_eq!(Date::parse(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn a_day_is_written_the_way_it_is_read() {
        for written in ["2026-10-04", "0001-01-01", "9999-12-31", "2024-02-29"] {
            assert_eq!(Date::parse(written).unwrap().to_string(), written);
        }
    }

    #[test]
    fn every_day_knows_its_weekday() {
        assert_eq!(day(1970, 1, 1).weekday(), Weekday::Thursday);
        assert_eq!(day(2026, 10, 4).weekday(), Weekday::Sunday);
        assert_eq!(day(2024, 2, 29).weekday(), Weekday::Thursday);
        assert_eq!(day(2000, 1, 1).weekday(), Weekday::Saturday);
        assert_eq!(day(1, 1, 1).weekday(), Weekday::Monday);
    }

    #[test]
    fn a_month_on_keeps_the_day_or_takes_the_last_one_the_month_has() {
        assert_eq!(day(2026, 1, 31).add_months(1), day(2026, 2, 28));
        assert_eq!(day(2024, 1, 31).add_months(1), day(2024, 2, 29));
        assert_eq!(day(2026, 12, 15).add_months(1), day(2027, 1, 15));
        assert_eq!(day(2026, 1, 15).add_months(-1), day(2025, 12, 15));
        assert_eq!(day(2024, 2, 29).add_years(1), day(2025, 2, 28));
        assert_eq!(day(2026, 3, 31).add_months(-25), day(2024, 2, 29));
        assert_eq!(
            day(9999, 12, 1).add_months(1),
            day(9999, 12, 1),
            "no further"
        );
        assert_eq!(day(1, 1, 31).add_months(-1), day(1, 1, 31), "no earlier");
    }

    #[test]
    fn days_go_on_across_months_and_years_and_stop_at_the_ends() {
        assert_eq!(day(2026, 12, 31).add_days(1), day(2027, 1, 1));
        assert_eq!(day(2024, 3, 1).add_days(-1), day(2024, 2, 29));
        assert_eq!(day(2026, 10, 4).add_days(-7), day(2026, 9, 27));
        assert_eq!(day(2026, 10, 4).days_until(day(2026, 11, 4)), 31);
        assert_eq!(Date::LAST.add_days(1), Date::LAST);
        assert_eq!(Date::FIRST.add_days(-1), Date::FIRST);
    }

    #[test]
    fn the_week_begins_where_the_session_says_and_on_monday_otherwise() {
        assert_eq!(first_weekday_from(None), Weekday::Monday);
        assert_eq!(
            first_weekday_from(Some(OsStr::new("sunday"))),
            Weekday::Sunday
        );
        assert_eq!(
            first_weekday_from(Some(OsStr::new("saturday"))),
            Weekday::Saturday
        );
        assert_eq!(
            first_weekday_from(Some(OsStr::new("Sonntag"))),
            Weekday::Monday,
            "a word nobody sends is no first day"
        );
        for day in Weekday::ALL {
            assert_eq!(Weekday::from_word(day.word()), Some(day));
            assert_eq!(Weekday::from_index(day.index()), day);
        }
        assert_eq!(Weekday::Sunday.after(1), Weekday::Monday);
    }

    #[test]
    fn every_kind_reads_what_it_writes() {
        let kinds = [
            Kind::Date,
            Kind::Time { seconds: false },
            Kind::Time { seconds: true },
            Kind::DateTime { seconds: false },
            Kind::DateTime { seconds: true },
            Kind::Length {
                longest: 24 * 3600,
                seconds: true,
            },
            Kind::Length {
                longest: 99 * 3600,
                seconds: false,
            },
        ];
        for kind in kinds {
            let written = kind.write(NOW);
            let read = kind.read(&written, NOW).expect(&written);
            assert_eq!(kind.write(read), written, "{kind:?}");
        }
        assert_eq!(
            Kind::DateTime { seconds: true }.write(NOW),
            "2026-10-04 14:23:35"
        );
        assert_eq!(
            Kind::DateTime { seconds: false }.write(NOW),
            "2026-10-04 14:23"
        );
        assert_eq!(Kind::Time { seconds: false }.write(NOW), "14:23");
    }

    #[test]
    fn a_moment_written_by_hand_is_read_as_every_app_already_reads_one() {
        let kind = Kind::DateTime { seconds: false };
        let read = |text| kind.read(text, NOW);
        assert_eq!(
            read("2026-08-18 07:12").map(|value| (value.date, value.time)),
            Some((day(2026, 8, 18), Time::new(7, 12, 0).unwrap()))
        );
        assert_eq!(
            read("2026-08-18").map(|value| value.time),
            Some(Time::MIDNIGHT),
            "a day alone is its midnight"
        );
        assert_eq!(
            read("2026-08-18 07:12:30").map(|value| value.time.seconds()),
            Some(30),
            "seconds are not refused for not being shown"
        );
        for refused in [
            "",
            "07:12",
            "2026-08-18 24:00",
            "2026-08-18 07:60",
            "2026-02-30 07:12",
        ] {
            assert_eq!(read(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn a_length_is_written_the_way_a_countdown_reads_and_no_longer_than_its_longest() {
        let kind = Kind::Length {
            longest: 24 * 3600,
            seconds: true,
        };
        let length = |seconds| Value {
            time: Time::from_seconds(seconds),
            ..NOW
        };
        assert_eq!(kind.write(length(90)), "1:30");
        assert_eq!(kind.write(length(3723)), "1:02:03");
        assert_eq!(kind.read("1:30", NOW), Some(length(90)));
        assert_eq!(kind.read("24:00:00", NOW), Some(length(24 * 3600)));
        assert_eq!(kind.read("24:00:01", NOW), None, "longer than it allows");
        assert_eq!(
            kind.write(length(30 * 3600)),
            "24:00:00",
            "held to its longest"
        );
        assert_eq!(
            kind.hold(Time::from_seconds(25 * 3600)).total_seconds(),
            24 * 3600
        );
    }

    #[test]
    fn a_picker_without_seconds_writes_none() {
        let kind = Kind::Time { seconds: false };
        assert_eq!(kind.hold(NOW.time).seconds(), 0);
        assert_eq!(Kind::Time { seconds: true }.hold(NOW.time).seconds(), 35);
    }
}
