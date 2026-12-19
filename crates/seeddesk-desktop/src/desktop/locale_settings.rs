use super::*;
use seeddesk_core::desktop_protocol::PersistentWriteId;
use seeddesk_locale::{
    Change, Civil, FirstWeekday, HourCycle, Preferences, Region, SaveStatus, SettingsReply,
    SettingsRequest, SETTINGS_VERSION,
};
use seeddesk_ui::appearance::skin;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct TimeSettings {
    pub identity: SurfaceIdentity,
    pub output: usize,
    pub calendar: bool,
    pub selected: usize,
}

#[derive(Default)]
struct LocaleCache {
    preferences: Preferences,
    time: Option<WallClockTime>,
    lines: (String, String),
    /// The time as a column writes it: without the seconds.
    side_time: String,
    clock_samples: Vec<String>,
    /// The longest readings of `side_time`.
    side_time_samples: Vec<String>,
    months: Vec<String>,
    weekdays: Vec<String>,
    calendar: Option<(i32, u8)>,
    weeks: Vec<String>,
    bar_ready: Option<Instant>,
}
thread_local! { static LOCALE: RefCell<LocaleCache> = RefCell::new(LocaleCache::default()); }

pub(super) fn locale_preferences() -> Preferences {
    LOCALE.with(|c| c.borrow().preferences.clone())
}
/// The desktop's own messages. An English key the catalog lacks is its own
/// text, so a user-supplied name passed through stays as it is.
pub(super) static DESKTOP_MESSAGES: seeddesk_locale::messages::Catalog =
    seeddesk_locale::messages::Catalog::new(
        "desktop",
        include_str!("../../catalogs/en.json"),
        include_str!("../../catalogs/de.json"),
    )
    .with_translations(&[
        ("fr", include_str!("../../catalogs/fr.json")),
        ("es", include_str!("../../catalogs/es.json")),
        ("pt_BR", include_str!("../../catalogs/pt_BR.json")),
        ("it", include_str!("../../catalogs/it.json")),
        ("nl", include_str!("../../catalogs/nl.json")),
        ("pl", include_str!("../../catalogs/pl.json")),
        ("ru", include_str!("../../catalogs/ru.json")),
        ("uk", include_str!("../../catalogs/uk.json")),
        ("tr", include_str!("../../catalogs/tr.json")),
        ("zh_CN", include_str!("../../catalogs/zh_CN.json")),
        ("ko", include_str!("../../catalogs/ko.json")),
        ("ja", include_str!("../../catalogs/ja.json")),
    ]);
