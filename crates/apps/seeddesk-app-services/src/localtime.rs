//! Reads /etc/localtime (TZif) for instant-accurate local offsets (stdlib lacks zone lookup).
//! Intentionally skips trailing POSIX rules, falling back to the last recorded transition for
//! far-future dates; also parses RFC 3339 (with subseconds) and RFC 5322/822 feed dates.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

const TZIF_MAGIC: &[u8; 4] = b"TZif";
/// Zone files are small; this is far above any of them and stops a damaged
/// one from asking for an unreasonable allocation.
const MAX_TRANSITIONS: usize = 8192;

pub const SECONDS_PER_DAY: i64 = 86_400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeZone {
    /// Ascending transition instants, each with the offset that starts there.
    transitions: Vec<(i64, i32)>,
    initial: i32,
}

impl TimeZone {
    pub const fn utc() -> Self {
        Self {
            transitions: Vec::new(),
            initial: 0,
        }
    }

    pub const fn fixed(offset: i32) -> Self {
        Self {
            transitions: Vec::new(),
            initial: offset,
        }
    }

    pub fn stated(initial: i32, mut transitions: Vec<(i64, i32)>) -> Self {
        transitions.sort_by_key(|(at, _)| *at);
        Self {
            transitions,
            initial,
        }
    }

    /// Footage builds force UTC so file timestamps match the recording's UTC clock.
    pub fn local() -> Self {
        if cfg!(feature = "footage") {
            return Self::utc();
        }
        Self::from_local_bytes(std::fs::read("/etc/localtime").ok().as_deref())
    }

    fn from_local_bytes(bytes: Option<&[u8]>) -> Self {
        bytes.and_then(Self::parse).unwrap_or_else(Self::utc)
    }

    /// Parses a TZif file; for v2+, prefers the second 64-bit table over the leading 32-bit table
    /// to express dates outside 1901-2038.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let header = Header::parse(bytes, 0)?;
        if header.version >= b'2' {
            let after_first = header.end_of_block(4)?;
            if let Some(wide) = Header::parse(bytes, after_first) {
                if let Some(zone) = wide.read_block(bytes, 8) {
                    return Some(zone);
                }
            }
        }
        header.read_block(bytes, 4)
    }

    pub fn offset_at(&self, unix: i64) -> i32 {
        let mut offset = self.initial;
        for (at, applied) in &self.transitions {
            if *at > unix {
                break;
            }
            offset = *applied;
        }
        offset
    }
}

#[derive(Debug)]
struct Header {
    version: u8,
    start: usize,
    is_ut_count: usize,
    is_std_count: usize,
    leap_count: usize,
    transition_count: usize,
    type_count: usize,
    char_count: usize,
}

impl Header {
    fn parse(bytes: &[u8], at: usize) -> Option<Self> {
        let block = bytes.get(at..at.checked_add(44)?)?;
        if &block[..4] != TZIF_MAGIC {
            return None;
        }
        let number = |index: usize| -> usize {
            let four: [u8; 4] = block[20 + index * 4..24 + index * 4]
                .try_into()
                .expect("four bytes");
            u32::from_be_bytes(four) as usize
        };
        Some(Self {
            version: block[4],
            start: at + 44,
            is_ut_count: number(0),
            is_std_count: number(1),
            leap_count: number(2),
            transition_count: number(3),
            type_count: number(4),
            char_count: number(5),
        })
    }

    fn end_of_block(&self, time_size: usize) -> Option<usize> {
        let leap_size = time_size + 4;
        self.start
            .checked_add(self.transition_count.checked_mul(time_size + 1)?)?
            .checked_add(self.type_count.checked_mul(6)?)?
            .checked_add(self.char_count)?
            .checked_add(self.leap_count.checked_mul(leap_size)?)?
            .checked_add(self.is_std_count)?
            .checked_add(self.is_ut_count)
    }

