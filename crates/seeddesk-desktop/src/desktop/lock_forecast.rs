use super::*;
use seeddesk_ui::appearance::skin;

// Lock screen forecast card; never steals keys, presses, or wakeups from the passphrase field,
// reads asynchronously on the normal tick, and is omitted if unavailable or invalid.

/// Reads "kind": "forecast" docs (docs/agents/reference/LOCK_CARDS.md) read-only and hides the card
/// if missing or invalid.
/// Polls in the background at most once per 60s on the 1Hz lock tick because forecasts need no
/// faster updates while locked.
const LOCK_FORECAST_POLL: Duration = Duration::from_secs(60);
const LOCK_FORECAST_HOURS: usize = 24;
const LOCK_FORECAST_DAYS: usize = 7;
/// Max age for preferring an observed reading over forecast.now; does not expire the forecast.
const MAX_LOCK_FORECAST_AGE_SECONDS: i64 = 6 * 60 * 60;

pub(super) fn lock_forecast_height() -> i32 {
    let s = shell_spacing();
    let padding = shell_px(s.lock_forecast_padding);
    let (hours, days, readings) = control_boxes(
        Rect {
            x: 0,
            y: 0,
            width: (shell_px(s.lock_field_width) - padding * 2).max(0),
            height: 0,
        },
        0,
    );
    let controls_height = [hours, days]
        .into_iter()
        .chain(readings)
        .map(|control| control.bottom())
        .max()
        .unwrap_or(0);
    padding * 2
        + detail_font().line_height
        + shell_px(s.lock_forecast_head_gap)
        + shell_px(s.lock_forecast_now_height)
        + shell_px(s.lock_forecast_said_gap)
        + detail_font().line_height
        + shell_px(s.lock_forecast_now_gap)
        + shell_px(s.lock_forecast_strip_height)
        + shell_px(s.lock_forecast_strip_gap)
        + controls_height
}

/// Sky conditions mapped from both WMO table 4677 codes (Open-Meteo) and station text reports so
/// forecasts and observations share one representation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LockSky {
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
    /// A code this desktop has no words for, which is honest and never a guess
    /// at the nearest thing.
    #[default]
    Unstated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cloudiness {
    None,
    Little,
    Some,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Falling {
    Nothing,
    Drizzle,
    Rain,
    Snow,
    Storm,
}

impl LockSky {
    fn from_published(sky: crate::lock_card::Sky) -> Self {
        use crate::lock_card::Sky;
        match sky {
            Sky::Clear => Self::Clear,
            Sky::MainlyClear => Self::MainlyClear,
            Sky::PartlyCloudy => Self::PartlyCloudy,
            Sky::Overcast => Self::Overcast,
            Sky::Fog => Self::Fog,
            Sky::Drizzle => Self::Drizzle,
            Sky::Rain => Self::Rain,
            Sky::Snow => Self::Snow,
            Sky::Showers => Self::Showers,
            Sky::SnowShowers => Self::SnowShowers,
            Sky::Thunderstorm => Self::Thunderstorm,
            Sky::Unstated => Self::Unstated,
        }
    }

    /// How this reads on the card. One line, no full stop: it stands beside a
    /// temperature rather than being a sentence.
    pub(super) fn description(self) -> &'static str {
        ui_static(match self {
            Self::Clear => "Clear sky",
            Self::MainlyClear => "Mainly clear",
            Self::PartlyCloudy => "Partly cloudy",
            Self::Overcast => "Overcast",
            Self::Fog => "Fog",
            Self::Drizzle => "Drizzle",
            Self::Rain => "Rain",
            Self::Snow => "Snow",
            Self::Showers => "Rain showers",
            Self::SnowShowers => "Snow showers",
            Self::Thunderstorm => "Thunderstorm",
            Self::Unstated => "Condition not stated",
        })
    }

    /// Whether the sun or the moon is drawn behind whatever else the mark
    /// carries. A sky with rain falling out of it is drawn without one.
    const fn shows_the_light(self) -> bool {
        matches!(
            self,
            Self::Clear | Self::MainlyClear | Self::PartlyCloudy | Self::Showers
        )
    }

    const fn cloudiness(self) -> Cloudiness {
        match self {
            Self::Clear | Self::Unstated => Cloudiness::None,
            Self::MainlyClear => Cloudiness::Little,
            Self::PartlyCloudy | Self::Showers | Self::SnowShowers => Cloudiness::Some,
            _ => Cloudiness::Full,
        }
    }

    const fn falling(self) -> Falling {
        match self {
            Self::Drizzle => Falling::Drizzle,
            Self::Rain | Self::Showers => Falling::Rain,
            Self::Snow | Self::SnowShowers => Falling::Snow,
            Self::Thunderstorm => Falling::Storm,
            _ => Falling::Nothing,
        }
    }

    const fn is_fog(self) -> bool {
        matches!(self, Self::Fog)
    }
}

/// Pre-formatted weather moment built once per minute rather than per frame so clock ticks and
/// passphrase keystrokes never block on number formatting.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LockForecastMoment {
    /// The short word one strip cell is headed with: the hour, or the day.
    pub(super) caption: String,
    /// The longer way the card names this moment above the strip.
    pub(super) when: String,
    pub(super) sky: LockSky,
    pub(super) daylight: bool,
    pub(super) temperature: Option<f64>,
    pub(super) probability: Option<f64>,
    pub(super) precipitation: Option<f64>,
}