pub(super) fn catalog_format(
    language: seeddesk_locale::Language,
    key: &str,
    arguments: &[(&str, &str)],
    count: Option<u64>,
) -> Result<String, String> {
    DESKTOP_MESSAGES.format(language, key, arguments, count)
}
pub(super) fn ui_text(text: &str) -> String {
    LOCALE.with(|c| {
        DESKTOP_MESSAGES
            .text_or_key(c.borrow().preferences.language, text)
            .to_owned()
    })
}
pub(super) fn ui_static(text: &'static str) -> &'static str {
    LOCALE.with(|c| DESKTOP_MESSAGES.text_or_key(c.borrow().preferences.language, text))
}
pub(super) fn civil(time: WallClockTime) -> Civil {
    Civil {
        year: time.year,
        month: time.month,
        day: time.day,
        hour: time.hour,
        minute: time.minute,
        second: time.second.min(59),
    }
}

/// Require both state files to be null so a display-only or unreadable single file does not re-seed
/// the region.
pub(super) fn initialize_profile_region(state: &mut DesktopState) -> bool {
    if !state.generation_state.is_null() || !state.persistent_state.is_null() {
        return false;
    }
    let Some(region) = login_environment()
        .time_locale
        .as_deref()
        .and_then(session_region)
    else {
        return false;
    };
    let (Some(home), Some(store)) = (session_home(), desktop_store_path()) else {
        return false;
    };
    let missing = |path| {
        std::fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    };
    if !missing(store) || !missing(seeddesk_locale::presentation::published_path(home)) {
        return false;
    }
    update_persistent_state(state, |p| p.locale.region = Some(region));
    true
}

fn desktop_store_path() -> Option<PathBuf> {
    #[cfg(feature = "fault-injection")]
    if let Some(path) = std::env::var_os("SEEDDESK_TEST_DESKTOP_STATE") {
        return Some(path.into());
    }
    use seeddesk_core::locations::{RuntimeLocations, DESKTOP_STATE_PATH};
    Some(
        RuntimeLocations::from_session()
            .ok()?
            .resolve(DESKTOP_STATE_PATH),
    )
}

/// Match the territory independently of the language. A language on its own
/// cannot distinguish e.g. the UK from the US.
pub(super) fn session_region(locale: &str) -> Option<Region> {
    let mut parts = locale.split(['.', '@']).next()?.split(['_', '-']);
    let language = parts.next()?;
    if !(2..=3).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut territory = parts.next()?;
    if territory.len() == 4 && territory.bytes().all(|b| b.is_ascii_alphabetic()) {
        territory = parts.next()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Region::ALL.into_iter().find(|region| {
        region
            .locale()
            .split_once('_')
            .is_some_and(|(_, code)| territory.eq_ignore_ascii_case(code))
    })
}

/// Must run during event settlement, never inside the painter.
pub(super) fn refresh_locale(state: &DesktopState) {
    let preferences = persistent_state(state).locale.clone();
    publish_locale(&preferences);
    let generation = generation_state(state);
    seeddesk_locale::prepare_language(preferences.language);
    let _ = DESKTOP_MESSAGES.text_or_key(preferences.language, "Clock settings");
    super::raster::adopt_preferred_han(preferences.chinese_characters.shaping_language());
    let viewed = generation.calendar.map(|c| (c.year, c.month));
    let language_changed =
        LOCALE.with(|cache| cache.borrow().preferences.language != preferences.language);
    if language_changed {
        MENU_ITEMS.with(|items| *items.borrow_mut() = None);
        DECLARED_PROGRAMS.with(|items| items.borrow_mut().clear());
    }
    LOCALE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let changed = cache.preferences != preferences || cache.months.is_empty();
        if changed {
            let samples = clock_layout_samples(&preferences);
            let side_samples = side_time_samples(&preferences);
            if !cache.clock_samples.is_empty()
                && (clock_samples_width(&cache.clock_samples) != clock_samples_width(&samples)
                    || side_clock_samples_height(
                        &cache.side_time_samples,
                        &cache.clock_samples,
                        cache.preferences.seconds(),
                    ) != side_clock_samples_height(
                        &side_samples,
                        &samples,
                        preferences.seconds(),
                    ))
            {
                cache.bar_ready = Some(keyboard_now() + Duration::from_millis(500));
                SHELL_BUTTONS.with(|buttons| {
                    buttons.borrow_mut().cancel();
                });
                BAR_BUTTON_PRESS.with(|press| *press.borrow_mut() = None);
            }
            cache.clock_samples = samples;
            cache.side_time_samples = side_samples;
            cache.months = preferences.month_names();
            cache.weekdays = preferences.weekdays();
        }
        if changed || cache.time != generation.clock {
            cache.lines = generation.clock.map_or_else(Default::default, |time| {
                let civil = civil(time);
                let time_label = if preferences == Preferences::default() {
                    format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second)
                } else {
                    preferences.time_label(civil)
                };
                (time_label, preferences.date_label(civil))
            });
            cache.side_time = generation.clock.map_or_else(String::new, |time| {
                side_time_label(&preferences, civil(time))
            });
            cache.time = generation.clock;
        }
        if changed || cache.calendar != viewed {
            cache.weeks = viewed.map_or_else(Vec::new, |(year, month)| {
                let days = calendar_days_from(year, month, preferences.first_day());
                let regional_first = preferences
                    .region
                    .map_or(0, |region| seeddesk_locale::conventions(region).first_day);
                let column = usize::from((regional_first + 7 - preferences.first_day()) % 7);
                (0..6)
                    .map(|row| {
                        days[row * 7 + column].map_or_else(String::new, |day| {
                            preferences
                                .week(Civil {
                                    year: day.year,
                                    month: day.month,
                                    day: day.day,
                                    ..Civil::EXAMPLE
                                })
                                .map_or_else(|_| String::new(), |(_, week)| week.to_string())
                        })
                    })
                    .collect()
            });
            cache.calendar = viewed;
        }
        cache.preferences = preferences;
    });
}
thread_local! {
    /// The preferences last handed to [`LOCALE_PUBLISHER`], so each change
    /// is published once however often the desktop settles.
    static PUBLISHED_LOCALE: RefCell<Option<Preferences>> = const { RefCell::new(None) };
    static LOCALE_PUBLISHER: RefCell<Option<std::sync::mpsc::Sender<Vec<u8>>>> =
        const { RefCell::new(None) };
}

/// Writes preferences to `seeddesk_locale::presentation::published_path` off the drawing thread so
/// apps reload on change instead of polling; skips identical contents so reloads or restarts
/// trigger no write.
fn publish_locale(preferences: &Preferences) {
    if PUBLISHED_LOCALE.with(|published| published.borrow().as_ref() == Some(preferences)) {
        return;
    }
    let Some(home) = session_home() else {
        return;
    };
    PUBLISHED_LOCALE.with(|published| *published.borrow_mut() = Some(preferences.clone()));
    let body = seeddesk_locale::presentation::published_document(preferences);
    LOCALE_PUBLISHER.with(|publisher| {
        let mut publisher = publisher.borrow_mut();
        let body = match publisher.as_ref() {
            Some(sender) => match sender.send(body) {
                Ok(()) => return,
                Err(std::sync::mpsc::SendError(body)) => body,
            },
            None => body,
        };
        let path = seeddesk_locale::presentation::published_path(home);
        let (sender, bodies) = std::sync::mpsc::channel::<Vec<u8>>();
        let started = std::thread::Builder::new()
            .name("locale-publish".into())
            .spawn(move || {
                while let Ok(mut body) = bodies.recv() {
                    while let Ok(newer) = bodies.try_recv() {
                        body = newer;
                    }
                    if let Err(error) = write_published_locale(&path, &body) {
                        eprintln!("Language & Region could not be published: {error}");
                    }
                }
            });
        match started {
            Ok(_) => {
                let _ = sender.send(body);
                *publisher = Some(sender);
            }
            Err(error) => eprintln!("Language & Region could not be published: {error}"),
        }
    });
}

