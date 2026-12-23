//! The person's display formats, read by the shell or a background session
//! and refreshed away from painters. Files, identifiers and protocols keep
//! their fixed forms.
pub use seeddesk_locale::messages::untranslated;
pub use seeddesk_locale::presentation::{
    initialize, layout_direction, preferences, preferences_available, with_layout_direction,
    with_preferences,
};
pub use seeddesk_locale::shared_translation;
pub use seeddesk_locale::{
    formatting::DateStyle,
    messages::{Catalog, OwnedMessage},
    Civil, FirstWeekday, HourCycle, Language, LayoutDirection, Preferences, Region,
};
use std::time::{Duration, Instant};

pub fn text(catalog: &'static Catalog, key: &str) -> &'static str {
    catalog.static_text(preferences().language, key)
}
pub fn format_message(
    catalog: &Catalog,
    key: &str,
    arguments: &[(&str, &str)],
    count: Option<u64>,
) -> Result<String, String> {
    catalog.format(preferences().language, key, arguments, count)
}
pub fn plural_message(
    catalog: &Catalog,
    key: &str,
    count: u64,
    arguments: &[(&str, &str)],
) -> Result<String, String> {
    catalog.plural(preferences().language, key, count, arguments)
}

pub fn render_message(message: &OwnedMessage) -> Result<String, String> {
    message.render(preferences().language)
}

pub fn number_text(ascii: &str, grouping: bool) -> String {
    if let Some((mantissa, exponent)) = ascii.split_once(['e', 'E']) {
        return format!(
            "{}e{exponent}",
            preferences().number_text(mantissa, grouping)
        );
    }
    preferences().number_text(ascii, grouping)
}
pub fn decimal(value: impl Into<f64>, places: usize) -> String {
    preferences().decimal(value.into(), places)
}
pub fn signed_decimal(value: impl Into<f64>, places: usize) -> String {
    number_text(
        &format!("{:+.places$}", value.into(), places = places.min(100)),
        preferences().region.is_some(),
    )
}
pub fn decimal_mark() -> char {
    number_text("1.1", false).chars().nth(1).unwrap_or('.')
}
pub fn integer(value: impl std::fmt::Display) -> String {
    let p = preferences();
    p.number_text(&value.to_string(), p.region.is_some())
}

pub use seeddesk_app_storage::formatting::{binary_size, size, size_fixed};

pub fn civil(value: crate::localtime::Civil) -> Option<Civil> {
    Some(Civil {
        year: value.year.try_into().ok()?,
        month: value.month.try_into().ok()?,
        day: value.day.try_into().ok()?,
        hour: value.hour.try_into().ok()?,
        minute: value.minute.try_into().ok()?,
        second: 0,
    })
}
pub fn date(value: crate::localtime::Civil) -> String {
    civil(value).map_or_else(|| "—".into(), |value| preferences().display_date(value))
}
pub fn time(value: crate::localtime::Civil) -> String {
    civil(value).map_or_else(
        || "—".into(),
        |value| preferences().display_time(value, false),
    )
}
pub fn date_time(value: crate::localtime::Civil) -> String {
    format!("{} {}", date(value), time(value))
}

/// Display a fixed ISO civil timestamp from metadata without changing its storage.
/// Unknown metadata is carried through verbatim, and seconds remain visible.
pub fn iso_date_time(text: &str) -> String {
    let Ok(value) = Civil::parse(&text.replacen('T', " ", 1)) else {
        return text.to_owned();
    };
    let p = preferences();
    format!("{} {}", p.display_date(value), p.display_time(value, true))
}
pub fn named_date(value: crate::localtime::Civil, style: DateStyle) -> String {
    let p = preferences();
    // An untouched profile retains the compact labels existing apps used.
    if p.region.is_none() && p.language == seeddesk_locale::Language::English {
        let month = value.month.saturating_sub(1).min(11) as usize;
        let day =
            crate::localtime::days_from_civil(value.year, value.month, value.day).unwrap_or(0);
        let weekday = (day + 3).rem_euclid(7) as usize;
        let short = crate::localtime::MONTH_ABBREVIATIONS[month];
        return match style {
            DateStyle::Weekday => crate::localtime::WEEKDAY_ABBREVIATIONS[weekday].into(),
            DateStyle::FullWeekday => crate::localtime::WEEKDAY_NAMES[weekday].into(),
            DateStyle::DayMonth => format!("{} {short}", value.day),
            DateStyle::DayMonthYear => format!("{} {short} {}", value.day, value.year),
            DateStyle::MonthYear => format!("{short} {}", value.year),
            DateStyle::Month => crate::localtime::MONTH_NAMES[month].into(),
            DateStyle::ShortMonth => short.into(),
            DateStyle::LongDate => format!(
                "{}, {} {} {}",
                crate::localtime::WEEKDAY_NAMES[weekday],
                value.day,
                crate::localtime::MONTH_NAMES[month],
                value.year
            ),
        };
    }
    civil(value).map_or_else(
        || "—".into(),
        |value| preferences().named_date(value, style),
    )
}
/// Monday is zero, matching the shared calendar arithmetic.
pub fn first_weekday() -> u8 {
    preferences().first_day()
}

fn read_preferences() -> Option<Preferences> {
    let body = serde_json::to_vec(&seeddesk_locale::Request {
        service: "locale".into(),
        version: 1,
        change: None,
    })
    .ok()?;
    let answer = crate::desktop_service::call(&body).ok()?;
    seeddesk_locale::presentation::decode_preferences(&answer)
}

pub struct Session {
    session: seeddesk_locale::presentation::Session,
    /// Set when the desktop published changed preferences, for the next
    /// [`Session::poll`] to read them; only a session on a loop has one.
    published: Option<std::rc::Rc<std::cell::Cell<bool>>>,
}
impl Session {
    /// A session reading the preferences every two seconds, for an owner
    /// whose loop it cannot wake ([`Session::on_loop`] reads only when they
    /// change).
    pub fn new(now: Instant) -> Self {
        Self {
            session: seeddesk_locale::presentation::Session::new(now, read_preferences),
            published: None,
        }
    }
    /// Watches published_path on handle's loop, waking it after each reload on change.
    /// Falls back to 2-second polling if HOME is unset or the watcher fails.
    pub fn on_loop<D: 'static>(now: Instant, handle: &calloop::LoopHandle<'static, D>) -> Self {
        std::env::var_os("HOME")
            .ok_or_else(|| std::io::Error::other("there is no home directory"))
            .and_then(|home| {
                Self::following(
                    now,
                    handle,
                    &seeddesk_locale::presentation::published_path(home),
                    read_preferences,
                )
            })
            .unwrap_or_else(|error| {
                eprintln!("Language & Region changes are read every two seconds instead: {error}");
                Self::new(now)
            })
    }
    fn following<D: 'static>(
        now: Instant,
        handle: &calloop::LoopHandle<'static, D>,
        published: &std::path::Path,
        reader: impl Fn() -> Option<Preferences> + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let (read, finished) = calloop::ping::make_ping()?;
        handle
            .insert_source(finished, |(), (), _| {})
            .map_err(|error| std::io::Error::other(error.error))?;
        let watcher = crate::watch::Watcher::new()?;
        watcher.file(published)?;
        let changed = std::rc::Rc::new(std::cell::Cell::new(false));
        let noticed = std::rc::Rc::clone(&changed);
        watcher.on_loop(handle, move |_, _| noticed.set(true))?;
        Ok(Self {
            session: seeddesk_locale::presentation::Session::on_request(
                now,
                reader,
                std::sync::Arc::new(move || read.ping()),
            ),
            published: Some(changed),
        })
    }
    pub fn wait(&self, now: Instant) -> Duration {
        self.session.wait(now)
    }
    /// How long until the session has something to do on its own; nothing
    /// while it waits for the desktop to publish a change.
    pub fn next_wait(&self, now: Instant) -> Option<Duration> {
        self.session.next_wait(now)
    }
    pub fn poll(&mut self, now: Instant) -> bool {
        if self
            .published
            .as_ref()
            .is_some_and(|published| published.take())
        {
            self.session.request(now);
        }
        self.session.poll(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_on_a_loop_reads_again_only_when_the_desktop_publishes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let directory = crate::test_scratch_directory("regional", "published");
        let published = seeddesk_locale::presentation::published_path(&directory);
        std::fs::create_dir_all(published.parent().unwrap()).unwrap();
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&reads);
        let mut session = Session::following(
            Instant::now(),
            &event_loop.handle(),
            &published,
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                None
            },
        )
        .unwrap();
        let mut turn = |session: &mut Session| {
            event_loop
                .dispatch(Some(Duration::from_secs(30)), &mut ())
                .unwrap();
            session.poll(Instant::now());
        };
        session.poll(Instant::now());
        turn(&mut session);
        assert_eq!(reads.load(Ordering::SeqCst), 1, "the first read");
        assert_eq!(
            session.next_wait(Instant::now()),
            None,
            "nothing until a change"
        );

        seeddesk_atomic_file::write(
            &published,
            seeddesk_locale::presentation::published_document(&Preferences::default()),
        )
        .unwrap();
        // Directory watch wakes on the atomic-replace temp file before the published file and
        // finished read; run up to 16 event turns until reads reaches 2.
        for _ in 0..16 {
            if reads.load(Ordering::SeqCst) == 2 {
                break;
            }
            turn(&mut session);
        }
        assert_eq!(reads.load(Ordering::SeqCst), 2, "read again once published");
        assert_eq!(session.next_wait(Instant::now()), None);
        event_loop.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        session.poll(Instant::now());
        assert_eq!(
            reads.load(Ordering::SeqCst),
            2,
            "one read for one publication"
        );
        crate::remove_test_scratch(&directory);
    }
    #[test]
    fn component_message_helpers_follow_the_shared_language_context() {
        static CATALOG: Catalog = Catalog::new(
            "app",
            r#"{"open":"Open","status":"Saved {path}","items":{"one":"{count} item","other":"{count} items"}}"#,
            r#"{"open":"Öffnen","status":"{path} gespeichert","items":{"one":"{count} Eintrag","other":"{count} Einträge"}}"#,
        );
        CATALOG.validate().unwrap();
        let german = Preferences {
            language: Language::German,
            ..Preferences::default()
        };
        with_preferences(&german, || {
            assert_eq!(seeddesk_locale::presentation::preferences(), german);
            assert_eq!(text(&CATALOG, "open"), "Öffnen");
            let retained = OwnedMessage::new(&CATALOG, "status", &[("path", "{path}")], None);
            assert_eq!(render_message(&retained).unwrap(), "{path} gespeichert");
            assert_eq!(
                format_message(&CATALOG, "status", &[("path", "Open/{opaque}.txt")], None).unwrap(),
                "Open/{opaque}.txt gespeichert"
            );
            assert_eq!(
                plural_message(&CATALOG, "items", 2, &[("count", "2")]).unwrap(),
                "2 Einträge"
            );
            with_preferences(&Preferences::default(), || {
                assert_eq!(text(&CATALOG, "open"), "Open")
            });
            assert_eq!(text(&CATALOG, "open"), "Öffnen");
        });
    }
    #[test]
    fn app_helpers_share_the_region_and_keep_machine_formats_fixed() {
        let p = Preferences {
            region: Some(Region::Germany),
            first_weekday: Some(FirstWeekday::Sunday),
            hour_cycle: Some(HourCycle::Twelve),
            ..Preferences::default()
        };
        with_preferences(&p, || {
            assert_eq!(size(1500), "1,5 kB");
            assert_eq!(binary_size(1536 * 1024), "1,5 MiB");
            assert_eq!(decimal(1234.5, 2), "1.234,50");
            assert_eq!(integer(u64::MAX), "18.446.744.073.709.551.615");
            let value = crate::localtime::civil(0, 0);
            assert_eq!(date(value), "01.01.1970");
            assert!(time(value).contains("12:00"));
            assert_eq!(first_weekday(), 6);
            assert_eq!(crate::localtime::write_civil(value), "1970-01-01 00:00");
            assert_eq!(size_fixed(1500, false), "1.5 kB");
            let stored = "2026-10-04T13:49:05";
            let shown = iso_date_time(stored);
            assert!(shown.starts_with("04.10.2026 "), "{shown}");
            assert!(shown.contains("1:49:05"), "{shown}");
            assert_eq!(iso_date_time("unknown date"), "unknown date");
            assert_eq!(stored, "2026-10-04T13:49:05");
            with_preferences(&Preferences::default(), || {
                assert_eq!(decimal(1.5, 1), "1.5")
            });
            assert_eq!(decimal(1.5, 1), "1,5");
        });
    }
}