impl LockForecastMoment {
    /// The one number a cell writes for the reading in force, or the dash that
    /// says nobody stated it. A dash and a nought are different statements: a
    /// still evening and a broken anemometer are not the same weather.
    pub(super) fn value(&self, reading: LockForecastReading) -> String {
        match reading {
            LockForecastReading::Degrees => degrees(self.temperature),
            LockForecastReading::Chance => percentage(self.probability),
            LockForecastReading::Rainfall => millimetres(self.precipitation),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct LockForecastReport {
    /// The card's title as its publisher wrote it, which is what the card is
    /// called wherever it is named rather than drawn.
    pub(super) title: String,
    /// Short place name only; region and country are intentionally omitted to limit location
    /// exposure on the lock screen.
    pub(super) place: String,
    pub(super) age: String,
    pub(super) now: LockForecastMoment,
    pub(super) now_detail: String,
    pub(super) hours: Vec<LockForecastMoment>,
    pub(super) days: Vec<LockForecastMoment>,
}

impl LockForecastReport {
    pub(super) fn span(&self, view: LockForecastView) -> &[LockForecastMoment] {
        if view.days {
            &self.days
        } else {
            &self.hours
        }
    }

    /// Whether that span has anything in it at all. A span that has run out —
    /// a forecast whose days are all behind us — is not offered.
    pub(super) fn has(&self, days: bool) -> bool {
        !if days { &self.days } else { &self.hours }.is_empty()
    }

    pub(super) fn shown(&self, view: LockForecastView) -> &LockForecastMoment {
        view.selected
            .and_then(|index| self.span(view).get(usize::from(index)))
            .unwrap_or(&self.now)
    }
}

/// Cached document and derived report kept in-process rather than DesktopState because reloads must
/// preserve desktop state, not stale disk data, and re-read on reload.
#[derive(Default)]
struct LockForecastCache {
    worker: Option<CardWorker<Option<LockForecastSource>>>,
    started: bool,
    source: Option<LockForecastSource>,
    preferences: Option<seeddesk_locale::Preferences>,
    report: Option<Rc<LockForecastReport>>,
    #[cfg(test)]
    held: bool,
}

/// Retain the bounded published values so a language change can rebuild the
/// presentation without another disk read or waiting for the minute refresh.
struct LockForecastSource {
    title: String,
    forecast: Box<crate::lock_card::Forecast>,
    now_epoch: i64,
}

impl LockForecastSource {
    fn report(&self, preferences: &seeddesk_locale::Preferences) -> Option<LockForecastReport> {
        lock_forecast_report(&self.title, &self.forecast, self.now_epoch, preferences)
    }
}

thread_local! {
    static LOCK_FORECAST: RefCell<LockForecastCache> = RefCell::new(LockForecastCache::default());
}

/// A forecast is a card like any other, drawn in a place of its own. Its reader
/// is a worker of its own, so a stalled status document cannot hold a forecast
/// behind it.
pub(super) fn refresh_lock_forecast() {
    let preferences = locale_preferences();
    LOCK_FORECAST.with(|cell| {
        let mut cache = cell.borrow_mut();
        #[cfg(test)]
        let held = cache.held;
        #[cfg(not(test))]
        let held = false;
        if !held && !cache.started {
            let Some(home) = session_home() else {
                return;
            };
            let home = home.to_owned();
            cache.started = true;
            cache.worker = CardWorker::start(move || {
                let repository_apps = warnings::published_repository_applications();
                read_forecast_source(&home, seconds_since_the_epoch(), &repository_apps)
            });
        }
        let received = if held {
            None
        } else {
            cache
                .worker
                .as_mut()
                .and_then(|worker| worker.poll(LOCK_FORECAST_POLL))
        };
        let updated = received.is_some();
        if let Some(source) = received {
            cache.source = source;
        }
        if updated || cache.preferences.as_ref() != Some(&preferences) {
            if cache.source.is_some() || updated {
                cache.report = cache
                    .source
                    .as_ref()
                    .and_then(|source| source.report(&preferences))
                    .map(Rc::new);
            }
            cache.preferences = Some(preferences);
        }
    });
}

pub(super) fn lock_forecast() -> Option<Rc<LockForecastReport>> {
    LOCK_FORECAST.with(|cache| cache.borrow().report.clone())
}

pub(super) fn forget_lock_forecast() {
    LOCK_FORECAST.with(|cell| {
        let mut cache = cell.borrow_mut();
        #[cfg(test)]
        if cache.held {
            return;
        }
        cache.report = None;
        cache.source = None;
        if let Some(worker) = &mut cache.worker {
            worker.refresh_next();
        }
    });
}

/// The newest valid forecast any program published below `home`, as the card
/// draws it. A forecast that describes no weather still ahead is passed over
/// for an older one that does, and none at all draws no card.
#[cfg(test)]
pub(super) fn read_forecast_provider(
    home: &Path,
    now: i64,
    repository_apps: &[(String, String)],
) -> Option<LockForecastReport> {
    read_forecast_source(home, now, repository_apps)?.report(&locale_preferences())
}

fn read_forecast_source(
    home: &Path,
    now: i64,
    repository_apps: &[(String, String)],
) -> Option<LockForecastSource> {
    let root = crate::lock_card::directory(&lock_card_state_home(home));
    if !fs::symlink_metadata(&root)
        .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
    {
        return None;
    }
    let now_ms = u64::try_from(now).unwrap_or(0).saturating_mul(1000);
    let mut newest: Option<(SystemTime, LockForecastSource)> = None;
    let mut consider = |path: &Path, id: &str| -> bool {
        let Some((written, document)) = read_card_document(path, id) else {
            return false;
        };
        if document.expired(now_ms) {
            return false;
        }
        let crate::lock_card::Content::Forecast(forecast) = &document.content else {
            return false;
        };
        let today = day_number(now, forecast.utc_offset_seconds);
        let has_upcoming = forecast
            .hours
            .iter()
            .any(|hour| seconds(hour.at_ms).saturating_add(SECONDS_PER_HOUR) > now)
            || forecast
                .days
                .iter()
                .any(|day| day_number(seconds(day.at_ms), forecast.utc_offset_seconds) >= today);
        if !has_upcoming {
            return false;
        }
        if !newest.as_ref().is_some_and(|(at, _)| *at >= written) {
            newest = Some((
                written,
                LockForecastSource {
                    title: document.title,
                    forecast: forecast.clone(),
                    now_epoch: now,
                },
            ));
        }
        true
    };

    // Each sandboxed repository app is read only from
    // `by-repository/<repository>/<id>/<id>.json` for the repository the active
    // catalog names for it, never from `by-app/` or a flat file of the same id.
    let repository_ids: BTreeSet<&str> =
        repository_apps.iter().map(|(id, _)| id.as_str()).collect();
    let by_repository = root.join("by-repository");
    if fs::symlink_metadata(&by_repository)
        .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
    {
        for (id, repository) in repository_apps {
            if id == "stopwatch"
                || !crate::lock_card::valid_id(id)
                || !crate::lock_card::valid_id(repository)
            {
                continue;
            }
            let repo_dir = by_repository.join(repository);
            if !fs::symlink_metadata(&repo_dir)
                .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
            {
                continue;
            }
            let app_dir = repo_dir.join(id);
            if !fs::symlink_metadata(&app_dir)
                .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
            {
                continue;
            }
            consider(&app_dir.join(format!("{id}.json")), id);
        }
    }

    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.take(MAX_DIRECTORY_ENTRIES).flatten() {
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if id == "stopwatch" || !crate::lock_card::valid_id(id) || repository_ids.contains(id) {
                continue;
            }
            consider(&entry.path(), id);
        }
    }
    newest.map(|(_, report)| report)
}

#[cfg(test)]
pub(super) fn hold_lock_forecast(report: Option<LockForecastReport>) {
    LOCK_FORECAST.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.held = true;
        cache.source = None;
        cache.report = report.map(Rc::new);
    });
}

#[cfg(test)]
pub(super) fn hold_published_lock_forecast(
    title: &str,
    forecast: &crate::lock_card::Forecast,
    now_epoch: i64,
) {
    LOCK_FORECAST.with(|cache| {
        *cache.borrow_mut() = LockForecastCache {
            held: true,
            started: true,
            source: Some(LockForecastSource {
                title: title.into(),
                forecast: Box::new(forecast.clone()),
                now_epoch,
            }),
            ..LockForecastCache::default()
        };
    });
    refresh_lock_forecast();
}

#[cfg(test)]
pub(super) fn release_lock_forecast() {
    LOCK_FORECAST.with(|cache| *cache.borrow_mut() = LockForecastCache::default());
}

#[cfg(test)]
pub(super) fn lock_forecast_from_forecast(
    forecast: &crate::lock_card::Forecast,
    now_epoch: i64,
) -> Option<LockForecastReport> {
    lock_forecast_report("Forecast", forecast, now_epoch, &locale_preferences())
}

/// Wall-clock epoch sampled only during the per-minute read so scene composition stays a pure
/// function of state.
fn seconds_since_the_epoch() -> i64 {
    seeddesk_core::clock::wall()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or(0)
}

const SECONDS_PER_HOUR: i64 = 3_600;
const SECONDS_PER_DAY: i64 = 86_400;

/// The day a place's instant falls on, counted from the epoch in that place's
/// own time rather than in this machine's.
fn day_number(at: i64, utc_offset: i32) -> i64 {
    at.saturating_add(i64::from(utc_offset))
        .div_euclid(SECONDS_PER_DAY)
}

fn hour_of_day(at: i64, utc_offset: i32) -> i64 {
    at.saturating_add(i64::from(utc_offset))
        .rem_euclid(SECONDS_PER_DAY)
        / SECONDS_PER_HOUR
}

/// Epoch (day 0) was Thursday.
fn weekday(day: i64) -> usize {
    usize::try_from(day.saturating_add(3).rem_euclid(7)).unwrap_or(0)
}

fn short_weekday(day: i64, preferences: &seeddesk_locale::Preferences) -> String {
    forecast_weekday(
        day,
        preferences,
        seeddesk_locale::formatting::DateStyle::Weekday,
    )
}

fn long_weekday(day: i64, preferences: &seeddesk_locale::Preferences) -> String {
    forecast_weekday(
        day,
        preferences,
        seeddesk_locale::formatting::DateStyle::FullWeekday,
    )
}

fn forecast_weekday(
    day: i64,
    preferences: &seeddesk_locale::Preferences,
    style: seeddesk_locale::formatting::DateStyle,
) -> String {
    preferences.named_date(
        seeddesk_locale::Civil {
            day: (weekday(day) + 1) as u8,
            ..seeddesk_locale::Civil::EXAMPLE
        },
        style,
    )
}

fn forecast_text(preferences: &seeddesk_locale::Preferences, key: &str) -> String {
    super::locale_settings::DESKTOP_MESSAGES
        .text_or_key(preferences.language, key)
        .to_owned()
}

