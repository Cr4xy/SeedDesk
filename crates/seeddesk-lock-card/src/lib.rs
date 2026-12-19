//! Lock-screen card documents shared by publishers and the desktop reader.
//! See docs/agents/reference/LOCK_CARDS.md. There are no callbacks, input events or executable
//! paths in this format. Publishers opt in to displaying this public data.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const SCHEMA: u32 = 1;
pub const MAX_BYTES: u64 = 256 * 1024;
pub const MAX_ROWS: usize = 16;
pub const MAX_TEXT_CHARS: usize = 120;
pub const DIRECTORY: &str = "seeddesk-lock-cards";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub schema: u32,
    pub title: String,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
    pub content: Content,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Content {
    Status {
        rows: Vec<Row>,
    },
    /// A place's weather (current reading plus hourly/daily outlook) that any publisher may state;
    /// the desktop owns rendering under the passphrase field and shows the most recently published
    /// valid forecast.
    Forecast(Box<Forecast>),
}

/// The most hours one forecast may state; the card walks the next day of them.
pub const MAX_FORECAST_HOURS: usize = 72;
/// The most days one forecast may state; the card walks the next week of them.
pub const MAX_FORECAST_DAYS: usize = 16;
/// The furthest any place on Earth is from UTC, in seconds.
pub const MAX_UTC_OFFSET_SECONDS: i32 = 18 * 3_600;

/// A forecast as a publisher states it. Every instant is epoch milliseconds
/// and every measurement says its unit in its name, so no reader guesses one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forecast {
    /// The place's own short name: a lock screen is read by whoever stands in
    /// front of it, so a region or a country belongs in the publisher's window.
    pub place: String,
    /// When the newest statement in this document was made.
    pub stated_at_ms: u64,
    /// How far ahead of UTC the place is. The card names the place's hours
    /// and days in the place's own time, not in this machine's.
    #[serde(default)]
    pub utc_offset_seconds: i32,
    pub now: Reading,
    /// A measurement at a station, when the publisher has one. The card
    /// prefers it to `now` while it is recent.
    #[serde(default)]
    pub observed: Option<Reading>,
    #[serde(default)]
    pub hours: Vec<Hour>,
    #[serde(default)]
    pub days: Vec<Day>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reading {
    pub at_ms: u64,
    #[serde(default)]
    pub sky: Sky,
    /// Whether the sun is up, which decides whether the card draws a sun or a
    /// moon behind the sky.
    #[serde(default = "daylight")]
    pub daylight: bool,
    #[serde(default)]
    pub temperature_c: Option<f64>,
    #[serde(default)]
    pub feels_like_c: Option<f64>,
    #[serde(default)]
    pub wind_kmh: Option<f64>,
    /// Where the wind comes from, in degrees clockwise from north.
    #[serde(default)]
    pub wind_from_degrees: Option<f64>,
    #[serde(default)]
    pub precipitation_mm: Option<f64>,
}

/// One forecast hour, named by the instant it begins.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hour {
    pub at_ms: u64,
    #[serde(default)]
    pub sky: Sky,
    #[serde(default = "daylight")]
    pub daylight: bool,
    #[serde(default)]
    pub temperature_c: Option<f64>,
    #[serde(default)]
    pub precipitation_chance_percent: Option<f64>,
    #[serde(default)]
    pub precipitation_mm: Option<f64>,
}

/// One forecast day, named by any instant inside it in the place's own time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Day {
    pub at_ms: u64,
    #[serde(default)]
    pub sky: Sky,
    #[serde(default)]
    pub high_c: Option<f64>,
    #[serde(default)]
    pub low_c: Option<f64>,
    #[serde(default)]
    pub precipitation_chance_percent: Option<f64>,
    #[serde(default)]
    pub precipitation_mm: Option<f64>,
}

/// What the sky is doing, in the closed set of words the card has a drawing
/// for. A publisher maps its own service's codes onto these; `unstated` is the
/// honest answer for one it has no word for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sky {
    Clear,
    MainlyClear,
    PartlyCloudy,
    Overcast,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Showers,
    SnowShowers,
    Thunderstorm,
    #[default]
    Unstated,
}

const fn daylight() -> bool {
    true
}

fn finite(values: &[Option<f64>]) -> bool {
    values.iter().flatten().all(|value| value.is_finite())
}