    fn read_block(&self, bytes: &[u8], time_size: usize) -> Option<TimeZone> {
        if self.type_count == 0 || self.transition_count > MAX_TRANSITIONS {
            return None;
        }
        let instants_end = self.start.checked_add(self.transition_count * time_size)?;
        let indices_end = instants_end.checked_add(self.transition_count)?;
        let types_end = indices_end.checked_add(self.type_count * 6)?;
        let instants = bytes.get(self.start..instants_end)?;
        let indices = bytes.get(instants_end..indices_end)?;
        let types = bytes.get(indices_end..types_end)?;

        let offset_of = |index: usize| -> Option<i32> {
            let four: [u8; 4] = types.get(index * 6..index * 6 + 4)?.try_into().ok()?;
            Some(i32::from_be_bytes(four))
        };
        // TZif initial offset is the first non-DST type (isdst byte at offset 4 == 0), or type 0.
        let initial = (0..self.type_count)
            .find(|index| types.get(index * 6 + 4) == Some(&0))
            .or(Some(0))
            .and_then(offset_of)?;

        let mut transitions = Vec::with_capacity(self.transition_count);
        for index in 0..self.transition_count {
            let instant = match time_size {
                8 => {
                    let eight: [u8; 8] = instants.get(index * 8..index * 8 + 8)?.try_into().ok()?;
                    i64::from_be_bytes(eight)
                }
                _ => {
                    let four: [u8; 4] = instants.get(index * 4..index * 4 + 4)?.try_into().ok()?;
                    i64::from(i32::from_be_bytes(four))
                }
            };
            let offset = offset_of(usize::from(*indices.get(index)?))?;
            transitions.push((instant, offset));
        }
        Some(TimeZone {
            transitions,
            initial,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

impl Civil {
    pub fn is_real(self) -> bool {
        (-9999..=9999).contains(&self.year)
            && days_from_civil(self.year, self.month, self.day).is_some()
            && self.hour < 24
            && self.minute < 60
    }
}

/// Converts a Unix timestamp and UTC offset to Civil using the March-start year shift so leap day
/// falls at year-end.
pub fn civil(unix: i64, offset: i32) -> Civil {
    let local = unix.saturating_add(i64::from(offset));
    let days = local.div_euclid(86_400);
    let seconds = local.rem_euclid(86_400);

    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };

    Civil {
        year: if month <= 2 { year + 1 } else { year },
        month: u32::try_from(month).unwrap_or(1),
        day: u32::try_from(day).unwrap_or(1),
        hour: u32::try_from(seconds / 3600).unwrap_or(0),
        minute: u32::try_from((seconds % 3600) / 60).unwrap_or(0),
    }
}

/// Inverse of civil (days since the Unix epoch). Validates day/month first because the March-shift
/// arithmetic would silently wrap invalid dates (e.g. Feb 30 to Mar 2), and caps year at ±1_000_000
/// to prevent overflow.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if !(-1_000_000..=1_000_000).contains(&year) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let (month, day) = (i64::from(month), i64::from(day));
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

pub const fn days_in_month(year: i64, month: u32) -> u32 {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    }
}

pub const MONTH_ABBREVIATIONS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub const WEEKDAY_ABBREVIATIONS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub const WEEKDAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Returns Monday-based weekday index (0..7) into WEEKDAY_ABBREVIATIONS; +3 shifts from the Unix
/// epoch (Thursday).
pub fn weekday(unix: i64, offset: i32) -> usize {
    let days = unix.saturating_add(i64::from(offset)).div_euclid(86_400);
    usize::try_from((days + 3).rem_euclid(7)).unwrap_or(0)
}

pub fn clock(unix: i64, zone: &TimeZone) -> String {
    let moment = civil(unix, zone.offset_at(unix));
    crate::regional::time(moment)
}

pub fn unix_seconds(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

pub fn now() -> i64 {
    unix_seconds(SystemTime::now())
}

/// Two-pass offset resolution; ambiguous or skipped DST wall times resolve to one instant rather
/// than failing.
pub fn unix_from_civil(moment: Civil, zone: &TimeZone) -> Option<i64> {
    let naive = days_from_civil(moment.year, moment.month, moment.day)?
        .saturating_mul(SECONDS_PER_DAY)
        .saturating_add(i64::from(moment.hour) * 3600)
        .saturating_add(i64::from(moment.minute) * 60);
    let mut offset = zone.offset_at(naive);
    for _ in 0..2 {
        offset = zone.offset_at(naive - i64::from(offset));
    }
    Some(naive - i64::from(offset))
}

pub fn write_civil(moment: Civil) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        moment.year, moment.month, moment.day, moment.hour, moment.minute
    )
}

pub fn format_day(unix: i64, zone: &TimeZone) -> String {
    let moment = civil(unix, zone.offset_at(unix));
    crate::regional::date(moment)
}

pub fn format_day_fixed(unix: i64, zone: &TimeZone) -> String {
    let moment = civil(unix, zone.offset_at(unix));
    format!("{:04}-{:02}-{:02}", moment.year, moment.month, moment.day)
}

/// Parses ISO date or date-time strictly (no guessing on invalid calendar/clock values); accepts
/// optional seconds for pasted timestamps and defaults date-only inputs to 00:00 so they sort
/// earliest on that day.
pub fn parse_civil(text: &str) -> Option<Civil> {
    let text = text.trim();
    let (date, time) = match text.split_once(char::is_whitespace) {
        Some((date, rest)) => (date, rest.trim()),
        None => (text, ""),
    };
    let mut parts = date.split('-');
    let year = parts.next()?;
    // A negative year is not a date anybody enters; splitting on the hyphen
    // would make one look like an empty first field.
    if year.is_empty() {
        return None;
    }
    let moment = Civil {
        year: number(year)?,
        month: u32::try_from(number(parts.next()?)?).ok()?,
        day: u32::try_from(number(parts.next()?)?).ok()?,
        hour: 0,
        minute: 0,
    };
    if parts.next().is_some() {
        return None;
    }
    let moment = if time.is_empty() {
        moment
    } else {
        let (hour, minute) = time.split_once(':')?;
        let minute = match minute.split_once(':') {
            Some((minute, seconds)) if number(seconds).is_some_and(|s| (0..60).contains(&s)) => {
                minute
            }
            Some(_) => return None,
            None => minute,
        };
        Civil {
            hour: u32::try_from(number(hour)?).ok()?,
            minute: u32::try_from(number(minute)?).ok()?,
            ..moment
        }
    };
    moment.is_real().then_some(moment)
}

fn number(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

pub fn format(unix: i64, zone: &TimeZone) -> String {
    crate::regional::date_time(civil(unix, zone.offset_at(unix)))
}

pub fn format_fixed(unix: i64, zone: &TimeZone) -> String {
    write_civil(civil(unix, zone.offset_at(unix)))
}

/// Field order is load-bearing: `seconds` precedes `nanos` so derived Ord matches chronological
/// order; serialized strictly with deny_unknown_fields for persisted app documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanos: u32,
}

/// Strict RFC 3339 parser (requires offset with colon, allows T/t/space separator); clamps leap
/// second :60 to end of minute and skips sub-nanosecond digits. Looser service formats are left to
/// caller apps.
pub fn parse_rfc3339(text: &str) -> Option<Timestamp> {
    let bytes = text.trim().as_bytes();
    // The shortest complete form is twenty bytes: date, `T`, time, `Z`.
    if bytes.len() < 20 || !bytes.is_ascii() {
        return None;
    }
    let year = decimal(bytes, 0, 4)?;
    let month = decimal(bytes, 5, 2)?;
    let day = decimal(bytes, 8, 2)?;
    let hour = decimal(bytes, 11, 2)?;
    let minute = decimal(bytes, 14, 2)?;
    let second = decimal(bytes, 17, 2)?;
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = days_from_civil(i64::from(year), month, day)?;

    let mut at = 19;
    let mut nanos = 0u32;
    if bytes[at] == b'.' {
        at += 1;
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            if at - start < 9 {
                nanos = nanos * 10 + u32::from(bytes[at] - b'0');
            }
            at += 1;
        }
        let digits = at - start;
        if digits == 0 {
            return None;
        }
        for _ in digits..9 {
            nanos *= 10;
        }
    }