fn forecast_format(
    preferences: &seeddesk_locale::Preferences,
    key: &str,
    arguments: &[(&str, &str)],
    count: Option<u64>,
) -> String {
    super::locale_settings::catalog_format(preferences.language, key, arguments, count)
        .expect("forecast message catalog")
}

fn forecast_clock(preferences: &seeddesk_locale::Preferences, at: i64, offset: i32) -> String {
    let local = at.saturating_add(i64::from(offset));
    preferences.display_time(
        seeddesk_locale::Civil {
            hour: hour_of_day(at, offset) as u8,
            minute: (local.rem_euclid(SECONDS_PER_HOUR) / 60) as u8,
            ..seeddesk_locale::Civil::EXAMPLE
        },
        false,
    )
}

/// Rounded the way a person rounds, away from zero at the half, rather than
/// the way the formatter does.
fn rounded(value: f64) -> f64 {
    if value < 0.0 {
        -(-value + 0.5).floor()
    } else {
        (value + 0.5).floor()
    }
}

const NOTHING: &str = "\u{2014}";
const DEGREE: char = '\u{b0}';
const BETWEEN: &str = " \u{b7} ";

fn degrees(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => format!(
            "{}{DEGREE}",
            locale_preferences().decimal(rounded(value), 0)
        ),
        _ => NOTHING.to_owned(),
    }
}

fn exact_degrees(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => {
            format!("{}{DEGREE}C", locale_preferences().decimal(value, 1))
        }
        _ => NOTHING.to_owned(),
    }
}

fn percentage(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => {
            format!("{}%", locale_preferences().decimal(rounded(value), 0))
        }
        _ => NOTHING.to_owned(),
    }
}

fn millimetres(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() && value >= 10.0 => {
            locale_preferences().decimal(rounded(value), 0)
        }
        Some(value) if value.is_finite() => locale_preferences().decimal(value, 1),
        _ => NOTHING.to_owned(),
    }
}

/// One bearing as the eight-point direction a person says it in. A wind is
/// named for where it comes from, which is what the services state.
fn bearing(degrees: f64, preferences: &seeddesk_locale::Preferences) -> &'static str {
    const POINTS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    if !degrees.is_finite() {
        return "";
    }
    let turned = degrees.rem_euclid(360.0);
    let point = POINTS[((turned + 22.5) / 45.0).floor() as usize % POINTS.len()];
    if preferences.language == seeddesk_locale::Language::German {
        match point {
            "NE" => "NO",
            "E" => "O",
            "SE" => "SO",
            _ => point,
        }
    } else {
        point
    }
}

fn how_long_ago(seconds: i64, preferences: &seeddesk_locale::Preferences) -> String {
    if seconds < 90 {
        return forecast_text(preferences, "just now");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        let count = preferences.number_text(&minutes.to_string(), true);
        return forecast_format(
            preferences,
            "{count} minutes ago",
            &[("count", &count)],
            Some(minutes as u64),
        );
    }
    let hours = minutes / 60;
    if hours < 24 {
        let count = preferences.number_text(&hours.to_string(), true);
        return forecast_format(
            preferences,
            "{count} hours ago",
            &[("count", &count)],
            Some(hours as u64),
        );
    }
    let days = hours / 24;
    let count = preferences.number_text(&days.to_string(), true);
    forecast_format(
        preferences,
        "{count} days ago",
        &[("count", &count)],
        Some(days as u64),
    )
}

fn seconds(at_ms: u64) -> i64 {
    i64::try_from(at_ms / 1000).unwrap_or(i64::MAX)
}

fn lock_forecast_report(
    title: &str,
    forecast: &crate::lock_card::Forecast,
    now_epoch: i64,
    preferences: &seeddesk_locale::Preferences,
) -> Option<LockForecastReport> {
    let hours = upcoming_hours(forecast, now_epoch, preferences);
    let days = upcoming_days(forecast, now_epoch, preferences);
    if hours.is_empty() && days.is_empty() {
        // Every hour and every day the document holds is already over. That is
        // a forecast about a week that has happened, and no part of it belongs
        // on a screen as what the sky is doing.
        return None;
    }
    let observation = forecast.observed.as_ref().filter(|observation| {
        now_epoch
            .saturating_sub(seconds(observation.at_ms))
            .saturating_abs()
            <= MAX_LOCK_FORECAST_AGE_SECONDS
    });
    let present = observation.unwrap_or(&forecast.now);
    let now = LockForecastMoment {
        caption: forecast_text(preferences, "Reading"),
        when: reading_when(
            present.at_ms,
            now_epoch,
            forecast.utc_offset_seconds,
            preferences,
        ),
        sky: LockSky::from_published(present.sky),
        daylight: present.daylight,
        temperature: present.temperature_c,
        probability: None,
        precipitation: present.precipitation_mm,
    };
    let place = forecast
        .place
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    Some(LockForecastReport {
        title: title.to_owned(),
        place,
        age: how_long_ago(
            now_epoch
                .saturating_sub(seconds(forecast.stated_at_ms))
                .max(0),
            preferences,
        ),
        now_detail: present_detail(present, preferences),
        now,
        hours,
        days,
    })
}

fn reading_when(
    at_ms: u64,
    now_epoch: i64,
    offset: i32,
    preferences: &seeddesk_locale::Preferences,
) -> String {
    let at = seconds(at_ms);
    if at <= now_epoch {
        let age = how_long_ago(now_epoch.saturating_sub(at), preferences);
        return forecast_format(preferences, "Reading {age}", &[("age", &age)], None);
    }
    let day = day_number(at, offset);
    let today = day_number(now_epoch, offset);
    let day_words = if day == today {
        forecast_text(preferences, "Today")
    } else if day == today.saturating_add(1) {
        forecast_text(preferences, "Tomorrow")
    } else {
        short_weekday(day, preferences)
    };
    let time = forecast_clock(preferences, at, offset);
    forecast_format(
        preferences,
        "Reading for {day} {time}",
        &[("day", &day_words), ("time", &time)],
        None,
    )
}

/// What the present moment adds that a forecast hour has no word for: how warm
/// it feels rather than how warm it is, and the wind.
fn present_detail(
    present: &crate::lock_card::Reading,
    preferences: &seeddesk_locale::Preferences,
) -> String {
    let mut parts = Vec::new();
    if let Some(apparent) = present.feels_like_c.filter(|value| value.is_finite()) {
        let value = format!("{}{DEGREE}", preferences.decimal(rounded(apparent), 0));
        parts.push(forecast_format(
            preferences,
            "feels {temperature}",
            &[("temperature", &value)],
            None,
        ));
    }
    if let Some(speed) = present.wind_kmh.filter(|value| value.is_finite()) {
        let point = present
            .wind_from_degrees
            .map_or("", |direction| bearing(direction, preferences));
        let speed = format!("{} km/h", preferences.decimal(rounded(speed), 0));
        parts.push(if point.is_empty() {
            speed
        } else {
            format!("{speed} {point}")
        });
    }
    parts.join(BETWEEN)
}

fn upcoming_hours(
    forecast: &crate::lock_card::Forecast,
    now_epoch: i64,
    preferences: &seeddesk_locale::Preferences,
) -> Vec<LockForecastMoment> {
    let offset = forecast.utc_offset_seconds;
    let today = day_number(now_epoch, offset);
    forecast
        .hours
        .iter()
        // An hour is still running while it is the current one, so the hour
        // holding this instant is the first one shown rather than the next.
        .filter(|hour| seconds(hour.at_ms).saturating_add(SECONDS_PER_HOUR) > now_epoch)
        .take(LOCK_FORECAST_HOURS)
        .map(|hour| {
            let at = seconds(hour.at_ms);
            let day = day_number(at, offset);
            let clock = hour_of_day(at, offset);
            LockForecastMoment {
                caption: if preferences.uses_twelve_hour_clock() {
                    preferences.display_hour(seeddesk_locale::Civil {
                        hour: clock as u8,
                        ..seeddesk_locale::Civil::EXAMPLE
                    })
                } else {
                    format!("{clock:02}")
                },
                when: if day == today {
                    forecast_format(
                        preferences,
                        "Today {time}",
                        &[("time", &forecast_clock(preferences, at, offset))],
                        None,
                    )
                } else if day == today.saturating_add(1) {
                    forecast_format(
                        preferences,
                        "Tomorrow {time}",
                        &[("time", &forecast_clock(preferences, at, offset))],
                        None,
                    )
                } else {
                    forecast_format(
                        preferences,
                        "{day} {time}",
                        &[
                            ("day", &short_weekday(day, preferences)),
                            ("time", &forecast_clock(preferences, at, offset)),
                        ],
                        None,
                    )
                },
                sky: LockSky::from_published(hour.sky),
                daylight: hour.daylight,
                temperature: hour.temperature_c,
                probability: hour.precipitation_chance_percent,
                precipitation: hour.precipitation_mm,
            }
        })
        .collect()
}