pub(super) fn write_published_locale(path: &std::path::Path, body: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).ok().as_deref() == Some(body) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    seeddesk_atomic_file::write(path, body)
}

pub(super) fn locale_clock_lines(time: WallClockTime) -> (String, String) {
    LOCALE.with(|c| {
        let c = c.borrow();
        if c.time == Some(time) {
            c.lines.clone()
        } else {
            (clock_time_label(time), clock_date_label(time))
        }
    })
}

/// Times on the lock screen and in history omit seconds even when the bar
/// shows them. Keep the fixed readings of profiles without a region.
pub(super) fn short_clock_label(time: WallClockTime) -> String {
    LOCALE.with(|cache| {
        let cache = cache.borrow();
        if cache.preferences.region.is_none() {
            plain_side_time_label(time)
        } else if cache.time == Some(time) {
            cache.side_time.clone()
        } else {
            cache.preferences.display_time(civil(time), false)
        }
    })
}

/// A date outside the bar stays visible without the bar's optional weekday.
pub(super) fn short_date_label(time: WallClockTime) -> String {
    LOCALE.with(|cache| {
        let cache = cache.borrow();
        if cache.preferences.region.is_none() {
            clock_date_label(time)
        } else if cache.time == Some(time)
            && cache.preferences.date()
            && !cache.preferences.weekday()
        {
            cache.lines.1.clone()
        } else {
            cache.preferences.display_date(civil(time))
        }
    })
}

pub(super) fn locale_month_label(year: i32, month: u8) -> String {
    LOCALE.with(|c| {
        c.borrow()
            .months
            .get(usize::from(month.saturating_sub(1)))
            .map_or_else(|| month_label(year, month), |name| format!("{name} {year}"))
    })
}
pub(super) fn locale_weekdays() -> Vec<String> {
    LOCALE.with(|c| {
        let c = c.borrow();
        if c.weekdays.is_empty() {
            CALENDAR_WEEKDAY_NAMES.map(str::to_owned).to_vec()
        } else {
            c.weekdays.clone()
        }
    })
}
pub(super) fn locale_weeks() -> Vec<String> {
    LOCALE.with(|c| c.borrow().weeks.clone())
}
fn clock_layout_samples(preferences: &Preferences) -> Vec<String> {
    // Fonts use tabular digits, so 11/23 across a full week covers max clock and weekday width.
    let sample = civil(CLOCK_LAYOUT_SAMPLE);
    [11, 23]
        .into_iter()
        .map(|hour| preferences.time_label(Civil { hour, ..sample }))
        .chain((21..=27).map(|day| preferences.date_label(Civil { day, ..sample })))
        .collect()
}
fn clock_samples_width(samples: &[String]) -> i32 {
    samples
        .iter()
        .map(|label| text_width(bar_clock_font(), label))
        .max()
        .unwrap_or_else(clock_box_width)
}
pub(super) fn locale_clock_width() -> i32 {
    // Measure the cached formatted samples in the current face and size. No
    // formatter runs in the painter, and clock ticks cannot move bar controls.
    LOCALE.with(|cache| clock_samples_width(&cache.borrow().clock_samples))
}

/// The samples that are readings of the time; the rest are dates.
const CLOCK_TIME_SAMPLES: usize = 2;

/// The time as a column writes it. A column has no room for the seconds beside
/// the minutes, so it shows them as a line that fills with the minute instead
/// ([`side_clock`]).
fn side_time_label(preferences: &Preferences, civil: Civil) -> String {
    preferences.display_time(civil, false)
}

/// The same for a moment no settled event has formatted.
fn plain_side_time_label(time: WallClockTime) -> String {
    format!("{:02}:{:02}", time.hour, time.minute)
}

/// Both day periods with two-digit hours, as [`clock_layout_samples`] has them.
fn side_time_samples(preferences: &Preferences) -> Vec<String> {
    let sample = civil(CLOCK_LAYOUT_SAMPLE);
    [11, 23]
        .into_iter()
        .map(|hour| side_time_label(preferences, Civil { hour, ..sample }))
        .collect()
}

fn side_clock_label_lines(label: &str) -> Vec<String> {
    column_lines(bar_clock_font(), label, side_bar_text_width())
}