    let offset = match bytes.get(at)? {
        b'Z' | b'z' if at + 1 == bytes.len() => 0,
        sign @ (b'+' | b'-') if at + 6 == bytes.len() && bytes[at + 3] == b':' => {
            let hours = decimal(bytes, at + 1, 2)?;
            let minutes = decimal(bytes, at + 4, 2)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = i64::from(hours * 3600 + minutes * 60);
            if *sign == b'-' {
                -seconds
            } else {
                seconds
            }
        }
        _ => return None,
    };

    let clock = i64::from(hour * 3600 + minute * 60 + second.min(59));
    Some(Timestamp {
        seconds: days * SECONDS_PER_DAY + clock - offset,
        nanos,
    })
}

/// Parses RFC 5322/822/RSS dates (optional/German weekday & month, US month-day order, 2/3-digit
/// years, parenthesized comments); defaults missing/unknown zones to UTC per RFC 5322 for sorting,
/// and rejects years outside 1900..=2200 as misreads.
pub fn parse_rfc5322(text: &str) -> Option<i64> {
    let text = match text.find('(') {
        Some(at) => &text[..at],
        None => text,
    };
    let text = match text.split_once(',') {
        Some((weekday, rest)) if weekday.trim().chars().all(char::is_alphabetic) => rest,
        _ => text,
    };
    let mut words = text.split_whitespace();
    let mut first = words.next()?;
    // A weekday written without its comma.
    if first.chars().all(char::is_alphabetic) && month_number(first).is_none() {
        first = words.next()?;
    }
    let (day, month) = if let Some(month) = month_number(first) {
        // `Sep 14 2026`, which a few programs write in the American order.
        let day: u32 = words.next()?.trim_end_matches(',').parse().ok()?;
        (day, month)
    } else {
        let day: u32 = first.trim_end_matches('.').parse().ok()?;
        (day, month_number(words.next()?)?)
    };
    let year: i64 = words.next()?.trim_end_matches(',').parse().ok()?;
    // RFC 5322's rule for the obsolete two- and three-digit years.
    let year = match year {
        0..=49 => 2000 + year,
        50..=999 => 1900 + year,
        _ => year,
    };
    if !(1900..=2200).contains(&year) {
        return None;
    }
    let date = days_from_civil(year, month, day)? * SECONDS_PER_DAY;
    let Some(time) = words.next() else {
        return Some(date);
    };
    let mut parts = time.split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = parts
        .next()
        .map_or(Some(0), |second| second.split('.').next()?.parse().ok())?;
    if !(0..=24).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let offset = words
        .next()
        .map_or(0, |zone| zone_offset(zone).unwrap_or(0));
    date.checked_add(hour.checked_mul(3600)?)?
        .checked_add(minute.checked_mul(60)?)?
        .checked_add(second)?
        .checked_sub(i64::from(offset))
}

/// Parses zone offset in seconds east of UTC (Z, ±HHMM, ±HH:MM, ±HH, RFC 822 and mail/news/German
/// zone names; ambiguous names resolve to mail/news usage).
pub fn zone_offset(zone: &str) -> Option<i32> {
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return named_zone_offset(zone),
    };
    let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
    let (hours, minutes): (i32, i32) = match digits.len() {
        2 => (digits.parse().ok()?, 0),
        4 => (digits[..2].parse().ok()?, digits[2..].parse().ok()?),
        _ => return None,
    };
    if hours > 18 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60))
}