fn upcoming_days(
    forecast: &crate::lock_card::Forecast,
    now_epoch: i64,
    preferences: &seeddesk_locale::Preferences,
) -> Vec<LockForecastMoment> {
    let offset = forecast.utc_offset_seconds;
    let today = day_number(now_epoch, offset);
    forecast
        .days
        .iter()
        .filter(|day| day_number(seconds(day.at_ms), offset) >= today)
        .take(LOCK_FORECAST_DAYS)
        .map(|day| {
            let number = day_number(seconds(day.at_ms), offset);
            LockForecastMoment {
                caption: if number == today {
                    forecast_text(preferences, "Today")
                } else {
                    short_weekday(number, preferences)
                },
                when: if number == today {
                    forecast_text(preferences, "Today")
                } else if number == today.saturating_add(1) {
                    forecast_text(preferences, "Tomorrow")
                } else {
                    long_weekday(number, preferences)
                },
                sky: LockSky::from_published(day.sky),
                daylight: true,
                // A day is read by how warm it gets; how cold it got is in the
                // publisher's own window, which has room for both.
                temperature: day.high_c.or(day.low_c),
                probability: day.precipitation_chance_percent,
                precipitation: day.precipitation_mm,
            }
        })
        .collect()
}

/// One control on the card, which is also the whole of what a press on it can
/// mean. Everything here changes what the card is showing and nothing else:
/// none of them can reach a program, the session, or the passphrase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LockForecastControl {
    Earlier,
    Later,
    Hours,
    Days,
    Reading(LockForecastReading),
    /// Read one hour or day of the strip above it instead of the present
    /// moment. Pressing the one already being read goes back to now.
    Cell(usize),
}

impl LockForecastControl {
    pub(super) fn label(self, report: &LockForecastReport, view: LockForecastView) -> String {
        match self {
            Self::Earlier => ui_text("Earlier"),
            Self::Later => ui_text("Later"),
            Self::Hours => ui_text("Hours"),
            Self::Days => ui_text("Days"),
            Self::Reading(reading) => reading.label().to_owned(),
            Self::Cell(cell) => cell_moment(report, view, cell)
                .map_or_else(|| ui_text("Empty"), |moment| moment.when.clone()),
        }
    }
}

/// Every box the card draws and every box it answers a press on, in one place,
/// so that what is drawn and what is pressed can never be two different maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LockForecastLayout {
    pub(super) card: Rect,
    pub(super) head: Rect,
    pub(super) mark: Rect,
    pub(super) reading: Rect,
    pub(super) words: Rect,
    pub(super) detail: Rect,
    pub(super) earlier: Rect,
    pub(super) later: Rect,
    pub(super) cells: [Rect; LOCK_FORECAST_CELLS],
    pub(super) hours: Rect,
    pub(super) days: Rect,
    pub(super) readings: [Rect; 3],
}

pub(super) fn lock_forecast_layout(card: Rect) -> LockForecastLayout {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let s = shell_spacing();
    let padding = shell_px(s.lock_forecast_padding);
    let now_height = shell_px(s.lock_forecast_now_height);
    let mark_gap = shell_px(s.lock_forecast_mark_gap);
    let page_width = shell_px(s.lock_forecast_page_width);
    let strip_height = shell_px(s.lock_forecast_strip_height);
    let inside = Rect {
        x: card.x + padding,
        y: card.y + padding,
        width: (card.width - padding * 2).max(0),
        height: (card.height - padding * 2).max(0),
    };
    let head = Rect {
        height: detail_font().line_height,
        ..inside
    };
    let now_y = head.bottom() + shell_px(s.lock_forecast_head_gap);
    let mark = Rect {
        x: inside.x,
        y: now_y + (now_height - LOCK_FORECAST_MARK_SIZE) / 2,
        width: LOCK_FORECAST_MARK_SIZE,
        height: LOCK_FORECAST_MARK_SIZE,
    };
    let reading = Rect {
        x: mark.right() + mark_gap,
        y: now_y + (now_height - lock_forecast_reading_font().line_height) / 2,
        width: shell_px(s.lock_forecast_reading_width),
        height: lock_forecast_reading_font().line_height,
    };
    let said_x = reading.right() + mark_gap;
    let words = Rect {
        x: said_x,
        y: now_y + (now_height - body_font().line_height) / 2,
        width: (inside.right() - said_x).max(0),
        height: body_font().line_height,
    };
    // Across the whole card rather than beside the temperature: this line says
    // which moment is being described and what else that moment states, and
    // the column the condition is written in cannot hold all of it.
    let detail = Rect {
        x: inside.x,
        y: now_y + now_height + shell_px(s.lock_forecast_said_gap),
        width: inside.width,
        height: detail_font().line_height,
    };
    let strip_y = detail.bottom() + shell_px(s.lock_forecast_now_gap);
    let earlier = Rect {
        x: inside.x,
        y: strip_y,
        width: page_width,
        height: strip_height,
    };
    let later = Rect {
        x: inside.right() - page_width,
        ..earlier
    };
    let cells = strip_cells(earlier, later, strip_y);
    let controls_y = strip_y + strip_height + shell_px(s.lock_forecast_strip_gap);
    let (hours, days, readings) = control_boxes(inside, controls_y);
    LockForecastLayout {
        card,
        head,
        mark,
        reading,
        words,
        detail,
        earlier,
        later,
        cells,
        hours,
        days,
        readings,
    }
}

fn strip_cells(earlier: Rect, later: Rect, strip_y: i32) -> [Rect; LOCK_FORECAST_CELLS] {
    let s = shell_spacing();
    let page_gap = shell_px(s.lock_forecast_page_gap);
    let control_gap = shell_px(s.lock_forecast_control_gap);
    let strip_height = shell_px(s.lock_forecast_strip_height);
    let cells = i32::try_from(LOCK_FORECAST_CELLS).expect("a handful of cells fits i32");
    let left = earlier.right() + page_gap;
    let room = (later.x - page_gap - left).max(0);
    let width = ((room - control_gap * (cells - 1)) / cells).max(1);
    let drawn = width * cells + control_gap * (cells - 1);
    let start = left + (room - drawn) / 2;
    std::array::from_fn(|index| {
        let index = i32::try_from(index).expect("a handful of cells fits i32");
        Rect {
            x: start + index * (width + control_gap),
            y: strip_y,
            width,
            height: strip_height,
        }
    })
}