/// The space a column's clock keeps between the time, the line of the seconds
/// and the date.
const SIDE_CLOCK_GAP: i32 = 3;

const SIDE_CLOCK_SECONDS_HEIGHT: i32 = 2;

fn side_clock_samples_height(times: &[String], samples: &[String], seconds: bool) -> i32 {
    let rows = |label: &String| side_clock_label_lines(label).len();
    let (times, dates) = if samples.is_empty() {
        (
            rows(&plain_side_time_label(CLOCK_LAYOUT_SAMPLE)),
            rows(&clock_date_label(CLOCK_LAYOUT_SAMPLE)),
        )
    } else {
        let dates = samples.iter().skip(CLOCK_TIME_SAMPLES);
        (
            times.iter().map(rows).max().unwrap_or(0),
            dates.map(rows).max().unwrap_or(0),
        )
    };
    let rows = i32::try_from(times + dates).expect("a clock's line count fits i32");
    let seconds = if seconds {
        SIDE_CLOCK_GAP + SIDE_CLOCK_SECONDS_HEIGHT
    } else {
        0
    };
    let gap = if dates > 0 { SIDE_CLOCK_GAP } else { 0 };
    bar_clock_font().line_height * rows + seconds + gap
}

/// How tall a column's clock is, whatever it reads, so that no tick moves what
/// stands above it.
pub(super) fn side_clock_height() -> i32 {
    LOCALE.with(|cache| {
        let cache = cache.borrow();
        side_clock_samples_height(
            &cache.side_time_samples,
            &cache.clock_samples,
            cache.preferences.seconds(),
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SideClockSeconds {
    pub(super) track: Rect,
    pub(super) filled: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SideClock {
    pub(super) times: Vec<String>,
    pub(super) times_y: i32,
    pub(super) seconds: Option<SideClockSeconds>,
    pub(super) dates: Vec<String>,
    pub(super) dates_y: i32,
}

pub(super) fn side_clock(time: WallClockTime, column: Rect) -> SideClock {
    let font = bar_clock_font();
    let (label, shows_seconds, seconds_width) = LOCALE.with(|cache| {
        let cache = cache.borrow();
        let label = if cache.time == Some(time) {
            cache.side_time.clone()
        } else {
            plain_side_time_label(time)
        };
        // As wide as the longest time it can stand under, so that no tick
        // moves its ends.
        let width = cache
            .side_time_samples
            .iter()
            .chain(std::iter::once(&label))
            .flat_map(|label| side_clock_label_lines(label))
            .map(|line| text_width(font, &line))
            .max()
            .unwrap_or(0);
        (label, cache.preferences.seconds(), width)
    });
    let times = side_clock_label_lines(&label);
    let dates = side_clock_label_lines(&locale_clock_lines(time).1);
    let mut y = column.y
        + font.line_height * i32::try_from(times.len()).expect("a clock's line count fits i32");
    let seconds = shows_seconds.then(|| {
        let track = Rect {
            x: column.x + (column.width - seconds_width) / 2,
            y: y + SIDE_CLOCK_GAP,
            width: seconds_width,
            height: SIDE_CLOCK_SECONDS_HEIGHT,
        };
        y = track.bottom();
        // Empty as a minute begins and full in its last second; a leap second
        // stays full.
        SideClockSeconds {
            track,
            filled: seconds_width * i32::from(time.second.min(59)) / 59,
        }
    });
    SideClock {
        times,
        times_y: column.y,
        seconds,
        dates,
        dates_y: y + SIDE_CLOCK_GAP,
    }
}

/// Tracks persistence separately from live UI application: stored in generation state so pending
/// writes and waiting requests outlive the generation that started them until the writer's receipt
/// arrives.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct LocaleSave {
    /// None while unsaved means an untagged write carries the latest change.
    pending: Option<LocaleWrite>,
    unsaved: bool,
    error: Option<String>,
    /// Settings requests answered once saving settles.
    waiters: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct LocaleWrite {
    request: PersistentWriteId,
    expected: Preferences,
}

/// More requests than this waiting on one save are refused, not held.
const LOCALE_WAITERS: usize = 8;

fn locale_save_status(state: &DesktopState) -> SaveStatus {
    let save = &generation_state(state).locale_save;
    match (&save.pending, &save.error) {
        _ if !save.unsaved => SaveStatus::Saved,
        (None, Some(reason)) => SaveStatus::Failed {
            reason: reason.clone(),
        },
        _ => SaveStatus::Saving,
    }
}

fn locale_settings_reply(state: &DesktopState, request: u64) -> DesktopAction {
    let reply = SettingsReply::Preferences {
        version: SETTINGS_VERSION,
        preferences: persistent_state(state).locale.clone(),
        save: locale_save_status(state),
    };
    json_service_reply(request, reply)
}

/// Write the standing locale preferences with a tag only their own receipt
/// settles. One response writes once: the tag also covers the change that
/// made the write necessary.
fn save_locale(state: &mut DesktopState) -> DesktopAction {
    let request = PersistentWriteId::allocate();
    let expected = persistent_state(state).locale.clone();
    update_generation_state(state, |generation| {
        let save = &mut generation.locale_save;
        save.pending = Some(LocaleWrite { request, expected });
        save.unsaved = true;
        save.error = None;
    });
    DesktopAction::SavePersistentState {
        request: Some(request),
    }
}

fn change_locale(state: &mut DesktopState, change: Change) -> DesktopAction {
    let before = persistent_state(state).locale.clone();
    update_persistent_state(state, |p| p.locale.apply(change));
    refresh_locale(state);
    if persistent_state(state).locale == before {
        DesktopAction::None
    } else {
        save_locale(state)
    }
}

/// A change made outside a service request, such as the clock's own menu,
/// is written by the ordinary untagged save its response makes. Its receipt
/// settles the record as any receipt carrying the standing preferences does.
pub(super) fn note_untagged_locale_change(state: &mut DesktopState, before: &Preferences) {
    if persistent_state(state).locale != *before {
        update_generation_state(state, |generation| {
            let save = &mut generation.locale_save;
            save.pending = None;
            save.unsaved = true;
            save.error = None;
        });
    }
}

/// Ignore mismatched receipts while a tagged write is pending; when untagged, any receipt matching
/// current preferences settles it.
pub(super) fn locale_preferences_saved(
    state: &mut DesktopState,
    request: Option<PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
) -> DesktopAction {
    let save = &generation_state(state).locale_save;
    if !save.unsaved {
        return DesktopAction::None;
    }
    if save
        .pending
        .as_ref()
        .is_some_and(|pending| request != Some(pending.request))
    {
        return DesktopAction::None;
    }
    let Ok(saved) = serde_json::from_value::<PersistentState>(saved.clone()) else {
        return DesktopAction::None;
    };
    if saved.locale != persistent_state(state).locale {
        return DesktopAction::None;
    }
    let mut waiters = Vec::new();
    update_generation_state(state, |generation| {
        let save = &mut generation.locale_save;
        save.pending = None;
        save.unsaved = error.is_some();
        save.error = error.map(str::to_owned);
        waiters = std::mem::take(&mut save.waiters);
    });
    desktop_actions(
        waiters
            .into_iter()
            .map(|request| locale_settings_reply(state, request)),
    )
}

fn wait_for_locale_save(
    state: &mut DesktopState,
    request: u64,
    save: DesktopAction,
) -> DesktopAction {
    if !generation_state(state).locale_save.unsaved {
        return desktop_actions([save, locale_settings_reply(state, request)]);
    }
    update_generation_state(state, |generation| {
        generation.locale_save.waiters.push(request)
    });
    save
}

fn handle_locale_settings(
    state: &mut DesktopState,
    request: u64,
    call: SettingsRequest,
) -> DesktopAction {
    let save = &generation_state(state).locale_save;
    let busy = save.waiters.len() >= LOCALE_WAITERS;
    let failed_or_untagged = save.unsaved && save.pending.is_none();
    match call {
        SettingsRequest::Query { .. } => locale_settings_reply(state, request),
        _ if busy => json_service_reply(
            request,
            SettingsReply::Unavailable {
                version: SETTINGS_VERSION,
                reason: "SeedDesk is still saving earlier changes. Wait a moment, then try again."
                    .into(),
            },
        ),
        SettingsRequest::Set { change, .. } => {
            let mut action = change_locale(state, change);
            // Re-selecting the current value after a failed save retries the write.
            if action == DesktopAction::None && failed_or_untagged {
                action = save_locale(state);
            }
            wait_for_locale_save(state, request, action)
        }
        SettingsRequest::Retry { .. } => {
            let action = if failed_or_untagged {
                save_locale(state)
            } else {
                DesktopAction::None
            };
            wait_for_locale_save(state, request, action)
        }
    }
}

pub(super) fn handle_locale_service(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    if !descriptor && application_id == SETTINGS_APPLICATION_ID {
        if let Ok(call) = serde_json::from_slice::<SettingsRequest>(body) {
            let (SettingsRequest::Query { service, version }
            | SettingsRequest::Set {
                service, version, ..
            }
            | SettingsRequest::Retry { service, version }) = &call;
            if service == "locale" && *version == SETTINGS_VERSION {
                return handle_locale_settings(state, request, call);
            }
        }
    }
    let mut save = DesktopAction::None;
    let reply = match serde_json::from_slice::<seeddesk_locale::Request>(body) {
        Ok(call) if !descriptor && call.service == "locale" && call.version == 1 && (call.change.is_none() || application_id == SETTINGS_APPLICATION_ID) => {
            if let Some(change) = call.change {
                save = change_locale(state, change);
            }
            seeddesk_locale::Reply::Preferences { version: 1, preferences: persistent_state(state).locale.clone() }
        }
        _ => seeddesk_locale::Reply::Unavailable { version: 1, reason: "SeedDesk could not accept this settings request. Close and reopen the application, then try again.".into() },
    };
    desktop_actions([json_service_reply(request, reply), save])
}

pub(super) fn time_settings_layout(
    state: &DesktopState,
) -> Option<(TimeSettings, Rect, Vec<Rect>)> {
    let settings = generation_state(state).time_settings?;
    let output = *shell_outputs(state).get(settings.output)?;
    if !output.shows_bar() {
        return None;
    }
    let count = time_settings_rows(settings.calendar);
    let area = clear_of_bar(output);
    let width = 380.min(area.width - 16);
    let row_height = ((area.height - 68) / count).clamp(body_font().line_height + 2, 30);
    let height = 68 + count * row_height;
    if width < 240 || height > area.height {
        return None;
    }
    let panel = panel_on_bar(
        output,
        width,
        height,
        PanelAlong::End(output.edge.end(output.rectangle) - 8),
    );
    let rows = (0..count)
        .map(|row| Rect {
            x: panel.x + 10,
            y: panel.y + 58 + row * row_height,
            width: panel.width - 20,
            height: row_height - 2,
        })
        .collect();
    Some((settings, panel, rows))
}
/// How many rows a panel offers. `time_settings_labels` writes exactly this
/// many, and the layout, the pointer, the keyboard and the row actions all
/// count from here instead of each repeating the number.
const fn time_settings_rows(calendar: bool) -> i32 {
    if calendar {
        10
    } else {
        9
    }
}
fn mark(label: &str, chosen: bool) -> String {
    format!("{} {}", if chosen { "●" } else { "○" }, ui_text(label))
}
/// Use square symbols rather than ballot-box glyphs because ballot-box is missing from serif fonts
/// and triggers fallback.
fn toggle(label: &str, on: bool) -> String {
    format!("{} {}", if on { "■" } else { "□" }, ui_text(label))
}
pub(super) fn time_settings_labels(calendar: bool) -> Vec<String> {
    let p = locale_preferences();
    if calendar {
        let mut rows = vec![mark("Use regional default", p.first_weekday.is_none())];
        for (index, name) in [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ]
        .into_iter()
        .enumerate()
        {
            rows.push(mark(
                name,
                p.first_weekday
                    .is_some_and(|d| usize::from(d.index()) == index),
            ));
        }
        rows.push(toggle("Show week numbers", p.week_numbers()));
        rows.push(ui_text("Close"));
        rows
    } else {
        vec![
            mark("Use regional default", p.hour_cycle.is_none()),
            mark("12-hour clock", p.hour_cycle == Some(HourCycle::Twelve)),
            mark("24-hour clock", p.hour_cycle == Some(HourCycle::TwentyFour)),
            mark("Show seconds", p.seconds()),
            mark("Show date", p.date()),
            mark("Show weekday", p.weekday()),
            ui_text("Reset date and time details to regional defaults"),
            ui_text("Date and time..."),
            ui_text("Close"),
        ]
    }
}
pub(super) fn open_time_settings(state: &mut DesktopState, output: usize, calendar: bool) {
    update_generation_state(state, |g| {
        g.time_settings = Some(TimeSettings {
            identity: SurfaceIdentity::new(),
            output,
            calendar,
            selected: 0,
        });
        g.calendar = None;
        g.menu_output = None;
        g.bar_menu = None;
    });
}
pub(super) fn activate_time_setting(state: &mut DesktopState, row: usize) -> DesktopAction {
    let Some(settings) = generation_state(state).time_settings else {
        return DesktopAction::None;
    };
    let Ok(count) = usize::try_from(time_settings_rows(settings.calendar)) else {
        return DesktopAction::None;
    };
    if row >= count {
        return DesktopAction::None;
    }
    update_generation_state(state, |g| {
        if let Some(settings) = &mut g.time_settings {
            settings.selected = row;
        }
    });
    let p = persistent_state(state).locale.clone();
    let before = p.clone();
    let change = if settings.calendar {
        match row {
            0 => Some(Change::FirstWeekday(None)),
            1..=7 => Some(Change::FirstWeekday(Some(FirstWeekday::ALL[row - 1]))),
            8 => Some(Change::ShowWeekNumbers(Some(!p.week_numbers()))),
            _ => None,
        }
    } else {
        match row {
            0 => Some(Change::HourCycle(None)),
            1 => Some(Change::HourCycle(Some(HourCycle::Twelve))),
            2 => Some(Change::HourCycle(Some(HourCycle::TwentyFour))),
            3 => Some(Change::ShowSeconds(Some(!p.seconds()))),
            4 => Some(Change::ShowDate(Some(!p.date()))),
            5 => Some(Change::ShowWeekday(Some(!p.weekday()))),
            6 => {
                update_persistent_state(state, |p| {
                    p.locale.show_seconds = None;
                    p.locale.show_date = None;
                    p.locale.show_weekday = None;
                });
                None
            }
            _ => None,
        }
    };
    if let Some(change) = change {
        update_persistent_state(state, |p| p.locale.apply(change));
    }
    note_untagged_locale_change(state, &before);
    if row == count - 1 {
        update_generation_state(state, |g| g.time_settings = None);
    }
    if !settings.calendar && row == 7 {
        update_generation_state(state, |g| g.time_settings = None);
        return activation::reach_application(
            state,
            SETTINGS_APPLICATION_ID,
            Some(activation::SECTION_TIME),
            None,
        );
    }
    refresh_locale(state);
    DesktopAction::None
}
pub(super) fn time_settings_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let (settings, _, rows) = time_settings_layout(state)?;
    if key.broker_owned || key.modifiers.logo || matches!(key.evdev_code, 125 | 126) {
        return None;
    }
    if key.state != ShortcutKeyState::Pressed {
        return Some((DesktopAction::None, true));
    }
    match key.evdev_code {
        1 => update_generation_state(state, |g| g.time_settings = None),
        15 | 108 | 106 => update_generation_state(state, |g| {
            if let Some(s) = &mut g.time_settings {
                s.selected = if key.evdev_code == 15 && key.modifiers.shift {
                    (settings.selected + rows.len() - 1) % rows.len()
                } else {
                    (settings.selected + 1) % rows.len()
                };
            }
        }),
        103 | 105 => update_generation_state(state, |g| {
            if let Some(s) = &mut g.time_settings {
                s.selected = (settings.selected + rows.len() - 1) % rows.len();
            }
        }),
        28 | 57 => return Some((activate_time_setting(state, settings.selected), true)),
        _ => {}
    }
    Some((DesktopAction::None, true))
}
pub(super) const TIME_SETTINGS_DRAW: WidgetSite = widget_site!(Draw);
pub(super) fn time_settings_preview(state: &DesktopState, calendar: bool) -> String {
    if calendar {
        ui_text(
            if locale_preferences().region == Some(seeddesk_locale::Region::UnitedStates) {
                "US weeks (Sunday; January 1 is in week 1)"
            } else {
                "ISO weeks (Monday; at least four days)"
            },
        )
    } else {
        generation_state(state)
            .clock
            .map(locale_clock_lines)
            .map_or_else(String::new, |(t, d)| format!("{t}  {d}"))
    }
}
pub(super) fn push_time_settings(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    with_text: bool,
) {
    let Some((settings, panel, rows)) = time_settings_layout(state) else {
        return;
    };
    let grid = OutputGrid::of(state, settings.output);
    let theme = shell_theme();
    skin::popup(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(panel),
        &panel_look(),
    );
    if with_text {
        push_button_label(
            elements,
            grid,
            &ui_text(if settings.calendar {
                "Calendar settings"
            } else {
                "Clock settings"
            }),
            Rect {
                height: 28,
                ..panel
            },
            text_rgba(),
        );
        let preview = time_settings_preview(state, settings.calendar);
        push_button_label(
            elements,
            grid,
            &preview,
            Rect {
                y: panel.y + 28,
                height: 26,
                ..panel
            },
            text_rgba(),
        );
    }
    for (index, (row, label)) in rows
        .iter()
        .zip(time_settings_labels(settings.calendar))
        .enumerate()
    {
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*row),
            &toggle_button_look(),
            skin::State::REST.hovered(row.contains(state.pointer) || settings.selected == index),
        );
        if with_text {
            push_button_label(elements, grid, &label, *row, text_rgba());
        }
    }
}

const LOCALE_ENVIRONMENT: [(&str, &str); 10] = [
    ("SEEDDESK_LOCALE_PREFERENCES", "locale-preferences"),
    ("SEEDDESK_LANGUAGE", "locale-language"),
    ("SEEDDESK_REGION", "locale-region"),
    // The day a calendar's weeks begin on: the region's, or the one the
    // person chose over it. An app's calendar has no ICU of its own to ask.
    ("SEEDDESK_FIRST_WEEKDAY", "locale-first-weekday"),
    ("LANGUAGE", "locale-language"),
    ("LC_MESSAGES", "locale-messages"),
    ("LC_TIME", "locale-formats"),
    ("LC_NUMERIC", "locale-formats"),
    ("LC_MONETARY", "locale-formats"),
    ("LC_MEASUREMENT", "locale-formats"),
];
pub(super) fn locale_environment() -> impl Iterator<Item = (String, ApplicationValue)> {
    LOCALE_ENVIRONMENT.into_iter().map(|(name, parameter)| {
        (
            name.into(),
            ApplicationValue::OptionalLaunchParameter {
                name: parameter.into(),
                prefix: String::new(),
                suffix: String::new(),
            },
        )
    })
}
pub(super) fn add_locale_launch_parameters(parameters: &mut BTreeMap<String, Vec<u8>>) {
    let preferences = locale_preferences();
    let mut launch = preferences.clone();
    launch.carried.clear();
    parameters.insert(
        "locale-preferences".into(),
        serde_json::to_vec(&seeddesk_locale::Reply::Preferences {
            version: 1,
            preferences: launch,
        })
        .expect("known locale launch snapshot"),
    );
    if preferences.language_selected
        || preferences.language != seeddesk_locale::Language::English
        || preferences.region.is_some()
    {
        parameters.insert(
            "locale-language".into(),
            preferences.language.tag().as_bytes().to_vec(),
        );
        parameters.insert(
            "locale-messages".into(),
            preferences.language.messages_locale().as_bytes().to_vec(),
        );
    }
    if let Some(region) = preferences.region {
        parameters.insert("locale-region".into(), region.tag().as_bytes().to_vec());
        parameters.insert(
            "locale-formats".into(),
            format!("{}.UTF-8", region.locale()).into_bytes(),
        );
    }
    // An untouched profile's week begins on Monday, which is what an app
    // told nothing assumes, so it is told nothing.
    if preferences.region.is_some() || preferences.first_weekday.is_some() {
        let first = FirstWeekday::ALL[usize::from(preferences.first_day()) % 7];
        if let Ok(serde_json::Value::String(word)) = serde_json::to_value(first) {
            parameters.insert("locale-first-weekday".into(), word.into_bytes());
        }
    }
}

pub(super) fn calendar_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let calendar = calendar_state(state)?;
    if key.broker_owned || key.modifiers.logo || matches!(key.evdev_code, 125 | 126) {
        return None;
    }
    if key.state != ShortcutKeyState::Pressed {
        return Some((DesktopAction::None, true));
    }
    let mut focus = generation_state(state).calendar_focus;
    let mut step = None;
    match key.evdev_code {
        1 => update_generation_state(state, |g| g.calendar = None),
        15 => {
            focus = if key.modifiers.shift {
                (focus + 2) % 3
            } else {
                (focus + 1) % 3
            };
            update_generation_state(state, |g| g.calendar_focus = focus);
        }
        105 | 104 => step = Some(false),
        106 | 109 => step = Some(true),
        28 | 57 => match focus {
            0 => step = Some(false),
            1 => step = Some(true),
            _ => open_time_settings(state, calendar.output, true),
        },
        _ => {}
    }
    if let Some((year, month)) =
        step.and_then(|forward| stepped_month(calendar.year, calendar.month, forward))
    {
        update_generation_state(state, |g| {
            g.calendar = Some(Calendar {
                year,
                month,
                ..calendar
            });
            g.calendar_follows_today = false;
        });
    }
    Some((DesktopAction::None, true))
}

pub(super) fn ui_format(key: &str, arguments: &[(&str, &str)]) -> String {
    let language = LOCALE.with(|c| c.borrow().preferences.language);
    catalog_format(language, key, arguments, None).expect("catalog interpolation")
}
pub(super) fn ui_count(key: &str, count: u64) -> String {
    let language = LOCALE.with(|c| c.borrow().preferences.language);
    catalog_format(language, key, &[("count", &count.to_string())], Some(count))
        .expect("catalog plural")
}
/// An app owns its presentation metadata; selecting it reads only the cached
/// interface language, never a service or the filesystem while painting.
pub(super) fn catalog_title(app: &CatalogApplication) -> String {
    LOCALE.with(|cache| {
        app.display_title(cache.borrow().preferences.language.tag())
            .to_owned()
    })
}

pub(super) fn catalog_description(app: &CatalogApplication) -> String {
    LOCALE.with(|cache| {
        app.display_description(cache.borrow().preferences.language.tag())
            .to_owned()
    })
}

pub(super) fn catalog_search(app: &CatalogApplication) -> String {
    LOCALE.with(|cache| app.search_text(cache.borrow().preferences.language.tag()))
}

pub(super) fn catalog_place_title(place: &RepositoryPlace) -> String {
    LOCALE.with(|cache| {
        place
            .display_title(cache.borrow().preferences.language.tag())
            .to_owned()
    })
}

pub(super) fn catalog_place_search(place: &RepositoryPlace) -> String {
    LOCALE.with(|cache| place.search_text(cache.borrow().preferences.language.tag()))
}

/// A profile can widen the clock and displace neighboring bar controls. The
/// newly occupied strip is visibly inactive for one monotonic settling period.
pub(super) fn locale_bar_wait() -> Option<Duration> {
    LOCALE.with(|c| {
        c.borrow()
            .bar_ready
            .and_then(|ready| ready.checked_duration_since(keyboard_now()))
            .filter(|d| !d.is_zero())
    })
}
#[cfg(test)]
pub(super) fn forget_locale_cache() {
    LOCALE.with(|cache| *cache.borrow_mut() = LocaleCache::default());
    MENU_ITEMS.with(|items| *items.borrow_mut() = None);
    DECLARED_PROGRAMS.with(|items| items.borrow_mut().clear());
}