fn named_zone_offset(zone: &str) -> Option<i32> {
    let hours = match zone.to_ascii_uppercase().as_str() {
        "GMT" | "UT" | "UTC" | "Z" | "WET" => 0,
        "BST" | "CET" | "MEZ" | "WEST" | "IST" => 1,
        "CEST" | "MESZ" | "EET" | "SAST" => 2,
        "EEST" | "MSK" => 3,
        "EST" | "CDT" => -5,
        "EDT" => -4,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" => -8,
        "JST" | "KST" => 9,
        "AEST" => 10,
        "AEDT" => 11,
        _ => return None,
    };
    Some(hours * 3600)
}

/// A month's name or abbreviation, in English or in German, as its number.
fn month_number(word: &str) -> Option<u32> {
    let word = word.trim_end_matches(['.', ',']).to_lowercase();
    let prefix: String = word.chars().take(3).collect();
    Some(match prefix.as_str() {
        "jan" | "jän" => 1,
        "feb" => 2,
        "mar" | "mär" | "mrz" => 3,
        "apr" => 4,
        "may" | "mai" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" | "okt" => 10,
        "nov" => 11,
        "dec" | "dez" => 12,
        _ => return None,
    })
}

fn decimal(bytes: &[u8], at: usize, width: usize) -> Option<u32> {
    bytes
        .get(at..at + width)?
        .iter()
        .try_fold(0u32, |value, byte| {
            byte.is_ascii_digit()
                .then(|| value * 10 + u32::from(byte - b'0'))
        })
}

#[cfg(test)]
mod tests {
    use super::{
        civil, clock, days_from_civil, days_in_month, format, unix_seconds, Civil, TimeZone,
        MONTH_ABBREVIATIONS,
    };

    /// A footage build reads times in the zone the recording's bar shows,
    /// never the recording machine's.
    #[cfg(feature = "footage")]
    #[test]
    fn a_footage_builds_machine_is_in_utc() {
        assert_eq!(TimeZone::local(), TimeZone::utc());
    }

    use std::time::{Duration, UNIX_EPOCH};

