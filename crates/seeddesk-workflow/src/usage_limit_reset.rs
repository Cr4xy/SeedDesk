//! When a provider says an exhausted usage limit ends.
//!
//! A provider that refuses a turn for its usage limit often says when it
//! will accept one again, in prose meant for a person: Claude writes
//! `resets 3:30am (Europe/Berlin)`, and Gemini (`agy`) writes
//! `Resets in 58m25s.` or `Resets in 1h2m16s.`. These readers turn that prose
//! into an instant, in the person's local timezone or relative to the
//! observation time, or answer `None` rather than guess.

fn local_broken_down_time(unix_ms: u64) -> Option<libc::tm> {
    seeddesk_core::clock::local_time(libc::time_t::try_from(unix_ms / 1000).ok()?)
}

/// A local instant as a person reads it beside a desktop clock:
/// `27.09.26 10:46`.
pub fn local_minute_label(unix_ms: u64) -> String {
    local_broken_down_time(unix_ms).map_or_else(
        || format!("unix {}", unix_ms / 1000),
        |tm| {
            format!(
                "{:02}.{:02}.{:02} {:02}:{:02}",
                tm.tm_mday,
                tm.tm_mon + 1,
                (tm.tm_year + 1900).rem_euclid(100),
                tm.tm_hour,
                tm.tm_min
            )
        },
    )
}

fn local_instant(mut tm: libc::tm) -> Option<u64> {
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    let seconds = seeddesk_core::clock::local_time_to_epoch(&tm)?;
    u64::try_from(seconds).ok()?.checked_mul(1000)
}

/// An undated clock >5 min before observed_unix_ms rolls to the next day; <=5 min stays past to
/// avoid a full-day wait on provider delay.
pub fn usage_limit_message_reset_unix_ms(detail: &str, observed_unix_ms: u64) -> Option<u64> {
    if let Some(duration_ms) = usage_limit_reset_duration_ms(detail) {
        return observed_unix_ms.checked_add(duration_ms);
    }
    let (hour, minute) = usage_limit_reset_clock(detail)?;
    next_local_clock(hour, minute, observed_unix_ms)
}

/// Parse a relative reset duration written after `resets in `, such as
/// `58m25s`, `1h2m16s`, `1d2h3m4s`, or `2 hours 15 minutes`, into whole
/// milliseconds (rounding any sub-millisecond fraction upward).
pub fn usage_limit_reset_duration_ms(detail: &str) -> Option<u64> {
    let lower = detail.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = "resets in ";
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find(needle) {
        let pos = offset + rel;
        let at_word_start = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let after = pos + needle.len();
        if at_word_start {
            if let Some(duration_ms) = parse_relative_duration_ms(&lower[after..]) {
                return Some(duration_ms);
            }
        }
        offset = after;
    }
    None
}

fn parse_relative_duration_ms(input: &str) -> Option<u64> {
    let bytes = input.as_bytes();
    let mut cursor = 0;
    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    let mut total_ms: u64 = 0;
    let mut components = 0usize;
    while cursor < bytes.len() {
        let start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == start {
            break;
        }
        let whole = input[start..cursor].parse::<u64>().ok()?;
        let mut frac_digits = "";
        if cursor < bytes.len() && bytes[cursor] == b'.' {
            cursor += 1;
            let frac_start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor == frac_start {
                return None;
            }
            frac_digits = &input[frac_start..cursor];
        }
        while cursor < bytes.len() && bytes[cursor] == b' ' {
            cursor += 1;
        }
        let unit_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_alphabetic() {
            cursor += 1;
        }
        if cursor == unit_start {
            return None;
        }
        let unit_ms: u64 = match &input[unit_start..cursor] {
            "d" | "day" | "days" => 86_400_000,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000,
            "s" | "sec" | "secs" | "second" | "seconds" => 1_000,
            "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => 1,
            _ => return None,
        };
        let whole_ms = whole.checked_mul(unit_ms)?;
        let frac_ms = fractional_unit_ms(frac_digits, unit_ms)?;
        total_ms = total_ms.checked_add(whole_ms)?.checked_add(frac_ms)?;
        components += 1;
        while cursor < bytes.len() && bytes[cursor] == b' ' {
            cursor += 1;
        }
        if cursor < bytes.len() && bytes[cursor] == b',' {
            let mut lookahead = cursor + 1;
            while lookahead < bytes.len() && bytes[lookahead] == b' ' {
                lookahead += 1;
            }
            if lookahead < bytes.len() && bytes[lookahead].is_ascii_digit() {
                cursor = lookahead;
                continue;
            }
            break;
        }
        if cursor < bytes.len() && !bytes[cursor].is_ascii_digit() {
            break;
        }
    }
    (components > 0 && total_ms > 0).then_some(total_ms)
}

fn fractional_unit_ms(digits: &str, unit_ms: u64) -> Option<u64> {
    if digits.is_empty() {
        return Some(0);
    }
    let mut numerator: u128 = 0;
    let mut scale: u128 = 1;
    let mut extra_nonzero = false;
    for (index, byte) in digits.bytes().enumerate() {
        let digit = u128::from(byte - b'0');
        if index < 9 {
            numerator = numerator * 10 + digit;
            scale *= 10;
        } else if digit != 0 {
            extra_nonzero = true;
        }
    }
    let scaled = numerator.checked_mul(u128::from(unit_ms))?;
    let mut ms = scaled / scale;
    if scaled % scale != 0 || extra_nonzero {
        ms = ms.checked_add(1)?;
    }
    u64::try_from(ms).ok()
}

