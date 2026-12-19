//! Round-trip invariant: formatted face durations are always valid inputs to the parser.
//! All arithmetic stays in integer `u64` milliseconds to avoid floating-point rounding drift on
//! hundredth-second laps.

use seeddesk_app_services::localtime::{civil, TimeZone};
use seeddesk_app_services::regional;
use seeddesk_app_widgets::date_picker::{Kind, Time, Value, Writing};

pub type Millis = u64;

pub const SECOND: Millis = 1_000;
pub const MINUTE: Millis = 60 * SECOND;
pub const HOUR: Millis = 60 * MINUTE;

/// The longest countdown this app will take. A whole day is already far past
/// what anybody stands a kitchen timer up for, and it is the point past which
/// a countdown wants a calendar rather than a stopwatch.
pub const LONGEST_COUNTDOWN: Millis = 24 * HOUR;

const HUNDREDTH: Millis = 10;

/// Formats whole seconds (`MM:SS` or `H:MM:SS`), intentionally omitting hundredths to avoid flicker
/// (kept only in laps).
/// Minutes are always zero-padded to 2 digits so the display does not shift horizontally at 10
/// minutes.
#[must_use]
pub fn clock(millis: Millis) -> String {
    let seconds = millis / SECOND;
    let (hours, minutes, seconds) = (seconds / 3_600, (seconds / 60) % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Formats a duration for the editable input field, preserving sub-second decimals so e.g. `0.5s`
/// does not round to a refused `00:00`.
/// Always uses ASCII digits and `.` regardless of locale so [`parse_duration`] can read it back.
#[must_use]
pub fn editable_duration(millis: Millis) -> String {
    let face = clock(millis);
    let rest = millis % SECOND;
    if rest == 0 {
        return face;
    }
    let digits = format!("{rest:03}");
    format!("{face}.{}", digits.trim_end_matches('0'))
}

#[must_use]
pub fn hundredths(millis: Millis) -> String {
    format!("{:02}", (millis % SECOND) / HUNDREDTH)
}

/// Formats a duration as prose (e.g. "5 minutes") rather than `MM:SS`,
/// so warning rows are not misread as a time of day.
#[must_use]
pub fn phrase(millis: Millis) -> String {
    crate::locale::render(&phrase_message(millis))
}
pub fn phrase_message(millis: Millis) -> regional::OwnedMessage {
    let seconds = millis / SECOND;
    let (hours, minutes, seconds) = (seconds / 3_600, (seconds / 60) % 60, seconds % 60);
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(crate::locale::owned("duration.hour", &[], Some(hours)));
    }
    if minutes > 0 {
        parts.push(crate::locale::owned("duration.minute", &[], Some(minutes)));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(crate::locale::owned("duration.second", &[], Some(seconds)));
    }
    match parts.len() {
        1 => parts.remove(0),
        2 => crate::locale::owned("{first} and {last}", &[], None)
            .with_message_argument("first", parts.remove(0))
            .with_message_argument("last", parts.remove(0)),
        _ => crate::locale::owned("{first}, {middle} and {last}", &[], None)
            .with_message_argument("first", parts.remove(0))
            .with_message_argument("middle", parts.remove(0))
            .with_message_argument("last", parts.remove(0)),
    }
}

#[must_use]
pub fn time_of_day(moment: crate::model::Moment, zone: &TimeZone) -> String {
    let seconds = i64::try_from(moment / SECOND).unwrap_or(i64::MAX);
    let civil = civil(seconds, zone.offset_at(seconds));
    regional::time(civil)
}

pub const LENGTH: Kind = Kind::Length {
    longest: (LONGEST_COUNTDOWN / SECOND) as u32,
    seconds: true,
};

/// `Writing` adapter bridging the countdown text field and picker:
/// parses via [`parse_duration`] and formats picker values using face/length notation so they stay
/// retypable.
pub struct Countdown;

impl Writing for Countdown {
    fn read(&self, text: &str, now: Value) -> Option<Value> {
        parse_duration(text).map(|millis| Value {
            time: Time::from_seconds(millis / SECOND),
            ..now
        })
    }

    fn write(&self, value: Value) -> String {
        clock(value.time.total_seconds() * SECOND)
    }
}

pub const DURATION_HINT: &str = "5m · 90s · 1:30 · 25 on its own means minutes";

pub const DURATION_REFUSED: &str = "That is not a length of time. Try 5m, 90s, or 1:30.";

pub const DURATION_TOO_LONG: &str = "A countdown here runs for at most a day.";

/// Parses clock (`1:30`), unit (`5m`, `1.5m`), or plain-number (minutes) durations within
/// `1..=LONGEST_COUNTDOWN` ms.
/// Returns `None` for empty, invalid, or out-of-range inputs; [`refusal_key`] distinguishes those
/// cases for UI feedback.
#[must_use]
pub fn parse_duration(input: &str) -> Option<Millis> {
    let millis = read(input)?;
    (millis > 0 && millis <= LONGEST_COUNTDOWN).then_some(millis)
}

/// Returns the validation error message for an invalid duration,
/// or `None` when empty so an unpopulated field shows no error while typing starts.
#[must_use]
#[cfg(test)]
pub fn refusal(input: &str) -> Option<&'static str> {
    refusal_key(input).map(crate::locale::text)
}