    fn synthetic_zone() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"TZif");
        bytes.push(b'1');
        bytes.extend_from_slice(&[0; 15]);
        for count in [0_u32, 0, 0, 2, 3, 0] {
            bytes.extend_from_slice(&count.to_be_bytes());
        }
        bytes.extend_from_slice(&86_400_i32.to_be_bytes());
        bytes.extend_from_slice(&172_800_i32.to_be_bytes());
        bytes.extend_from_slice(&[1, 2]);
        for (offset, dst) in [(0_i32, 0_u8), (3600, 1), (7200, 1)] {
            bytes.extend_from_slice(&offset.to_be_bytes());
            bytes.push(dst);
            bytes.push(0);
        }
        bytes
    }

    #[test]
    fn a_zone_file_is_read_as_the_offsets_it_states() {
        let zone = TimeZone::parse(&synthetic_zone()).expect("the zone file reads");
        assert_eq!(zone.offset_at(0), 0, "before the first change");
        assert_eq!(zone.offset_at(86_399), 0);
        assert_eq!(zone.offset_at(86_400), 3600, "exactly at a change");
        assert_eq!(zone.offset_at(172_800), 7200);
        assert_eq!(
            zone.offset_at(10_000_000_000),
            7200,
            "and past the table, the last offset it does state"
        );
    }

    #[test]
    fn a_file_that_is_not_a_zone_is_refused_rather_than_guessed_at() {
        assert_eq!(TimeZone::parse(b""), None);
        assert_eq!(
            TimeZone::parse(b"not a zone file at all, but long enough to read"),
            None
        );
        let mut truncated = synthetic_zone();
        truncated.truncate(50);
        assert_eq!(TimeZone::parse(&truncated), None);
        assert_eq!(TimeZone::utc().offset_at(1_700_000_000), 0);
    }

    #[test]
    fn the_local_zone_uses_the_file_and_falls_back_when_it_cannot_be_read() {
        let bytes = synthetic_zone();
        let zone = TimeZone::from_local_bytes(Some(&bytes));
        assert_eq!(
            zone.offset_at(86_400),
            3600,
            "the file was read, not replaced with UTC"
        );
        assert_eq!(TimeZone::from_local_bytes(None), TimeZone::utc());
        assert_eq!(
            TimeZone::from_local_bytes(Some(b"broken zone")),
            TimeZone::utc()
        );
    }

    #[test]
    fn an_instant_breaks_into_the_date_it_was() {
        assert_eq!(
            civil(0, 0),
            Civil {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0
            }
        );
        assert_eq!(
            civil(1_755_338_400, 0),
            Civil {
                year: 2025,
                month: 8,
                day: 16,
                hour: 10,
                minute: 0
            }
        );
        // The last day of a leap year, and the first of the next.
        assert_eq!(civil(1_735_689_599, 0).month, 12);
        assert_eq!(civil(1_735_689_599, 0).day, 31);
        assert_eq!(civil(1_735_689_600, 0).year, 2025);
        assert_eq!(civil(1_735_689_600, 0).month, 1);
        // 2000 was a leap year and 1900 was not, which is the rule that
        // catches a naive calendar out.
        assert_eq!(civil(951_782_400, 0).day, 29, "2000-02-29 exists");
        assert_eq!(civil(951_782_400, 0).month, 2);
    }

    #[test]
    fn an_offset_moves_the_date_as_well_as_the_hour() {
        let moment = civil(1_755_302_340, 7200);
        assert_eq!(moment.hour, 1);
        assert_eq!(moment.minute, 59);
        let earlier = civil(1_755_302_400, -18_000);
        assert_eq!(earlier.hour, 19);
        assert_eq!(earlier.day, 15);
    }

    #[test]
    fn a_moment_before_the_epoch_is_still_a_date() {
        let moment = civil(-1, 0);
        assert_eq!(moment.year, 1969);
        assert_eq!(moment.month, 12);
        assert_eq!(moment.day, 31);
        assert_eq!(moment.hour, 23);
        assert_eq!(moment.minute, 59);
    }

    #[test]
    fn a_timestamp_is_written_the_same_width_every_time() {
        let zone = TimeZone::utc();
        assert_eq!(format(0, &zone), "1970-01-01 00:00");
        assert_eq!(format(1_755_338_400, &zone), "2025-08-16 10:00");
        assert_eq!(
            format(1_755_338_400, &zone).len(),
            format(0, &zone).len(),
            "so a column of them lines up"
        );
    }

    #[test]
    fn a_date_becomes_the_day_it_is_and_back() {
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(days_from_civil(2000, 2, 29), Some(951_782_400 / 86_400));
        assert_eq!(days_from_civil(1969, 12, 31), Some(-1));
        // Every day of four centuries comes back as the date it was, which
        // is the whole of the leap-year rule in both directions.
        let first = days_from_civil(1900, 1, 1).expect("a date");
        for day in first..first + 146_097 {
            let date = civil(day * 86_400, 0);
            assert_eq!(
                days_from_civil(date.year, date.month, date.day),
                Some(day),
                "{date:?}"
            );
        }
    }

    #[test]
    fn a_date_that_does_not_exist_is_no_day_at_all() {
        assert_eq!(days_from_civil(2026, 2, 29), None, "a common year");
        assert_eq!(days_from_civil(1900, 2, 29), None, "a century");
        assert!(days_from_civil(2000, 2, 29).is_some(), "a fourth century");
        assert_eq!(days_from_civil(2026, 4, 31), None);
        assert_eq!(days_from_civil(2026, 13, 1), None);
        assert_eq!(days_from_civil(2026, 0, 1), None);
        assert_eq!(days_from_civil(2026, 1, 0), None);
        assert_eq!(days_from_civil(i64::MAX, 1, 1), None, "no overflow");
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2024, 13), 0);
    }

    #[test]
    fn a_month_and_a_clock_read_the_way_a_list_writes_them() {
        assert_eq!(MONTH_ABBREVIATIONS[0], "Jan");
        assert_eq!(MONTH_ABBREVIATIONS[11], "Dec");
        assert_eq!(clock(1_755_338_400, &TimeZone::utc()), "10:00");
        assert_eq!(clock(-60, &TimeZone::utc()), "23:59");
    }

    #[test]
    fn a_weekday_is_the_one_the_offset_puts_the_instant_on() {
        use super::{weekday, WEEKDAY_ABBREVIATIONS};
        let name = |unix: i64, offset: i32| WEEKDAY_ABBREVIATIONS[weekday(unix, offset)];
        assert_eq!(name(0, 0), "Thu", "1970-01-01");
        assert_eq!(name(-1, 0), "Wed", "and the second before it");
        // `2025-08-16` was a Saturday.
        assert_eq!(name(1_755_338_400, 0), "Sat");
        // One minute before midnight UTC is already the next day two hours
        // east, and still the day before five hours west.
        assert_eq!(name(1_755_302_340, 7200), "Sat");
        assert_eq!(name(1_755_302_340, -18_000), "Fri");
        let fixed = super::TimeZone::fixed(7200);
        assert_eq!(fixed.offset_at(1_755_302_340), 7200);
        assert_eq!(super::clock(1_755_302_340, &fixed), "01:59");
    }

    #[test]
    fn a_system_time_becomes_the_seconds_it_stands_at() {
        assert_eq!(unix_seconds(UNIX_EPOCH), 0);
        assert_eq!(unix_seconds(UNIX_EPOCH + Duration::from_secs(90)), 90);
        assert_eq!(
            unix_seconds(UNIX_EPOCH - Duration::from_secs(90)),
            -90,
            "a file older than the epoch has a time too"
        );
    }
}

#[cfg(test)]
mod wall_clock_tests {
    use super::{
        civil, format, format_day, parse_civil, unix_from_civil, write_civil, Civil, TimeZone,
    };

    #[test]
    fn a_stated_zone_is_the_zone_its_offsets_say() {
        let stated = TimeZone::stated(0, vec![(172_800, 7200), (86_400, 3600)]);
        assert_eq!(stated.offset_at(86_399), 0);
        assert_eq!(
            stated.offset_at(86_400),
            3600,
            "whatever order they came in"
        );
        assert_eq!(stated.offset_at(172_800), 7200);
        assert_eq!(TimeZone::fixed(3600).offset_at(-1), 3600);
    }