/// The two groups of controls under the strip, measured in both languages and
/// wrapped within the plate. Drawing, hit testing and inspection share these rows.
fn control_boxes(inside: Rect, y: i32) -> (Rect, Rect, [Rect; 3]) {
    let s = shell_spacing();
    let control_padding = shell_px(s.lock_forecast_control_padding);
    let control_gap = shell_px(s.lock_forecast_control_gap);
    let control_height = shell_px(s.lock_forecast_control_height);
    let group_gap = shell_px(s.lock_forecast_group_gap);
    // Reserve both offered languages so switching one does not move an
    // actionable control beneath a pointer that was already there.
    let box_width = |key: &str| {
        [
            seeddesk_locale::Language::English,
            seeddesk_locale::Language::German,
        ]
        .into_iter()
        .map(|language| {
            text_width(
                detail_font(),
                super::locale_settings::DESKTOP_MESSAGES.text_or_key(language, key),
            )
        })
        .max()
        .unwrap_or(0)
            + control_padding * 2
    };
    let widths = ["Hours", "Days", "Degrees", "Chance", "Rainfall"]
        .map(|key| box_width(key).min(inside.width.max(0)));
    let readings_width = widths[2..].iter().sum::<i32>() + control_gap * 2;
    let mut controls = [Rect {
        x: inside.x,
        y,
        width: 0,
        height: control_height,
    }; 5];
    let mut next = inside.x;
    let mut row_y = y;
    let mut row_start = 0;
    for (index, width) in widths.into_iter().enumerate() {
        let gap = if index == 0 {
            0
        } else if index == 2 {
            group_gap
        } else {
            control_gap
        };
        // Keep the readings together on a new row when that group fits there.
        // A smaller plate can still wrap the individual controls.
        let needed = if index == 2 { readings_width } else { width };
        if index > row_start && next + gap + needed > inside.right() {
            let offset = (inside.right() - next) / 2;
            for control in &mut controls[row_start..index] {
                control.x += offset;
            }
            row_y += control_height + control_gap;
            row_start = index;
            next = inside.x;
        } else {
            next += gap;
        }
        controls[index] = Rect {
            x: next,
            y: row_y,
            width,
            height: control_height,
        };
        next += width;
    }
    let offset = (inside.right() - next) / 2;
    for control in &mut controls[row_start..] {
        control.x += offset;
    }
    let [hours, days, degrees, chance, rainfall] = controls;
    (hours, days, [degrees, chance, rainfall])
}

pub(super) fn lock_forecast_card(state: &DesktopState) -> Option<Rect> {
    if !generation_state(state).locked() {
        return None;
    }
    let index = lock_text_output(state)?;
    let output = state.outputs.get(index).copied()?;
    lock_layout(output)?.forecast
}

pub(super) fn cell_moment(
    report: &LockForecastReport,
    view: LockForecastView,
    cell: usize,
) -> Option<&LockForecastMoment> {
    report.span(view).get(usize::from(view.first) + cell)
}

/// Single control-rect list shared by drawing, hit testing, and inspection so those three maps
/// cannot diverge.
pub(super) fn lock_forecast_controls(
    layout: &LockForecastLayout,
) -> Vec<(LockForecastControl, Rect)> {
    let mut controls = vec![
        (LockForecastControl::Earlier, layout.earlier),
        (LockForecastControl::Later, layout.later),
        (LockForecastControl::Hours, layout.hours),
        (LockForecastControl::Days, layout.days),
    ];
    for (reading, box_rectangle) in LockForecastReading::ALL.into_iter().zip(layout.readings) {
        controls.push((LockForecastControl::Reading(reading), box_rectangle));
    }
    for (cell, box_rectangle) in layout.cells.into_iter().enumerate() {
        controls.push((LockForecastControl::Cell(cell), box_rectangle));
    }
    controls
}

/// Returns the control's rect, or layout.card as a non-panicking fallback so an inspector query can
/// never crash the desktop.
pub(super) fn lock_forecast_control_box(
    layout: &LockForecastLayout,
    control: LockForecastControl,
) -> Rect {
    lock_forecast_controls(layout)
        .into_iter()
        .find_map(|(candidate, box_rectangle)| (candidate == control).then_some(box_rectangle))
        .unwrap_or(layout.card)
}

pub(super) fn lock_forecast_control_at(state: &DesktopState) -> Option<LockForecastControl> {
    let card = lock_forecast_card(state)?;
    let layout = lock_forecast_layout(card);
    lock_forecast_controls(&layout)
        .into_iter()
        .find_map(|(control, box_rectangle)| {
            box_rectangle.contains(state.pointer).then_some(control)
        })
}

pub(super) fn work_lock_forecast(state: &mut DesktopState, control: LockForecastControl) -> bool {
    let Some(report) = lock_forecast() else {
        return false;
    };
    let Some(lock) = generation_state(state).lock else {
        return false;
    };
    let before = lock.forecast;
    let mut view = before;
    match control {
        LockForecastControl::Earlier => page_lock_forecast(&report, &mut view, false),
        LockForecastControl::Later => page_lock_forecast(&report, &mut view, true),
        LockForecastControl::Hours | LockForecastControl::Days => {
            let days = control == LockForecastControl::Days;
            if days != view.days && report.has(days) {
                view = LockForecastView {
                    days,
                    reading: view.reading,
                    ..LockForecastView::default()
                };
            }
        }
        LockForecastControl::Reading(reading) => view.reading = reading,
        LockForecastControl::Cell(cell) => {
            let index = usize::from(view.first) + cell;
            if index < report.span(view).len() {
                let index = u8::try_from(index).unwrap_or(u8::MAX);
                view.selected = (view.selected != Some(index)).then_some(index);
            }
        }
    }
    settle_lock_forecast_view(&report, &mut view);
    if view == before {
        return false;
    }
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.forecast = view;
        }
    });
    true
}

fn page_lock_forecast(report: &LockForecastReport, view: &mut LockForecastView, later: bool) {
    let cells = u8::try_from(LOCK_FORECAST_CELLS).unwrap_or(1);
    let first = if later {
        view.first.saturating_add(cells)
    } else {
        view.first.saturating_sub(cells)
    };
    let last = last_first(report, *view);
    let first = first.min(last);
    if first == view.first {
        return;
    }
    // The moment being read moves with the page rather than being left behind
    // off-screen: a card whose large reading described an hour nobody could
    // see would be a card saying two different things at once.
    if let Some(selected) = view.selected {
        let offset = selected.saturating_sub(view.first).min(cells - 1);
        let moved = first.saturating_add(offset);
        view.selected = (usize::from(moved) < report.span(*view).len()).then_some(moved);
    }
    view.first = first;
}

/// The furthest the strip may be paged: the window that still ends at the last
/// hour or day the forecast reaches.
fn last_first(report: &LockForecastReport, view: LockForecastView) -> u8 {
    let length = report.span(view).len();
    u8::try_from(length.saturating_sub(LOCK_FORECAST_CELLS)).unwrap_or(u8::MAX)
}

/// Walks the moment being read one step along the strip, paging when it runs
/// off either end. Walking back past the first one comes back to now.
pub(super) fn step_lock_forecast(state: &mut DesktopState, forward: bool) -> bool {
    let Some(report) = lock_forecast() else {
        return false;
    };
    let Some(lock) = generation_state(state).lock else {
        return false;
    };
    let before = lock.forecast;
    let mut view = before;
    let length = report.span(view).len();
    view.selected = match (view.selected, forward) {
        (None, true) => Some(view.first),
        (None, false) => None,
        (Some(0), false) => None,
        (Some(index), false) => Some(index - 1),
        (Some(index), true) => Some(
            index
                .saturating_add(1)
                .min(u8::try_from(length.saturating_sub(1)).unwrap_or(0)),
        ),
    };
    // The window follows what is being read, one cell at a time, so a walk
    // never jumps the strip further than the eye does.
    if let Some(selected) = view.selected {
        let cells = u8::try_from(LOCK_FORECAST_CELLS).unwrap_or(1);
        if selected < view.first {
            view.first = selected;
        } else if selected >= view.first.saturating_add(cells) {
            view.first = selected.saturating_sub(cells - 1);
        }
    }
    settle_lock_forecast_view(&report, &mut view);
    if view == before {
        return false;
    }
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.forecast = view;
        }
    });
    true
}

pub(super) fn turn_lock_forecast(state: &mut DesktopState, span: bool) -> bool {
    let Some(lock) = generation_state(state).lock else {
        return false;
    };
    let control = if span {
        if lock.forecast.days {
            LockForecastControl::Hours
        } else {
            LockForecastControl::Days
        }
    } else {
        let next = LockForecastReading::ALL
            .iter()
            .position(|reading| *reading == lock.forecast.reading)
            .map_or(0, |index| (index + 1) % LockForecastReading::ALL.len());
        LockForecastControl::Reading(LockForecastReading::ALL[next])
    };
    work_lock_forecast(state, control)
}

/// The wheel over a standing lock screen pages its strip and reaches nothing
/// else. A locked desktop owns every axis frame exactly as it owns every press.
pub(super) fn scroll_lock_forecast(state: &mut DesktopState, vertical: f64) -> bool {
    if lock_forecast_card(state).is_none() {
        return false;
    }
    work_lock_forecast(
        state,
        if vertical.is_sign_negative() {
            LockForecastControl::Earlier
        } else {
            LockForecastControl::Later
        },
    )
}