pub fn refusal_key(input: &str) -> Option<&'static str> {
    if input.trim().is_empty() {
        return None;
    }
    match read(input) {
        None => Some(DURATION_REFUSED),
        Some(0) => Some(DURATION_REFUSED),
        Some(millis) if millis > LONGEST_COUNTDOWN => Some(DURATION_TOO_LONG),
        Some(_) => None,
    }
}

fn read(input: &str) -> Option<Millis> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    if text.contains(':') {
        return clock_form(text);
    }
    if let Some(millis) = unit_form(text) {
        return Some(millis);
    }
    // A plain number is minutes, which is the whole reason this line is last:
    // every shape that says what it means has already been tried.
    scaled(thousandths(text)?, MINUTE)
}

/// `1:30`, `0:45`, `1:02:03`, and `2:04:05.5`.
fn clock_form(text: &str) -> Option<Millis> {
    let parts: Vec<&str> = text.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut total: Millis = 0;
    for (index, part) in parts.iter().enumerate() {
        let part = part.trim();
        let unit = match parts.len() - index {
            3 => HOUR,
            2 => MINUTE,
            _ => SECOND,
        };
        let value = thousandths(part)?;
        // Every part but the leading one is a part of the one to its left, so
        // `1:75` is a typo rather than a minute and a quarter. Refusing it is
        // what makes the refusal message worth reading.
        if index > 0 && value >= 60_000 {
            return None;
        }
        total = total.checked_add(scaled(value, unit)?)?;
    }
    Some(total)
}

/// `5m`, `90s`, `1h30m`, `2m 30s`, `1.5 minutes`.
fn unit_form(text: &str) -> Option<Millis> {
    let mut total: Millis = 0;
    let mut rest = text;
    let mut read_anything = false;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let digits = rest
            .find(|character: char| !character.is_ascii_digit() && character != '.')
            .unwrap_or(rest.len());
        if digits == 0 {
            return None;
        }
        let value = &rest[..digits];
        rest = rest[digits..].trim_start();
        let letters = rest
            .find(|character: char| !character.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let unit = unit_of(&rest[..letters])?;
        rest = &rest[letters..];
        total = total.checked_add(exact_unit(value, unit)?)?;
        read_anything = true;
    }
    read_anything.then_some(total)
}

/// Convert an explicit decimal unit only when every component is an exact
/// number of milliseconds. Cancel the denominator before multiplication.
fn exact_unit(text: &str, unit: Millis) -> Option<Millis> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole: Millis = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let whole = whole.checked_mul(unit)?;
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        return Some(whole);
    }

    // After trailing zeros are removed, a longer decimal cannot cancel all
    // its denominator's twos and fives against this unit. This derives the
    // precision bound from the unit instead of constructing an enormous 10^k.
    let twos = unit.trailing_zeros();
    let (mut factor, mut fives) = (unit, 0);
    while factor.is_multiple_of(5) {
        factor /= 5;
        fives += 1;
    }
    let places = u32::try_from(fraction.len()).ok()?;
    if places > twos.max(fives) {
        return None;
    }
    let denominator = 10_u64.checked_pow(places)?;
    let (mut common, mut rest) = (denominator, unit);
    while rest != 0 {
        (common, rest) = (rest, common % rest);
    }
    let denominator = denominator / common;
    let numerator: Millis = fraction.parse().ok()?;
    if !numerator.is_multiple_of(denominator) {
        return None;
    }
    whole.checked_add((numerator / denominator).checked_mul(unit / common)?)
}

fn unit_of(word: &str) -> Option<Millis> {
    match word.to_ascii_lowercase().as_str() {
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(HOUR),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(MINUTE),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(SECOND),
        _ => None,
    }
}

/// One decimal number as thousandths of itself for clock and plain-number
/// forms. Explicit units use their own exact millisecond conversion above.
fn thousandths(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (text, ""),
    };
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if !whole.chars().all(|c| c.is_ascii_digit()) || !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if fraction.len() > 3 {
        return None;
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut scaled_fraction: u64 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().ok()?
    };
    for _ in fraction.len()..3 {
        scaled_fraction = scaled_fraction.checked_mul(10)?;
    }
    whole.checked_mul(1_000)?.checked_add(scaled_fraction)
}