    #[test]
    fn a_wall_clock_moment_becomes_the_instant_it_stands_at() {
        let utc = TimeZone::utc();
        let moment = Civil {
            year: 2026,
            month: 7,
            day: 9,
            hour: 5,
            minute: 0,
        };
        let instant = unix_from_civil(moment, &utc).expect("a real day");
        assert_eq!(civil(instant, 0), moment, "and back again");

        // Two hours ahead is two hours earlier as an instant.
        let ahead = TimeZone::fixed(7200);
        let there = unix_from_civil(moment, &ahead).expect("a real day");
        assert_eq!(there, instant - 7200);
        assert_eq!(format(there, &ahead), "2026-07-09 05:00");
        assert_eq!(
            unix_from_civil(
                Civil {
                    day: 31,
                    month: 4,
                    ..moment
                },
                &utc
            ),
            None,
            "the thirty-first of April stands at no instant"
        );
    }

    #[test]
    fn a_wall_clock_moment_after_a_change_takes_the_offset_of_after() {
        let zone = TimeZone::stated(0, vec![(86_400, 3600), (172_800, 7200)]);
        let moment = Civil {
            year: 1970,
            month: 1,
            day: 4,
            hour: 5,
            minute: 0,
        };
        let instant = unix_from_civil(moment, &zone).expect("a real day");
        assert_eq!(zone.offset_at(instant), 7200);
        assert_eq!(format(instant, &zone), "1970-01-04 05:00");
    }

    #[test]
    fn a_typed_date_is_read_back_exactly_as_it_was_written() {
        let moment = Civil {
            year: 2026,
            month: 8,
            day: 18,
            hour: 21,
            minute: 6,
        };
        assert_eq!(write_civil(moment), "2026-08-18 21:06");
        assert_eq!(parse_civil("2026-08-18 21:06"), Some(moment));
        assert_eq!(parse_civil("  2026-08-18   21:06 "), Some(moment));
        assert_eq!(
            parse_civil("2026-08-18 21:06:44"),
            Some(moment),
            "a pasted timestamp keeps its date rather than being refused"
        );
        assert_eq!(
            parse_civil("2026-08-18"),
            Some(Civil {
                hour: 0,
                minute: 0,
                ..moment
            }),
            "a day on its own is that day from its beginning"
        );
    }

    #[test]
    fn a_date_that_is_not_a_date_is_refused_rather_than_rolled_over() {
        for text in [
            "",
            "today",
            "2026-02-30",
            "2026-13-01",
            "2026-00-10",
            "2026-08-00",
            "2026-8",
            "2026-08-18-01",
            "2026-08-18 24:00",
            "2026-08-18 12:60",
            "2026-08-18 12",
            "2026-08-18 12:00:99",
            "-2026-08-18",
            "20x6-08-18",
            "12026-08-18",
        ] {
            assert_eq!(parse_civil(text), None, "{text:?} was read as a date");
        }
        assert!(
            parse_civil("2028-02-29").is_some(),
            "but a leap day really is one"
        );
    }

    #[test]
    fn a_day_on_its_own_is_written_without_a_clock() {
        let utc = TimeZone::utc();
        assert_eq!(format_day(1_755_338_400, &utc), "2025-08-16");
        assert_eq!(format(1_755_338_400, &utc), "2025-08-16 10:00");
    }
}

#[cfg(test)]
mod rfc3339_tests {
    use super::{parse_rfc3339, Timestamp};

    fn at(seconds: i64, nanos: u32) -> Option<Timestamp> {
        Some(Timestamp { seconds, nanos })
    }