/// Clamps the card view to the active forecast on every request to handle generation reloads,
/// hourly shrinkage, and overnight expiration.
pub(super) fn settle_lock_forecast(state: &mut DesktopState) {
    let Some(lock) = generation_state(state).lock else {
        return;
    };
    let mut view = lock.forecast;
    match lock_forecast() {
        Some(report) => settle_lock_forecast_view(&report, &mut view),
        None => view = LockForecastView::default(),
    }
    if view != lock.forecast {
        update_generation_state(state, |generation| {
            if let Some(lock) = generation.lock.as_mut() {
                lock.forecast = view;
            }
        });
    }
}

fn settle_lock_forecast_view(report: &LockForecastReport, view: &mut LockForecastView) {
    if view.days && !report.has(true) {
        *view = LockForecastView {
            reading: view.reading,
            ..LockForecastView::default()
        };
    }
    if !view.days && !report.has(false) {
        // Hours run out before days do, so a forecast that still describes
        // next week but no more of today is walked by day rather than by an
        // empty strip.
        *view = LockForecastView {
            days: true,
            reading: view.reading,
            ..LockForecastView::default()
        };
    }
    let length = report.span(*view).len();
    view.first = view.first.min(last_first(report, *view));
    view.selected = view
        .selected
        .filter(|selected| usize::from(*selected) < length)
        .map(|selected| {
            let cells = u8::try_from(LOCK_FORECAST_CELLS).unwrap_or(1);
            selected
                .max(view.first)
                .min(view.first.saturating_add(cells - 1))
        })
        .filter(|selected| usize::from(*selected) < length);
}

pub(super) const LOCK_FORECAST_DRAW: WidgetSite = widget_site!(Draw);

/// Renders card text as ~24 cached label quads rather than thousands of anti-aliased coverage-run
/// rectangles so 1Hz ticks and passphrase keystrokes stay fast.
pub(super) fn push_lock_forecast(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    state: &DesktopState,
    lock: Lock,
    detail: SceneDetail,
) {
    let Some(card) = lock_forecast_card(state) else {
        return;
    };
    let Some(report) = lock_forecast() else {
        return;
    };
    let view = lock.forecast;
    let layout = lock_forecast_layout(card);
    let hovered = lock_forecast_control_at(state);
    skin::card(
        &mut ScenePainter::layers(scene, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &shell_theme(),
        area(card),
        &lock_card_look(),
        skin::State::REST,
    );
    push_lock_forecast_strip(scene, grid, &layout, &report, view, hovered, detail);
    push_lock_forecast_controls(scene, grid, &layout, &report, view, hovered, detail);
    if detail.draws_mark() {
        let shown = report.shown(view);
        push_sky_mark(scene.solids, layout.mark, shown.sky, shown.daylight);
    }
    if !detail.draws_controls() {
        return;
    }
    push_label(
        scene,
        grid,
        detail_font(),
        &fitted_text(detail_font(), &report.place, layout.head.width / 2),
        layout.head.x,
        layout.head.y,
        lock_dim_text_rgba(),
    );
    if !report.age.is_empty() {
        let width = text_width(detail_font(), &report.age);
        push_label(
            scene,
            grid,
            detail_font(),
            &report.age,
            layout.head.right() - width,
            layout.head.y,
            lock_dim_text_rgba(),
        );
    }
    let shown = report.shown(view);
    push_label(
        scene,
        grid,
        lock_forecast_reading_font(),
        &fitted_text(
            lock_forecast_reading_font(),
            &exact_degrees(shown.temperature),
            layout.reading.width,
        ),
        layout.reading.x,
        layout.reading.y,
        text_rgba(),
    );
    push_label(
        scene,
        grid,
        body_font(),
        &fitted_text(body_font(), shown.sky.description(), layout.words.width),
        layout.words.x,
        layout.words.y,
        text_rgba(),
    );
    let detail_line = lock_forecast_detail_line(&report, view);
    push_label(
        scene,
        grid,
        detail_font(),
        &fitted_text(detail_font(), &detail_line, layout.detail.width),
        layout.detail.x,
        layout.detail.y,
        lock_dim_text_rgba(),
    );
}

pub(super) fn lock_forecast_detail_line(
    report: &LockForecastReport,
    view: LockForecastView,
) -> String {
    let shown = report.shown(view);
    let mut parts = vec![shown.when.clone()];
    if view.selected.is_none() {
        if !report.now_detail.is_empty() {
            parts.push(report.now_detail.clone());
        }
    } else {
        if let Some(chance) = shown.probability.filter(|value| value.is_finite()) {
            parts.push(format!("{} chance", percentage(Some(chance))));
        }
        if let Some(fall) = shown.precipitation.filter(|value| value.is_finite()) {
            parts.push(format!("{} mm", millimetres(Some(fall))));
        }
    }
    parts.join(BETWEEN)
}

fn push_lock_forecast_strip(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &LockForecastLayout,
    report: &LockForecastReport,
    view: LockForecastView,
    hovered: Option<LockForecastControl>,
    detail: SceneDetail,
) {
    let last = last_first(report, view);
    for (control, box_rectangle, forward) in [
        (LockForecastControl::Earlier, layout.earlier, false),
        (LockForecastControl::Later, layout.later, true),
    ] {
        let spent = if forward {
            view.first >= last
        } else {
            view.first == 0
        };
        push_lock_forecast_box(
            scene.solids,
            grid,
            box_rectangle,
            hovered == Some(control),
            false,
        );
        if detail.draws_mark() {
            push_arrow(
                scene.solids,
                grid,
                box_rectangle.x + box_rectangle.width / 2,
                box_rectangle.y + box_rectangle.height / 2,
                forward,
                if spent {
                    shell_rgba(|p| p.forecast_spent)
                } else {
                    text_rgba()
                },
            );
        }
    }
    let theme = shell_theme();
    let cell_look = shell_look()
        .hover(ink(theme.palette.shell.button_hover.premultiplied()))
        .selected(ink(theme.palette.shell.menu_hover.premultiplied()))
        .corners(shell_corners(Rounding::Small));
    for (cell, box_rectangle) in layout.cells.into_iter().enumerate() {
        let moment = cell_moment(report, view, cell);
        let index = view
            .first
            .saturating_add(u8::try_from(cell).unwrap_or(u8::MAX));
        let chosen = moment.is_some() && view.selected == Some(index);
        skin::tab(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(box_rectangle),
            &cell_look,
            skin::State::REST
                .selected(chosen)
                .hovered(moment.is_some() && hovered == Some(LockForecastControl::Cell(cell))),
        );
        let Some(moment) = moment else {
            continue;
        };
        if detail.draws_mark() {
            push_sky_mark(
                scene.solids,
                Rect {
                    x: box_rectangle.x + (box_rectangle.width - LOCK_FORECAST_CELL_MARK_SIZE) / 2,
                    y: box_rectangle.y + detail_font().line_height + 1,
                    width: LOCK_FORECAST_CELL_MARK_SIZE,
                    height: LOCK_FORECAST_CELL_MARK_SIZE,
                },
                moment.sky,
                moment.daylight,
            );
        }
        if !detail.draws_controls() {
            continue;
        }
        push_centered_label(
            scene,
            grid,
            detail_font(),
            &fitted_text(detail_font(), &moment.caption, box_rectangle.width),
            box_rectangle,
            box_rectangle.y,
            // The cell being read has its own plate under it, and a dim
            // caption on a lit plate is the one thing on the card that would
            // be harder to read for being chosen.
            if chosen {
                text_rgba()
            } else {
                lock_dim_text_rgba()
            },
        );
        push_centered_label(
            scene,
            grid,
            detail_font(),
            &fitted_text(
                detail_font(),
                &moment.value(view.reading),
                box_rectangle.width,
            ),
            box_rectangle,
            box_rectangle.bottom() - detail_font().line_height,
            text_rgba(),
        );
    }
}

fn push_lock_forecast_controls(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &LockForecastLayout,
    report: &LockForecastReport,
    view: LockForecastView,
    hovered: Option<LockForecastControl>,
    detail: SceneDetail,
) {
    let mut controls = vec![
        (LockForecastControl::Hours, layout.hours, !view.days),
        (LockForecastControl::Days, layout.days, view.days),
    ];
    for (reading, box_rectangle) in LockForecastReading::ALL.into_iter().zip(layout.readings) {
        controls.push((
            LockForecastControl::Reading(reading),
            box_rectangle,
            view.reading == reading,
        ));
    }
    for (control, box_rectangle, chosen) in controls {
        push_lock_forecast_box(
            scene.solids,
            grid,
            box_rectangle,
            hovered == Some(control),
            chosen,
        );
        if detail.draws_controls() {
            let label = control.label(report, view);
            push_centered_label(
                scene,
                grid,
                detail_font(),
                &fitted_text(detail_font(), &label, box_rectangle.width),
                box_rectangle,
                box_rectangle.y + (box_rectangle.height - detail_font().line_height) / 2,
                text_rgba(),
            );
        }
    }
}

/// One control's box. Drawn at every detail level, because a box that vanished
/// with its word would be a control the pointer could still press and nobody
/// could still see.
fn push_lock_forecast_box(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    hovered: bool,
    chosen: bool,
) {
    let theme = shell_theme();
    let p = &theme.palette.shell;
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(rectangle),
        &shell_look()
            .rest(ink(p.forecast_control.premultiplied()))
            .hover(ink(p.button_hover.premultiplied()))
            .selected(ink(p.menu_hover.premultiplied()))
            .corners(shell_corners(Rounding::Small)),
        skin::State::REST.selected(chosen).hovered(hovered),
    );
}