fn scaled(thousandths_of_unit: u64, unit: Millis) -> Option<Millis> {
    Some(thousandths_of_unit.checked_mul(unit)? / 1_000)
}

#[cfg(test)]
mod tests {
    use super::{
        clock, editable_duration, hundredths, parse_duration, phrase, refusal, DURATION_REFUSED,
        DURATION_TOO_LONG, HOUR, LONGEST_COUNTDOWN, MINUTE, SECOND,
    };

    #[test]
    fn the_length_line_keeps_every_millisecond_the_face_leaves_out() {
        for (millis, written) in [
            (1, "00:00.001"),
            (10, "00:00.01"),
            (100, "00:00.1"),
            (500, "00:00.5"),
            (999, "00:00.999"),
            (SECOND, "00:01"),
            (30 * SECOND + 500, "00:30.5"),
            (HOUR - 1, "59:59.999"),
            (HOUR, "1:00:00"),
            (HOUR + 250, "1:00:00.25"),
            (LONGEST_COUNTDOWN - 1, "23:59:59.999"),
            (LONGEST_COUNTDOWN, "24:00:00"),
        ] {
            assert_eq!(editable_duration(millis), written, "{millis}");
            assert_eq!(
                parse_duration(written),
                Some(millis),
                "{written} reads back exactly"
            );
            assert_eq!(
                clock(millis),
                written.split('.').next().unwrap(),
                "the face itself still shows whole seconds"
            );
        }
    }

    #[test]
    fn the_face_keeps_the_same_width_as_the_clock_runs() {
        assert_eq!(clock(0), "00:00");
        assert_eq!(clock(9 * SECOND + 990), "00:09", "whole seconds only");
        assert_eq!(clock(9 * MINUTE + 59 * SECOND), "09:59");
        assert_eq!(clock(10 * MINUTE), "10:00");
        assert_eq!(
            clock(59 * MINUTE + 59 * SECOND).len(),
            clock(0).len(),
            "the digits never shuffle sideways below an hour"
        );
    }

    #[test]
    fn an_hour_takes_its_place_in_front_only_once_there_is_one() {
        assert_eq!(clock(HOUR - 1), "59:59");
        assert_eq!(clock(HOUR), "1:00:00");
        assert_eq!(clock(2 * HOUR + 3 * MINUTE + 4 * SECOND), "2:03:04");
    }

    #[test]
    fn hundredths_are_what_the_second_is_part_way_through() {
        assert_eq!(hundredths(0), "00");
        assert_eq!(hundredths(9), "00", "a millisecond is not a hundredth yet");
        assert_eq!(hundredths(70), "07");
        assert_eq!(hundredths(999), "99");
        assert_eq!(hundredths(SECOND), "00");
    }

    #[test]
    fn a_clock_reads_as_a_clock_and_a_phrase_reads_as_prose() {
        assert_eq!(phrase(SECOND), "1 second");
        assert_eq!(phrase(90 * SECOND), "1 minute and 30 seconds");
        assert_eq!(phrase(5 * MINUTE), "5 minutes");
        assert_eq!(
            phrase(HOUR + MINUTE + SECOND),
            "1 hour, 1 minute and 1 second"
        );
        assert_eq!(phrase(0), "0 seconds");
    }

    #[test]
    fn a_clock_is_read_back_out_of_the_digits_in_front_of_somebody() {
        assert_eq!(parse_duration("1:30"), Some(90 * SECOND));
        assert_eq!(parse_duration("0:45"), Some(45 * SECOND));
        assert_eq!(parse_duration("05:00"), Some(5 * MINUTE));
        assert_eq!(
            parse_duration("1:02:03"),
            Some(HOUR + 2 * MINUTE + 3 * SECOND)
        );
        assert_eq!(parse_duration("0:00:30"), Some(30 * SECOND));
        assert_eq!(parse_duration("0:30.5"), Some(30 * SECOND + 500));
    }

    #[test]
    fn a_part_that_overflows_the_one_beside_it_is_a_typo_rather_than_a_length() {
        assert_eq!(parse_duration("1:75"), None);
        assert_eq!(parse_duration("1:00:99"), None);
        assert_eq!(parse_duration("1:2:3:4"), None);
        assert_eq!(parse_duration("::"), None);
        assert_eq!(
            parse_duration("90:00"),
            Some(90 * MINUTE),
            "but the leading part may be as large as it likes"
        );
    }

