//! Shared wall-clock, monotonic-interval and civil-time helpers for the Mutator.

use std::time::Instant;

pub fn now_unix_ms() -> u64 {
    seeddesk_core::clock::wall_unix_millis()
}

pub fn elapsed_milliseconds(started: Instant) -> u64 {
    u64::try_from(seeddesk_core::clock::measured_since(started).as_millis()).unwrap_or(u64::MAX)
}

pub fn local_broken_down_time(unix_ms: u64) -> Option<libc::tm> {
    let seconds = libc::time_t::try_from(unix_ms / 1000).ok()?;
    seeddesk_core::clock::local_time(seconds)
}

/// A civil local date and time to the minute: everything a message's timestamp
/// can show, and nothing finer, because nothing finer is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CivilTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

pub fn local_civil_time(unix_ms: u64) -> Option<CivilTime> {
    let broken_down = local_broken_down_time(unix_ms)?;
    Some(CivilTime {
        year: broken_down.tm_year.checked_add(1900)?,
        month: u8::try_from(broken_down.tm_mon.checked_add(1)?).ok()?,
        day: u8::try_from(broken_down.tm_mday).ok()?,
        hour: u8::try_from(broken_down.tm_hour).ok()?,
        minute: u8::try_from(broken_down.tm_min).ok()?,
    })
}

pub fn message_time_label(at: CivilTime, now: CivilTime) -> String {
    let clock = format!("{:02}:{:02}", at.hour, at.minute);
    if (at.year, at.month, at.day) == (now.year, now.month, now.day) {
        clock
    } else if at.year == now.year {
        format!("{:02}.{:02}. {clock}", at.day, at.month)
    } else {
        format!(
            "{:02}.{:02}.{:02} {clock}",
            at.day,
            at.month,
            at.year.rem_euclid(100)
        )
    }
}

/// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let month = i64::from(month);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