fn push_sky_mark(
    elements: &mut Vec<SolidSceneElement>,
    box_rectangle: Rect,
    sky: LockSky,
    day: bool,
) {
    let size = box_rectangle.width.min(box_rectangle.height);
    if size < 6 {
        return;
    }
    let theme = shell_theme();
    let p = &theme.palette.shell;
    if sky.is_fog() {
        let fog = p.forecast_fog.premultiplied();
        for band in 0..3 {
            push_solid(
                elements,
                Rect {
                    x: box_rectangle.x + size / 8 + (band % 2) * size / 8,
                    y: box_rectangle.y + size / 4 + band * size / 4,
                    width: size * 3 / 4,
                    height: (size / 10).max(1),
                },
                fog,
                false,
            );
        }
        return;
    }
    let cloudiness = sky.cloudiness();
    if sky.shows_the_light() {
        let radius = if cloudiness == Cloudiness::None {
            size / 3
        } else {
            size / 4
        };
        let (x, y) = if cloudiness == Cloudiness::None {
            (box_rectangle.x + size / 2, box_rectangle.y + size / 2)
        } else {
            (box_rectangle.x + size / 3, box_rectangle.y + size / 3)
        };
        push_disc(
            elements,
            x,
            y,
            radius,
            if day {
                p.forecast_sun.premultiplied()
            } else {
                p.forecast_moon.premultiplied()
            },
        );
    }
    let cloud = p.forecast_cloud.premultiplied();
    match cloudiness {
        Cloudiness::None => {}
        Cloudiness::Little => push_cloud(elements, box_rectangle, size * 3 / 5, cloud),
        Cloudiness::Some => push_cloud(elements, box_rectangle, size * 4 / 5, cloud),
        Cloudiness::Full => push_cloud(elements, box_rectangle, size, cloud),
    }
    let falling = sky.falling();
    if falling == Falling::Nothing {
        return;
    }
    let base = box_rectangle.y + size * 7 / 10;
    for drop in 0..3 {
        let x = box_rectangle.x + size / 5 + drop * size / 4;
        match falling {
            Falling::Nothing => {}
            Falling::Drizzle => push_solid(
                elements,
                Rect {
                    x,
                    y: base,
                    width: (size / 12).max(1),
                    height: (size / 8).max(1),
                },
                p.forecast_rain.premultiplied(),
                false,
            ),
            Falling::Rain => push_solid(
                elements,
                Rect {
                    x,
                    y: base,
                    width: (size / 12).max(1),
                    height: (size / 4).max(2),
                },
                p.forecast_rain.premultiplied(),
                false,
            ),
            Falling::Snow => push_solid(
                elements,
                Rect {
                    x,
                    y: base + size / 12,
                    width: (size / 8).max(2),
                    height: (size / 8).max(2),
                },
                p.forecast_snow.premultiplied(),
                false,
            ),
            Falling::Storm => {
                if drop != 1 {
                    continue;
                }
                let storm = p.forecast_storm.premultiplied();
                push_solid(
                    elements,
                    Rect {
                        x: box_rectangle.x + size / 2,
                        y: base,
                        width: (size / 8).max(2),
                        height: (size / 6).max(2),
                    },
                    storm,
                    false,
                );
                push_solid(
                    elements,
                    Rect {
                        x: box_rectangle.x + size * 2 / 5,
                        y: base + (size / 6).max(2),
                        width: (size / 8).max(2),
                        height: (size / 6).max(2),
                    },
                    storm,
                    false,
                );
            }
        }
    }
}

/// A cloud: three discs over one base, which is the fewest shapes that still
/// reads as a cloud at fourteen pixels across.
fn push_cloud(
    elements: &mut Vec<SolidSceneElement>,
    box_rectangle: Rect,
    width: i32,
    rgba: [u8; 4],
) {
    let size = box_rectangle.width.min(box_rectangle.height);
    let left = box_rectangle.x + (size - width) / 2;
    let base = box_rectangle.y + size * 2 / 3;
    let radius = (width / 5).max(2);
    for (offset, lift) in [(1, 0), (2, 1), (3, 0)] {
        push_disc(
            elements,
            left + width * offset / 4,
            base - radius * lift,
            radius,
            rgba,
        );
    }
    push_solid(
        elements,
        Rect {
            x: left + width / 8,
            y: base,
            width: width * 3 / 4,
            height: radius,
        },
        rgba,
        false,
    );
}

fn push_disc(elements: &mut Vec<SolidSceneElement>, x: i32, y: i32, radius: i32, rgba: [u8; 4]) {
    let radius = radius.max(1);
    for row in -radius..=radius {
        let half = f64::from(radius * radius - row * row).sqrt().floor() as i32;
        if half <= 0 {
            continue;
        }
        push_solid(
            elements,
            Rect {
                x: x - half,
                y: y + row,
                width: half * 2,
                height: 1,
            },
            rgba,
            false,
        );
    }
}

/// The desktop's own reader of the newest forecast, apart from the lock
/// screen's card: it answers only whether it rains now, and runs only while
/// the desktop draws a background that shows rain.
#[derive(Default)]
struct DesktopWeather {
    worker: Option<CardWorker<Option<bool>>>,
    started: bool,
    raining: bool,
    #[cfg(test)]
    held: Option<bool>,
}

thread_local! {
    static DESKTOP_WEATHER: RefCell<DesktopWeather> = RefCell::new(DesktopWeather::default());
}

/// Whether the newest forecast any program published says it is raining —
/// drizzle, rain, showers or a storm — at the moment it describes as now,
/// read at most once a minute on a worker. No forecast is no rain.
pub(super) fn raining_now() -> bool {
    DESKTOP_WEATHER.with(|cell| {
        let mut weather = cell.borrow_mut();
        #[cfg(test)]
        if let Some(held) = weather.held {
            return held;
        }
        if !weather.started {
            let Some(home) = session_home() else {
                return false;
            };
            let home = home.to_owned();
            weather.started = true;
            weather.worker = CardWorker::start(move || {
                let now = seconds_since_the_epoch();
                let repository_apps = warnings::published_repository_applications();
                read_forecast_source(&home, now, &repository_apps).map(|source| source.raining(now))
            });
        }
        if let Some(read) = weather
            .worker
            .as_mut()
            .and_then(|worker| worker.poll(LOCK_FORECAST_POLL))
        {
            weather.raining = read.unwrap_or(false);
        }
        weather.raining
    })
}

#[cfg(test)]
pub(super) fn hold_desktop_rain(raining: Option<bool>) {
    DESKTOP_WEATHER.with(|cell| cell.borrow_mut().held = raining);
}