    #[test]
    fn units_are_understood_however_much_of_them_was_typed() {
        assert_eq!(parse_duration("5m"), Some(5 * MINUTE));
        assert_eq!(parse_duration("5 min"), Some(5 * MINUTE));
        assert_eq!(parse_duration("5 minutes"), Some(5 * MINUTE));
        assert_eq!(parse_duration("90s"), Some(90 * SECOND));
        assert_eq!(parse_duration("1h"), Some(HOUR));
        assert_eq!(parse_duration("1 HOUR"), Some(HOUR));
        assert_eq!(parse_duration("2m30s"), Some(2 * MINUTE + 30 * SECOND));
        assert_eq!(parse_duration("1h 20m"), Some(HOUR + 20 * MINUTE));
        assert_eq!(parse_duration("1.5m"), Some(90 * SECOND));
        assert_eq!(parse_duration("0.25h"), Some(15 * MINUTE));
    }

    #[test]
    fn a_plain_number_is_the_minutes_somebody_reaching_for_a_timer_meant() {
        assert_eq!(parse_duration("5"), Some(5 * MINUTE));
        assert_eq!(parse_duration("25"), Some(25 * MINUTE));
        assert_eq!(parse_duration(" 11 "), Some(11 * MINUTE));
        assert_eq!(parse_duration("0.5"), Some(30 * SECOND));
    }

    #[test]
    fn explicit_units_accept_only_exact_milliseconds_at_their_own_precision() {
        for (text, millis) in [
            ("0.0005h", 1_800),
            ("0.0005m", 30),
            (".0000025 HOURS", 9),
            (".00005 Minutes", 3),
            (".001s", 1),
            (".0005h .00005m .001s", 1_804),
            ("1.h", HOUR),
            (".5m", 30 * SECOND),
            ("1.000000000000000000h", HOUR),
        ] {
            assert_eq!(parse_duration(text), Some(millis), "{text}");
        }
        for text in [
            ".h",
            "1..0h",
            "1.0.0m",
            "-1h",
            "1e3h",
            "0h",
            "0.0000001h",
            "0.000001m",
            "0.0001s",
            "0.0005m 0.0001s",
        ] {
            assert_eq!(parse_duration(text), None, "{text}");
        }
        assert_eq!(refusal("24.0000025h"), Some(DURATION_TOO_LONG));
        assert_eq!(refusal("1440.00005m"), Some(DURATION_TOO_LONG));
        assert_eq!(parse_duration("0.0005"), None, "plain grammar is unchanged");
        assert_eq!(
            parse_duration("0:00.0005"),
            None,
            "clock grammar is unchanged"
        );
    }

    #[test]
    fn exact_unit_conversion_preserves_every_previously_accepted_fraction() {
        for (suffix, unit) in [("h", HOUR), ("m", MINUTE), ("s", SECOND)] {
            for fraction in 0..1_000 {
                let text = format!("1.{fraction:03}{suffix}");
                assert_eq!(
                    parse_duration(&text),
                    Some(unit + fraction * unit / 1_000),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn unit_precision_ignores_redundant_zeros_without_bounding_token_length() {
        let zeros = "0".repeat(2_000);
        assert_eq!(parse_duration(&format!("0.0005{zeros}h")), Some(1_800));
        assert_eq!(parse_duration(&format!("{zeros}1.0m")), Some(MINUTE));
        assert_eq!(parse_duration(&format!("0.{zeros}1h")), None);
        assert_eq!(parse_duration("18446744073709551615h"), None);
    }

    #[test]
    fn what_is_not_a_length_of_time_is_refused_rather_than_guessed_at() {
        for typed in ["", "   ", "soon", "5x", "m5", "-3", "1e3", "5m junk", "."] {
            assert_eq!(parse_duration(typed), None, "{typed:?}");
        }
        assert_eq!(
            parse_duration("0"),
            None,
            "a countdown of nothing is not one"
        );
        assert_eq!(parse_duration("0s"), None);
    }

    #[test]
    fn a_length_past_a_day_is_refused_in_its_own_words() {
        assert_eq!(parse_duration("25h"), None);
        assert_eq!(parse_duration("24h"), Some(LONGEST_COUNTDOWN));
        assert_eq!(refusal("25h"), Some(DURATION_TOO_LONG));
        assert_eq!(refusal("soon"), Some(DURATION_REFUSED));
        assert_eq!(refusal("0"), Some(DURATION_REFUSED));
        assert_eq!(refusal("5m"), None);
        assert_eq!(
            refusal("  "),
            None,
            "somebody who has typed nothing has not got anything wrong"
        );
    }

    #[test]
    fn everything_the_face_shows_can_be_typed_back_in() {
        for millis in [
            SECOND,
            45 * SECOND,
            90 * SECOND,
            5 * MINUTE,
            25 * MINUTE,
            HOUR,
            2 * HOUR + 3 * MINUTE + 4 * SECOND,
        ] {
            let shown = clock(millis);
            assert_eq!(parse_duration(&shown), Some(millis), "{shown}");
        }
    }
}