fn next_local_clock(hour: u8, minute: u8, observed_unix_ms: u64) -> Option<u64> {
    const JUST_PAST_RESET_GRACE_MS: u64 = 5 * 60 * 1000;
    let mut local = local_broken_down_time(observed_unix_ms)?;
    local.tm_hour = i32::from(hour);
    local.tm_min = i32::from(minute);
    let reset_unix_ms = local_instant(local)?;
    if reset_unix_ms.saturating_add(JUST_PAST_RESET_GRACE_MS) < observed_unix_ms {
        local.tm_mday = local.tm_mday.saturating_add(1);
        return local_instant(local);
    }
    Some(reset_unix_ms)
}

/// Parse the clock form providers put after `resets` in an exhaustion
/// message, such as `1:50pm` or `7pm`. A dated weekly reset is left to the
/// account-usage reading, which already carries an unambiguous Unix instant.
pub fn usage_limit_reset_clock(detail: &str) -> Option<(u8, u8)> {
    let lower = detail.to_ascii_lowercase();
    let start = lower.find("resets ")?.saturating_add("resets ".len());
    let clock = lower[start..]
        .split_once(" (")
        .map_or(&lower[start..], |(clock, _)| clock)
        .trim();
    if clock.contains(',') {
        return None;
    }
    parse_clock(clock)
}

/// `1:50pm`, `7pm`, `10:46 AM`: a twelve-hour clock, as a 24-hour one.
fn parse_clock(clock: &str) -> Option<(u8, u8)> {
    let clock = clock.trim().to_ascii_lowercase();
    let (clock, afternoon) = if let Some(clock) = clock.strip_suffix("am") {
        (clock, false)
    } else {
        (clock.strip_suffix("pm")?, true)
    };
    let clock = clock.trim_end();
    let (hour, minute) = clock.split_once(':').unwrap_or((clock, "0"));
    let hour = hour.parse::<u8>().ok()?;
    let minute = minute.parse::<u8>().ok()?;
    if !(1..=12).contains(&hour) || minute > 59 {
        return None;
    }
    let hour = match (hour, afternoon) {
        (12, false) => 0,
        (12, true) => 12,
        (hour, true) => hour.saturating_add(12),
        (hour, false) => hour,
    };
    Some((hour, minute))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(year: i32, month: i32, day: i32, hour: i32, minute: i32) -> u64 {
        let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
        tm.tm_year = year - 1900;
        tm.tm_mon = month - 1;
        tm.tm_mday = day;
        tm.tm_hour = hour;
        tm.tm_min = minute;
        local_instant(tm).unwrap()
    }

    #[test]
    fn claudes_reset_clock_form_is_parsed_exactly() {
        assert_eq!(
            usage_limit_reset_clock(
                "Error: You've hit your session limit · resets 1:50pm (Europe/Berlin)"
            ),
            Some((13, 50))
        );
        assert_eq!(usage_limit_reset_clock("resets 12am"), Some((0, 0)));
        assert_eq!(usage_limit_reset_clock("resets 12pm"), Some((12, 0)));
        assert_eq!(
            usage_limit_reset_clock("resets Aug 3, 8pm (Europe/Berlin)"),
            None,
            "dated resets come from the provider's Unix account reading"
        );
    }

    #[test]
    fn a_reset_is_labelled_by_its_local_minute() {
        assert_eq!(
            local_minute_label(local(2026, 9, 27, 10, 46)),
            "27.09.26 10:46"
        );
    }

    #[test]
    fn geminis_relative_reset_duration_is_parsed_exactly() {
        let observed = 1_796_544_679_000;
        assert_eq!(
            usage_limit_message_reset_unix_ms(
                "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 58m25s.",
                observed
            ),
            Some(observed + (58 * 60 + 25) * 1_000)
        );
        assert_eq!(
            usage_limit_message_reset_unix_ms(
                "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h2m16s.",
                observed
            ),
            Some(observed + (3600 + 2 * 60 + 16) * 1_000)
        );
        assert_eq!(
            usage_limit_reset_duration_ms("Resets in 1d2h3m4s."),
            Some((86_400 + 2 * 3600 + 3 * 60 + 4) * 1_000)
        );
        assert_eq!(
            usage_limit_reset_duration_ms("Resets in 2 hours, 15 minutes."),
            Some((2 * 3600 + 15 * 60) * 1_000)
        );
        assert_eq!(
            usage_limit_reset_duration_ms("Resets in 25.5s."),
            Some(25_500)
        );
        assert_eq!(
            usage_limit_reset_duration_ms("Resets in 25.0001s."),
            Some(25_001)
        );
        assert_eq!(usage_limit_reset_duration_ms("Resets in 500ms."), Some(500));
        for rejected in [
            "Resets in 0s.",
            "Resets in 0h0m0s.",
            "Resets in a few minutes.",
            "Resets in 58m25x.",
            "Resets in 58m25.",
            "Resets in 58",
            "presets in 5m.",
            "Resets in 999999999999999999d.",
        ] {
            assert_eq!(
                usage_limit_reset_duration_ms(rejected),
                None,
                "must reject {rejected}"
            );
        }
    }
}
