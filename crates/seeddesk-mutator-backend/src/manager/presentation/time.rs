/// Formats a manager event's Unix-ms timestamp in local time, falling back to the raw timestamp
/// string rather than empty output if timezone lookup fails.
pub fn manager_event_timestamp(unix_ms: u64) -> String {
    local_broken_down_time(unix_ms)
        .as_ref()
        .and_then(civil_timestamp_label)
        .unwrap_or_else(|| format!("unix {}.{:03}", unix_ms / 1000, unix_ms % 1000))
}

pub use seeddesk_mutator_paint::local_broken_down_time;

/// One broken-down local time in the DD.MM.YY HH:MM:SS civil order the desktop
/// bar clock already uses. A leap second passes through as :60.
pub fn civil_timestamp_label(tm: &libc::tm) -> Option<String> {
    Some(format!(
        "{:02}.{:02}.{:02} {:02}:{:02}:{:02}",
        tm.tm_mday,
        tm.tm_mon.checked_add(1)?,
        tm.tm_year.checked_add(1900)?.rem_euclid(100),
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}

/// Formats wall-clock `HH:MM:SS` for finish estimates; the date is intentionally omitted because
/// elapsed time sits on the same line and multi-day estimates crossing midnight wouldn't gain
/// accuracy from a date.
pub fn civil_clock_label(tm: &libc::tm) -> String {
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Prepends `[Sent <time>]` at backend handover time (not keystroke time, for queued messages) so
/// resumed or log-correlating chats know when 'now' was, leaving the message body unaltered after a
/// blank line.
pub fn message_with_send_time(text: &str, sent_unix_ms: u64) -> String {
    format!("[Sent {}]\n\n{text}", send_time_label(sent_unix_ms))
}

/// Formats handover time with a year-first date, seconds, and UTC offset for unambiguous log
/// matching, falling back to raw Unix ms if timezone lookup fails.
pub fn send_time_label(unix_ms: u64) -> String {
    local_broken_down_time(unix_ms)
        .as_ref()
        .and_then(civil_send_time_label)
        .unwrap_or_else(|| format!("unix {}.{:03}", unix_ms / 1000, unix_ms % 1000))
}

/// One broken-down local time in the ISO-ordered YYYY-MM-DD HH:MM:SS +HH:MM
/// form a message's send time carries. A leap second passes through as :60,
/// and an offset that is not a whole hour keeps its minutes.
pub fn civil_send_time_label(tm: &libc::tm) -> Option<String> {
    let offset_minutes = tm.tm_gmtoff.checked_div(60)?;
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let offset_minutes = offset_minutes.unsigned_abs();
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {sign}{:02}:{:02}",
        tm.tm_year.checked_add(1900)?,
        tm.tm_mon.checked_add(1)?,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        offset_minutes / 60,
        offset_minutes % 60
    ))
}