impl LockForecastSource {
    /// Whether its present moment — the observation while it is fresh, else
    /// the forecast's now — has rain falling.
    fn raining(&self, now_epoch: i64) -> bool {
        let observation = self.forecast.observed.as_ref().filter(|observation| {
            now_epoch
                .saturating_sub(seconds(observation.at_ms))
                .saturating_abs()
                <= MAX_LOCK_FORECAST_AGE_SECONDS
        });
        let present = observation.unwrap_or(&self.forecast.now);
        matches!(
            LockSky::from_published(present.sky).falling(),
            Falling::Drizzle | Falling::Rain | Falling::Storm
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock_card::{self, Content, Document, Forecast, Hour, Reading, Sky};
    use std::os::unix::fs::symlink;

    fn forecast_document(title: &str, place: &str, now: i64, sky: Sky) -> Document {
        let now_ms = u64::try_from(now).unwrap() * 1000;
        Document {
            schema: lock_card::SCHEMA,
            title: title.into(),
            expires_at_ms: None,
            content: Content::Forecast(Box::new(Forecast {
                place: place.into(),
                stated_at_ms: now_ms,
                utc_offset_seconds: 0,
                now: Reading {
                    at_ms: now_ms,
                    sky,
                    daylight: true,
                    temperature_c: Some(14.0),
                    ..Reading::default()
                },
                observed: None,
                hours: vec![Hour {
                    at_ms: now_ms + 3_600_000,
                    sky,
                    daylight: true,
                    temperature_c: Some(15.0),
                    ..Hour::default()
                }],
                days: Vec::new(),
            })),
        }
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(id, repository)| ((*id).to_owned(), (*repository).to_owned()))
            .collect()
    }

    #[test]
    fn by_repository_lock_forecasts_load_only_listed_repository_and_skip_flat_for_listed_ids() {
        let home = tempfile::tempdir().unwrap();
        let state_home = lock_card_state_home(home.path());
        let root = lock_card::directory(&state_home);
        let now = 1_800_000_000_i64;

        lock_card::publish(
            &state_home,
            "sky-app",
            &forecast_document("Flat Sky", "Old Town", now, Sky::Clear),
        )
        .unwrap();

        // Old `by-app/sky-app/sky-app.json` is never read.
        let old_dir = root.join("by-app/sky-app");
        fs::create_dir_all(&old_dir).unwrap();
        seeddesk_atomic_file::write(
            old_dir.join("sky-app.json"),
            serde_json::to_vec(&forecast_document(
                "Old By-App Sky",
                "Legacy Harbor",
                now,
                Sky::Rain,
            ))
            .unwrap(),
        )
        .unwrap();

        let repo_a_dir = root.join("by-repository/repo-a/sky-app");
        let repo_b_dir = root.join("by-repository/repo-b/sky-app");
        fs::create_dir_all(&repo_a_dir).unwrap();
        fs::create_dir_all(&repo_b_dir).unwrap();
        seeddesk_atomic_file::write(
            repo_a_dir.join("sky-app.json"),
            serde_json::to_vec(&forecast_document(
                "Repo A Sky",
                "North Valley",
                now,
                Sky::Clear,
            ))
            .unwrap(),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            repo_b_dir.join("sky-app.json"),
            serde_json::to_vec(&forecast_document(
                "Repo B Sky",
                "New Harbor",
                now,
                Sky::Rain,
            ))
            .unwrap(),
        )
        .unwrap();

        let source = read_forecast_source(home.path(), now, &pairs(&[("sky-app", "repo-b")]))
            .expect("repo-b forecast");
        assert_eq!(source.title, "Repo B Sky");
        assert_eq!(source.forecast.place, "New Harbor");
        assert!(source.raining(now));

        // Listed id whose repository folder has no card never falls back to the
        // flat file or old `by-app`.
        assert!(read_forecast_source(home.path(), now, &pairs(&[("sky-app", "repo-c")])).is_none());

        // When not listed as sandboxed, the flat file is read (and `by-app` /
        // `by-repository` are ignored).
        let source = read_forecast_source(home.path(), now, &[]).expect("flat forecast");
        assert_eq!(source.title, "Flat Sky");
        assert_eq!(source.forecast.place, "Old Town");
        assert!(!source.raining(now));
    }

    #[test]
    fn by_repository_lock_forecasts_ignore_impersonation_and_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let state_home = lock_card_state_home(home.path());
        let root = lock_card::directory(&state_home);
        let by_repo = root.join("by-repository");
        let repo_a = by_repo.join("repo-a");
        let now = 1_800_000_000_i64;

        // Impersonated filename inside by-repository/repo-a/alpha must be ignored.
        let alpha_dir = repo_a.join("alpha");
        fs::create_dir_all(&alpha_dir).unwrap();
        seeddesk_atomic_file::write(
            alpha_dir.join("other.json"),
            serde_json::to_vec(&forecast_document("Spoofed", "Nowhere", now, Sky::Rain)).unwrap(),
        )
        .unwrap();

        // by-repository/repo-a/stopwatch must be refused.
        let stopwatch_dir = repo_a.join("stopwatch");
        fs::create_dir_all(&stopwatch_dir).unwrap();
        seeddesk_atomic_file::write(
            stopwatch_dir.join("stopwatch.json"),
            serde_json::to_vec(&forecast_document(
                "Shadow Stopwatch",
                "Clock",
                now,
                Sky::Rain,
            ))
            .unwrap(),
        )
        .unwrap();

        // Symlinked repository directory, app directory, and file must all be refused.
        let outside_repo = outside.path().join("linked-repo");
        fs::create_dir_all(outside_repo.join("repo-escape")).unwrap();
        seeddesk_atomic_file::write(
            outside_repo.join("repo-escape/repo-escape.json"),
            serde_json::to_vec(&forecast_document(
                "Escaped Repo",
                "Outside",
                now,
                Sky::Rain,
            ))
            .unwrap(),
        )
        .unwrap();
        symlink(&outside_repo, by_repo.join("linked-repo")).unwrap();

        let linked_dir = outside.path().join("linked-forecast");
        fs::create_dir_all(&linked_dir).unwrap();
        seeddesk_atomic_file::write(
            linked_dir.join("linked-forecast.json"),
            serde_json::to_vec(&forecast_document("Escaped Dir", "Outside", now, Sky::Rain))
                .unwrap(),
        )
        .unwrap();
        symlink(&linked_dir, repo_a.join("linked-forecast")).unwrap();

        let file_link_dir = repo_a.join("file-link");
        fs::create_dir_all(&file_link_dir).unwrap();
        let outside_file = outside.path().join("file-link.json");
        seeddesk_atomic_file::write(
            &outside_file,
            serde_json::to_vec(&forecast_document(
                "Escaped File",
                "Outside",
                now,
                Sky::Rain,
            ))
            .unwrap(),
        )
        .unwrap();
        symlink(&outside_file, file_link_dir.join("file-link.json")).unwrap();

        let bad_listed = pairs(&[
            ("alpha", "repo-a"),
            ("stopwatch", "repo-a"),
            ("repo-escape", "linked-repo"),
            ("linked-forecast", "repo-a"),
            ("file-link", "repo-a"),
        ]);
        assert!(read_forecast_source(home.path(), now, &bad_listed).is_none());

        let good_dir = repo_a.join("good-forecast");
        fs::create_dir_all(&good_dir).unwrap();
        seeddesk_atomic_file::write(
            good_dir.join("good-forecast.json"),
            serde_json::to_vec(&forecast_document("Good", "Clear Valley", now, Sky::Clear))
                .unwrap(),
        )
        .unwrap();
        let mut all_listed = bad_listed;
        all_listed.push(("good-forecast".to_owned(), "repo-a".to_owned()));
        let source = read_forecast_source(home.path(), now, &all_listed)
            .expect("valid by-repository forecast");
        assert_eq!(source.title, "Good");
        assert!(!source.raining(now));

        // Symlinked `by-repository` root itself is rejected.
        let home_2 = tempfile::tempdir().unwrap();
        let root_2 = lock_card::directory(&lock_card_state_home(home_2.path()));
        fs::create_dir_all(&root_2).unwrap();
        symlink(&by_repo, root_2.join("by-repository")).unwrap();
        assert!(read_forecast_source(home_2.path(), now, &all_listed).is_none());
    }
}