impl Reading {
    fn valid(&self) -> bool {
        finite(&[
            self.temperature_c,
            self.feels_like_c,
            self.wind_kmh,
            self.wind_from_degrees,
            self.precipitation_mm,
        ])
    }
}

impl Forecast {
    pub fn valid(&self) -> bool {
        !self.place.trim().is_empty()
            && valid_text(&self.place)
            && self.utc_offset_seconds.abs() <= MAX_UTC_OFFSET_SECONDS
            && self.hours.len() <= MAX_FORECAST_HOURS
            && self.days.len() <= MAX_FORECAST_DAYS
            && self.now.valid()
            && self.observed.as_ref().is_none_or(Reading::valid)
            && self.hours.iter().all(|hour| {
                finite(&[
                    hour.temperature_c,
                    hour.precipitation_chance_percent,
                    hour.precipitation_mm,
                ])
            })
            && self.days.iter().all(|day| {
                finite(&[
                    day.high_c,
                    day.low_c,
                    day.precipitation_chance_percent,
                    day.precipitation_mm,
                ])
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub label: String,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Value {
    Text {
        text: String,
    },
    /// Epoch milliseconds. The desktop updates the reading on its own clock.
    Countdown {
        ends_at_ms: u64,
        finished: String,
    },
    Elapsed {
        since_ms: u64,
        #[serde(default)]
        accumulated_ms: u64,
    },
}

impl Value {
    pub fn reading(&self, now_ms: u64) -> String {
        match self {
            Self::Text { text } => text.clone(),
            Self::Countdown {
                ends_at_ms,
                finished,
            } if now_ms >= *ends_at_ms => finished.clone(),
            Self::Countdown { ends_at_ms, .. } => {
                clock(ends_at_ms.saturating_sub(now_ms).saturating_add(999))
            }
            Self::Elapsed {
                since_ms,
                accumulated_ms,
            } => clock(
                now_ms
                    .saturating_sub(*since_ms)
                    .saturating_add(*accumulated_ms),
            ),
        }
    }
}

fn clock(ms: u64) -> String {
    let seconds = (ms / 1000).min(999_999 * 3600 + 3599);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !id.starts_with('.')
}

pub fn valid_text(text: &str) -> bool {
    text.chars().count() <= MAX_TEXT_CHARS && text.chars().all(shown)
}

/// Reject control chars and bidi overrides/isolates to prevent text spoofing on the lock screen.
fn shown(character: char) -> bool {
    !character.is_control()
        && !matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Strips characters disallowed in cards from user-typed/pasted labels.
/// Leaving them in would make the whole card invalid, leaving the previous lock-screen card stuck
/// out of date.
pub fn displayable(text: &str) -> String {
    text.chars().filter(|character| shown(*character)).collect()
}

impl Document {
    pub fn valid(&self, id: &str) -> bool {
        self.schema == SCHEMA
            && valid_id(id)
            && valid_text(&self.title)
            && !self.title.is_empty()
            && match &self.content {
                Content::Status { rows } => {
                    rows.len() <= MAX_ROWS
                        && rows.iter().all(|row| {
                            valid_text(&row.label)
                                && match &row.value {
                                    Value::Text { text } => valid_text(text),
                                    Value::Countdown { finished, .. } => valid_text(finished),
                                    Value::Elapsed { .. } => true,
                                }
                        })
                }
                Content::Forecast(forecast) => forecast.valid(),
            }
    }

    pub fn expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_some_and(|until| now_ms >= until)
    }
}

pub fn directory(state_home: &Path) -> PathBuf {
    state_home.join(DIRECTORY)
}

/// Atomic replacement, including concurrent instances of one app. Callers
/// supply their own state root; tests never publish into an ambient home.
pub fn publish(state_home: &Path, id: &str, document: &Document) -> io::Result<()> {
    if !document.valid(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid lock-screen card",
        ));
    }
    let bytes = serde_json::to_vec(document)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "lock-screen card is too large",
        ));
    }
    // Cards can carry what somebody named a clock: only the account that
    // publishes them, and the desktop running as it, reads them.
    let root = directory(state_home);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    if fs::metadata(&root)?.permissions().mode() & 0o777 != 0o700 {
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temporary = root.join(format!(
        ".{}.{}.{}.writing",
        id,
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        drop(file);
        fs::rename(&temporary, root.join(format!("{id}.json")))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