    #[test]
    fn a_timestamp_is_read_as_the_instant_it_names() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), at(0, 0));
        assert_eq!(parse_rfc3339("2026-09-18T13:17:49Z"), at(1_789_737_469, 0));
        assert_eq!(parse_rfc3339("2000-02-29T12:00:00Z"), at(951_825_600, 0));
        assert_eq!(parse_rfc3339("1969-12-31T23:59:59Z"), at(-1, 0));
        assert_eq!(
            parse_rfc3339(" 2026-09-18T13:17:49Z\n"),
            at(1_789_737_469, 0)
        );
        assert_eq!(
            parse_rfc3339("2026-09-18T23:59:60Z"),
            parse_rfc3339("2026-09-18T23:59:59Z"),
            "a leap second is the last instant of its minute"
        );
    }

    #[test]
    fn one_moment_is_one_instant_however_it_is_written() {
        let moment = parse_rfc3339("2026-09-18T13:17:49Z");
        assert_eq!(parse_rfc3339("2026-09-18T15:17:49+02:00"), moment);
        assert_eq!(parse_rfc3339("2026-09-18T08:17:49-05:00"), moment);
        assert_eq!(parse_rfc3339("2026-09-18t13:17:49z"), moment);
        assert_eq!(parse_rfc3339("2026-09-18 13:17:49Z"), moment);
        assert_eq!(parse_rfc3339("2026-09-18T13:17:49.000Z"), moment);
        assert_eq!(
            parse_rfc3339("2026-09-19T00:47:49+11:30"),
            moment,
            "an offset can move the date too"
        );
    }

    #[test]
    fn a_later_instant_is_later_down_to_the_fraction() {
        let earlier = parse_rfc3339("2026-09-18T13:17:49.25Z").unwrap();
        let later = parse_rfc3339("2026-09-18T13:17:49.2500000019Z").unwrap();
        assert_eq!(earlier.nanos, 250_000_000);
        assert_eq!(later.nanos, 250_000_001, "finer digits are read past");
        assert!(later > earlier);
        assert!(parse_rfc3339("2026-09-18T13:22:54Z").unwrap() > later);
        // Compared as instants: as text this one sorts first.
        assert!(
            parse_rfc3339("2026-09-18T09:00:00-05:00").unwrap()
                > parse_rfc3339("2026-09-18T13:22:54Z").unwrap()
        );
    }

    #[test]
    fn what_is_not_an_rfc_3339_timestamp_is_no_instant_rather_than_a_guess() {
        for text in [
            "",
            "yesterday",
            "2026-09-18",
            "2026-09-18T13:17:49",
            "2026-09-18T13:17:49+0200",
            "2026-09-18T13:17:49+02",
            "2026-09-18T13:17:49.Z",
            "2026-09-18T13:17:49Zjunk",
            "2026-09-18T13:17Z",
            "2026/09/18T13:17:49Z",
            "2026-13-18T13:17:49Z",
            "2026-00-18T13:17:49Z",
            "2026-09-00T13:17:49Z",
            "2026-02-29T13:17:49Z",
            "1900-02-29T13:17:49Z",
            "2026-09-31T13:17:49Z",
            "2026-09-18T24:00:00Z",
            "2026-09-18T13:60:00Z",
            "2026-09-18T13:17:61Z",
            "2026-09-18T13:17:49+24:00",
            "2026-09-18T13:17:49+02:60",
            "２０２６-09-18T13:17:49Z",
        ] {
            assert_eq!(parse_rfc3339(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_kept_timestamp_is_its_seconds_and_nanos_and_nothing_else() {
        let kept = Timestamp {
            seconds: 1_789_737_469,
            nanos: 5,
        };
        let written = serde_json::to_string(&kept).unwrap();
        assert_eq!(written, r#"{"seconds":1789737469,"nanos":5}"#);
        assert_eq!(serde_json::from_str::<Timestamp>(&written).unwrap(), kept);
        assert!(
            serde_json::from_str::<Timestamp>(r#"{"seconds":1,"nanos":0,"zone":"Z"}"#).is_err(),
            "a field this does not know is refused, not read past"
        );
    }
}

#[cfg(test)]
mod rfc5322_tests {
    use super::{parse_rfc5322, weekday, zone_offset, WEEKDAY_ABBREVIATIONS, WEEKDAY_NAMES};

    /// `2026-09-14 07:30:00 UTC`, a Monday.
    const MONDAY_MORNING: i64 = 1_789_371_000;
    /// `2026-09-19 15:30:00 UTC`, a Saturday.
    const SATURDAY_AFTERNOON: i64 = 1_789_831_800;

    #[test]
    fn an_ordinary_date_is_read_with_its_offset() {
        for text in [
            "Mon, 14 Sep 2026 09:30:00 +0200",
            "14 Sep 2026 07:30:00 +0000",
            "Mon, 14 Sep 2026 03:30:00 -0400 (EDT)",
            "  Mon, 14 Sep 2026 07:30:00 GMT  ",
        ] {
            assert_eq!(parse_rfc5322(text), Some(MONDAY_MORNING), "{text}");
        }
    }

    #[test]
    fn every_dialect_mail_and_feeds_write_is_read() {
        for text in [
            "Sat, 19 Sep 2026 15:30:00 GMT",
            "Sat, 19 Sep 2026 17:30:00 +0200",
            "Sat, 19 Sep 2026 17:30:00 +02:00",
            "Sat, 19 Sep 2026 17:30:00 +02",
            "Sat, 19 Sep 2026 17:30:00 CEST",
            "Sat, 19 Sep 2026 17:30:00 MESZ",
            "Sat, 19 Sep 2026 11:30:00 EDT",
            "Sat, 19 Sep 2026 08:30:00 PDT",
            "Sat,19 Sep 2026 15:30:00 Z",
            "Sat, 19 Sep 26 15:30:00 GMT",
            "Sat, 19 Sep 2026 15:30 GMT",
            "Sat, 19 Sep 2026 15:30:00.250 GMT",
            "Sat 19 Sep 2026 15:30:00 UT",
            "Saturday 19 Sep 2026 15:30:00 UT",
            "Sa, 19 Sep 2026 15:30:00 +0000",
            "Sat, 19 September 2026 15:30:00 +0000",
            "Sat, 19. Sep. 2026 15:30:00 +0000",
            "Sep 19 2026 15:30:00 GMT",
            "Sep 19, 2026, 15:30:00 GMT",
            "Sat, 19 Sep 2026 15:30:00",
        ] {
            assert_eq!(parse_rfc5322(text), Some(SATURDAY_AFTERNOON), "{text}");
        }
    }

    #[test]
    fn a_month_or_a_weekday_written_in_german_is_read() {
        assert_eq!(
            parse_rfc5322("Mo, 19 Okt 2026 10:00:00 +0000"),
            Some(SATURDAY_AFTERNOON + 30 * 86_400 - 5 * 3600 - 1800)
        );
        assert_eq!(
            parse_rfc5322("19 Mär 2026 10:00:00 +0100"),
            parse_rfc5322("19 Mar 2026 09:00:00 GMT")
        );
        assert_eq!(
            parse_rfc5322("Di, 1 Dez 2026 00:00:00 +0000"),
            parse_rfc5322("1 Dec 2026 00:00:00 +0000")
        );
    }

    #[test]
    fn an_obsolete_year_is_read_by_the_rule_for_it() {
        assert_eq!(
            parse_rfc5322("14 Sep 26 07:30 GMT"),
            Some(MONDAY_MORNING),
            "a two-digit year below fifty is this century"
        );
        assert_eq!(
            parse_rfc5322("14 Sep 99 07:30 GMT"),
            parse_rfc5322("14 Sep 1999 07:30 GMT"),
            "and from fifty, the last"
        );
        assert_eq!(
            parse_rfc5322("14 Sep 126 07:30 GMT"),
            Some(MONDAY_MORNING),
            "a three-digit year counts from 1900"
        );
    }

    #[test]
    fn a_date_without_a_time_is_midnight_in_utc() {
        assert_eq!(
            parse_rfc5322("Sat, 19 Sep 2026"),
            Some(SATURDAY_AFTERNOON - 15 * 3600 - 1800)
        );
    }

    #[test]
    fn a_zone_this_does_not_know_is_read_as_utc() {
        assert_eq!(
            parse_rfc5322("Sat, 19 Sep 2026 15:30:00 XYZ"),
            Some(SATURDAY_AFTERNOON)
        );
    }

    #[test]
    fn signed_or_extreme_clock_components_are_refused_before_arithmetic() {
        for time in [
            "-1:00:00",
            "00:-1:00",
            "00:00:-1",
            "-9223372036854775808:00:00",
            "00:-9223372036854775808:00",
            "00:00:-9223372036854775808",
            "9223372036854775807:00:00",
            "00:9223372036854775807:00",
            "00:00:9223372036854775807",
        ] {
            let text = format!("14 Sep 2026 {time} +0000");
            assert_eq!(parse_rfc5322(&text), None, "{text}");
        }
        let midnight = parse_rfc5322("14 Sep 2026 00:00:00 +0000").unwrap();
        assert_eq!(
            parse_rfc5322("14 Sep 2026 24:00:00 +0000"),
            Some(midnight + 86_400)
        );
        assert_eq!(
            parse_rfc5322("14 Sep 2026 23:59:60 +0000"),
            Some(midnight + 86_400)
        );
        assert_eq!(
            parse_rfc5322("14 Sep 2026 24:59:60 +0000"),
            Some(midnight + 90_000)
        );
    }

    #[test]
    fn a_date_that_does_not_exist_is_nothing() {
        for text in [
            "",
            "   ",
            "(only a comment)",
            "yesterday",
            "12:30",
            "Sat, 99 Sep 2026 15:30:00 GMT",
            "31 Feb 2026 10:00:00 +0000",
            "14 Sep 2026 25:00:00 +0000",
            "14 Sep 2026 10:60:00 +0000",
            "14 Sep 2026 10:00:61 +0000",
            "14 Sep 1850 10:00:00 +0000",
            "14 Sep 2300 10:00:00 +0000",
            "14 Smarch 2026 10:00:00 +0000",
        ] {
            assert_eq!(parse_rfc5322(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_zone_is_read_however_it_is_written() {
        assert_eq!(zone_offset("Z"), Some(0));
        assert_eq!(zone_offset("z"), Some(0));
        assert_eq!(zone_offset("+0200"), Some(7200));
        assert_eq!(zone_offset("+02:00"), Some(7200));
        assert_eq!(zone_offset("-05"), Some(-18_000));
        assert_eq!(zone_offset("+0530"), Some(19_800));
        assert_eq!(zone_offset("cest"), Some(7200));
        assert_eq!(zone_offset("AEDT"), Some(39_600));
        assert_eq!(zone_offset("PST"), Some(-28_800));
        for nonsense in [
            "", "+", "+2", "+020", "+02000", "+1900", "+0260", "XYZ", "0200",
        ] {
            assert_eq!(zone_offset(nonsense), None, "{nonsense:?}");
        }
    }

    #[test]
    fn a_weekday_written_out_is_the_one_its_abbreviation_names() {
        assert_eq!(WEEKDAY_ABBREVIATIONS[weekday(MONDAY_MORNING, 0)], "Mon");
        assert_eq!(WEEKDAY_NAMES[weekday(MONDAY_MORNING, 0)], "Monday");
        assert_eq!(WEEKDAY_NAMES[weekday(SATURDAY_AFTERNOON, 0)], "Saturday");
        for (name, abbreviation) in WEEKDAY_NAMES.iter().zip(WEEKDAY_ABBREVIATIONS) {
            assert!(name.starts_with(abbreviation), "{name} {abbreviation}");
        }
    }
}
