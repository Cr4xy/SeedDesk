//! The Date & Time page: the machine's clock, its time zone and whether it is
//! kept in step automatically, through systemd's timedated.

use crate::pages::time::{
    service::{Status, TimeService},
    timezone::{self, CivilResolution},
};
use seeddesk_app_widgets::date_picker::{Kind, Weekday, Words};
use seeddesk_control_ui::{Action, Model, Row, View};
use seeddesk_locale::{Civil, Preferences};
#[cfg(not(test))]
use seeddesk_locale::{Reply, Request};
use std::time::Duration;

/// How often the clock on the page moves.
const TICK: Duration = Duration::from_secs(2);
/// How many of those moves pass between two readings of the time service.
const TICKS_PER_READING: u32 = 15;
/// How often a time service that did not answer is asked again.
const RETRY: Duration = Duration::from_secs(10);

#[cfg(test)]
type LookupProvider = fn(&str) -> Result<timezone::Snapshot, crate::service_locale::DeferredText>;

pub struct Settings {
    /// What SeedDesk said the person's language and formats are, asked for
    /// on every refresh.
    pub(crate) preferences: Preferences,
    presentation_at_read: Option<Preferences>,
    #[cfg(test)]
    pub(crate) service_path: Option<std::path::PathBuf>,
    status: Option<Status>,
    /// The connection the last reading was answered on, for the next one.
    connection: Option<TimeService>,
    #[cfg(test)]
    pub(crate) connected: std::cell::Cell<u32>,
    /// Moves of the clock left before the time service is read again.
    ticks: u32,
    /// The machine's clock: the one the time service reports, without asking it.
    now: fn() -> Option<i64>,
    shown: timezone::Shown,
    zones: Vec<String>,
    selected: String,
    /// A separately labelled read-only snapshot; selecting or applying a zone
    /// never silently changes which zone or instant this result represents.
    pub lookup: Option<timezone::Snapshot>,
    #[cfg(test)]
    lookup_provider: Option<LookupProvider>,
    search: String,
    manual: String,
    pending: Option<(Civil, String, i64, i64)>,
    error: Option<crate::service_locale::DeferredText>,
    /// `error` says the settings could not be read, so reading them ends it.
    unread: bool,
}
impl Settings {
    pub fn new() -> Self {
        Self {
            preferences: Preferences::default(),
            presentation_at_read: None,
            #[cfg(test)]
            service_path: None,
            status: None,
            connection: None,
            #[cfg(test)]
            connected: std::cell::Cell::new(0),
            ticks: 0,
            now: timezone::now,
            shown: timezone::Shown::default(),
            zones: Vec::new(),
            selected: String::new(),
            lookup: None,
            #[cfg(test)]
            lookup_provider: None,
            search: String::new(),
            manual: String::new(),
            pending: None,
            error: None,
            unread: false,
        }
    }
    fn service(&self) -> Result<TimeService, crate::service_locale::DeferredText> {
        #[cfg(test)]
        self.connected.set(self.connected.get() + 1);
        #[cfg(test)]
        if let Some(path) = &self.service_path {
            return TimeService::connect(path);
        }
        TimeService::system()
    }
    fn display_preferences(&self) -> Preferences {
        let cached = seeddesk_app_services::regional::preferences();
        if seeddesk_app_services::regional::preferences_available()
            && self.presentation_at_read.as_ref() != Some(&cached)
        {
            cached
        } else {
            self.preferences.clone()
        }
    }
    fn tr(&self, key: &'static str) -> String {
        crate::service_locale::CATALOG
            .static_text(self.display_preferences().language, key)
            .to_owned()
    }
    fn message(&self, key: &'static str, arguments: &[(&str, &str)]) -> String {
        crate::service_locale::CATALOG
            .format(self.display_preferences().language, key, arguments, None)
            .expect("validated time message")
    }
    /// What the date and time picker says: the months and days as the
    /// person's regional formats name them, and everything else in their
    /// language.
    pub(crate) fn picker_words(&self) -> Words {
        Words::for_preferences(&self.display_preferences())
    }
    /// The machine's settings now, and the connection that told them. A kept connection that does
    /// not answer any more is replaced by a new one.
    fn read_service(
        &mut self,
    ) -> Result<(TimeService, Status), crate::service_locale::DeferredText> {
        if let Some(mut service) = self.connection.take() {
            if let Ok(status) = service.status() {
                return Ok((service, status));
            }
        }
        let mut service = self.service()?;
        let status = service.status()?;
        Ok((service, status))
    }
    /// Read the settings, or say why they cannot be. Success ends an earlier failure to read them,
    /// and nothing else that was said.
    fn read(&mut self) {
        self.ticks = TICKS_PER_READING;
        match self.observe() {
            Ok(()) => {
                if std::mem::take(&mut self.unread) {
                    self.error = None;
                }
            }
            Err(error) => {
                self.status = None;
                if self.error.is_none() || self.unread {
                    self.error = Some(error);
                    self.unread = true;
                }
            }
        }
    }
    fn observe(&mut self) -> Result<(), crate::service_locale::DeferredText> {
        let (mut service, status) = self.read_service()?;
        if self.zones.is_empty() {
            self.zones = service.zones()?;
        }
        if self.selected.is_empty() {
            self.selected = status.timezone.clone();
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, zone, _, _)| *zone != status.timezone || status.ntp)
        {
            self.pending = None;
        }
        self.status = Some(status);
        self.connection = Some(service);
        Ok(())
    }
    fn lookup_zone(&mut self) -> Result<(), crate::service_locale::DeferredText> {
        let provider = timezone::current;
        #[cfg(test)]
        let provider = self.lookup_provider.unwrap_or(provider);
        // Install only a successful result. A failed lookup leaves the prior
        // zone/instant visible with the failure, rather than implying freshness.
        self.lookup = Some(provider(&self.selected)?);
        Ok(())
    }
    fn change(&mut self, id: &str) -> Result<(), crate::service_locale::DeferredText> {
        // Read-only queries neither connect to timedated nor share its setter
        // path. The existing form actor owns any filesystem/clock work.
        match id {
            "lookup-zone" => return self.lookup_zone(),
            "clear-zone-lookup" => {
                self.lookup = None;
                return Ok(());
            }
            _ => {}
        }
        let (mut service, current) = self.read_service()?;
        match id {
            "apply-zone" => {
                if !self.zones.contains(&self.selected) {
                    return Err(crate::service_locale::deferred(
                        "Choose a valid time zone and date.",
                        &[],
                    ));
                }
                service.timezone(&self.selected)?;
            }
            "enable-ntp" | "disable-ntp" => {
                // The action names what the displayed button offered. An
                // external change must not turn an old Enable click into
                // Disable when the service is read again.
                let enabled = id == "enable-ntp";
                if current.ntp != enabled {
                    service.ntp(enabled)?;
                }
            }
            id if id.starts_with("set-time:") => {
                if current.timezone != id["set-time:".len()..] {
                    return Err(crate::service_locale::deferred(
                        "The time settings changed. Refresh and enter the date and time again.",
                        &[],
                    ));
                }
                if current.ntp {
                    return Err(crate::service_locale::deferred(
                        "Turn off automatic synchronization before setting the time manually.",
                        &[],
                    ));
                }
                let civil = Civil::parse(&self.manual).map_err(|_| {
                    crate::service_locale::deferred("Enter a valid date and time.", &[])
                })?;
                match timezone::resolve(&current.timezone, civil)? {
                    CivilResolution::Unique(value) => service.time(value)?,
                    CivilResolution::Ambiguous { earlier, later } => {
                        self.pending = Some((civil, current.timezone, earlier, later));
                        return Ok(());
                    }
                }
            }
            "earlier" | "later" => {
                let (civil, zone, earlier, later) = self.pending.clone().ok_or_else(|| {
                    crate::service_locale::deferred("Enter a valid date and time.", &[])
                })?;
                if current.ntp || current.timezone != zone {
                    self.pending = None;
                    return Err(crate::service_locale::deferred(
                        "The time settings changed. Refresh and enter the date and time again.",
                        &[],
                    ));
                }
                if timezone::resolve(&zone, civil)?
                    != (CivilResolution::Ambiguous { earlier, later })
                {
                    return Err(crate::service_locale::deferred(
                        "The time settings changed. Refresh and enter the date and time again.",
                        &[],
                    ));
                }
                service.time(if id == "earlier" { earlier } else { later })?;
                self.pending = None;
            }
            _ => return Ok(()),
        }
        // Read back after the service replies; never install requested values
        // as if they were the machine's authoritative state.
        self.status = Some(service.status()?);
        self.connection = Some(service);
        Ok(())
    }
}
impl Model for Settings {
    fn view(&self) -> View {
        let mut rows = vec![Row::text(
            "scope",
            self.tr("These settings affect the whole machine, including other desktops."),
        )];
        rows.push(Row::heading(
            "clock-heading",
            self.tr("Clock and synchronization"),
        ));
        if let Some(status) = &self.status {
            let current = (self.now)()
                .and_then(|t| self.shown.at(&status.timezone, t).ok())
                .map(|c| {
                    format!(
                        "{} {}",
                        Preferences {
                            region: self.display_preferences().region,
                            ..Preferences::default()
                        }
                        .date_label(c),
                        Preferences {
                            region: self.display_preferences().region,
                            ..Preferences::default()
                        }
                        .time_label(c)
                    )
                })
                .unwrap_or_else(|| "—".into());
            rows.push(Row::text(
                "current-time",
                crate::service_locale::CATALOG
                    .format(
                        self.display_preferences().language,
                        "Current time: {time}",
                        &[("time", &current)],
                        None,
                    )
                    .unwrap_or_default(),
            ));
            rows.push(
                Row::button(
                    "ntp",
                    self.message(
                        if status.ntp {
                            "Automatic time synchronization: Enabled"
                        } else {
                            "Automatic time synchronization: Disabled"
                        },
                        &[],
                    ),
                    status.can_ntp,
                )
                .with_action(if status.ntp {
                    "disable-ntp"
                } else {
                    "enable-ntp"
                }),
            );
            rows.push(Row::text(
                "synchronized",
                self.message(
                    if !status.can_ntp {
                        "Synchronization status: Unavailable"
                    } else if status.synchronized {
                        "Synchronization status: Synchronized"
                    } else {
                        "Synchronization status: Not synchronized"
                    },
                    &[],
                ),
            ));
        } else {
            rows.push(Row::text(
                "unavailable",
                self.tr("The time service is unavailable. Refresh to try again."),
            ));
        }
        rows.push(Row::heading("zone-heading", self.tr("Time zone")));
        if let Some(status) = &self.status {
            rows.push(Row::text(
                "current-zone",
                self.message("System time zone: {zone}", &[("zone", &status.timezone)]),
            ));
        }
        rows.push(Row::field(
            "search",
            self.tr("Search time zones"),
            &self.search,
        ));
        // Nothing typed offers no zone at all: there are hundreds. What was
        // typed offers the four that answer it best.
        let search = seeddesk_app_ui::search::Query::new(&self.search);
        let found = if search.is_empty() {
            Vec::new()
        } else {
            search.sorted(&self.zones, |zone| [zone.as_str()])
        };
        let none = found.is_empty();
        for zone in found.into_iter().take(4) {
            rows.push(
                Row::choice(
                    format!("zone:{zone}"),
                    zone.clone(),
                    *zone == self.selected,
                    true,
                )
                .in_group("time-zones"),
            );
        }
        if !search.is_empty() && !self.zones.is_empty() {
            rows.push(Row::text(
                "search-help",
                self.tr(if none {
                    "No time zones match."
                } else {
                    "Showing up to four matches. Refine your search to find another zone."
                }),
            ));
        }
        rows.push(Row::button(
            "apply-zone",
            self.message("Apply time zone: {zone}", &[("zone", &self.selected)]),
            !self.selected.is_empty()
                && self
                    .status
                    .as_ref()
                    .is_some_and(|status| status.timezone != self.selected),
        ));
        rows.push(Row::heading(
            "manual-heading",
            self.tr("Manual date and time"),
        ));
        rows.push(
            Row::picker(
                "manual",
                self.tr("Date and time"),
                &self.manual,
                Kind::DateTime { seconds: true },
            )
            .week_starting(Weekday::from_index(usize::from(
                self.display_preferences().first_day(),
            )))
            .saying(self.picker_words()),
        );
        rows.push(Row::text(
            "manual-format",
            self.tr("Enter the date and time as YYYY-MM-DD HH:MM:SS."),
        ));
        rows.push(
            Row::button(
                "set-time",
                self.tr("Set date and time"),
                self.status.as_ref().is_some_and(|s| !s.ntp),
            )
            .with_action(format!(
                "set-time:{}",
                self.status.as_ref().map_or("", |s| s.timezone.as_str())
            )),
        );
        if self.status.as_ref().is_some_and(|s| s.ntp) {
            rows.push(Row::text(
                "automatic-note",
                self.tr("Turn off automatic synchronization before setting the time manually."),
            ));
        }
        if let Some((_, zone, earlier, later)) = &self.pending {
            rows.push(Row::text(
                "ambiguous",
                self.tr("This time occurs twice. Choose the earlier or later occurrence."),
            ));
            rows.push(Row::button(
                "earlier",
                self.message(
                    "Earlier occurrence ({offset})",
                    &[(
                        "offset",
                        &self.shown.offset_label(zone, *earlier).unwrap_or_default(),
                    )],
                ),
                true,
            ));
            rows.push(Row::button(
                "later",
                self.message(
                    "Later occurrence ({offset})",
                    &[(
                        "offset",
                        &self.shown.offset_label(zone, *later).unwrap_or_default(),
                    )],
                ),
                true,
            ));
        }
        rows.push(Row::button("refresh", self.tr("Refresh"), true));
        // Placed under its own heading after all machine settings so arriving or cleared snapshots
        // never shift interactive controls.
        // Shows the static instant when queried, never a live clock.
        rows.push(Row::heading(
            "lookup-heading",
            self.tr("Look up a time zone"),
        ));
        rows.push(Row::text(
            "lookup-help",
            self.tr(
                "Shows the date and time in the selected zone once. It does not change this machine's time or time zone.",
            ),
        ));
        rows.push(Row::button(
            "lookup-zone",
            self.message("Look up the time in {zone}", &[("zone", &self.selected)]),
            !self.selected.is_empty(),
        ));
        if let Some(snapshot) = &self.lookup {
            let region = Preferences {
                region: self.display_preferences().region,
                ..Preferences::default()
            };
            rows.push(Row::text(
                "lookup-snapshot",
                self.message(
                    "Snapshot for {zone}, taken when you looked it up:",
                    &[("zone", &snapshot.zone)],
                ),
            ));
            rows.push(Row::text(
                "lookup-date",
                self.message(
                    "Date: {date}",
                    &[("date", &region.date_label(snapshot.civil))],
                ),
            ));
            rows.push(Row::text(
                "lookup-time",
                self.message(
                    "Time: {time}",
                    &[("time", &region.time_label(snapshot.civil))],
                ),
            ));
            rows.push(Row::text(
                "lookup-offset",
                self.message("Offset: {offset}", &[("offset", &snapshot.offset)]),
            ));
            rows.push(Row::button(
                "clear-zone-lookup",
                self.tr("Clear snapshot"),
                true,
            ));
        } else {
            rows.push(Row::text("lookup-empty", self.tr("Nothing looked up yet.")));
        }
        View {
            title: crate::localization::CATALOG
                .static_text(self.display_preferences().language, "Date & Time")
                .to_owned(),
            rows,
            notice: self
                .error
                .as_ref()
                .map(|error| error.for_language(self.display_preferences().language)),
        }
    }
    fn action(&mut self, action: Action) {
        match action {
            Action::Edit { id, value } => {
                if id == "search" {
                    self.search = value;
                } else if id == "manual" {
                    self.manual = value;
                    self.pending = None;
                }
            }
            Action::Activate { id, fields } => {
                if let Some(value) = fields.get("manual") {
                    if *value != self.manual {
                        self.pending = None;
                    }
                    self.manual = value.clone();
                }
                if let Some(value) = fields.get("search") {
                    self.search = value.clone();
                }
                if let Some(zone) = id.strip_prefix("zone:") {
                    if self.zones.iter().any(|z| z == zone) {
                        self.selected = zone.into();
                    }
                    return;
                }
                self.unread = false;
                self.error = None;
                if id == "refresh" {
                    self.read();
                } else {
                    self.error = self.change(&id).err();
                }
            }
        }
    }
    fn refresh(&mut self) {
        // Only the clock moves between two readings.
        if self.status.is_some() && self.ticks > 0 {
            self.ticks -= 1;
            return;
        }
        #[cfg(not(test))]
        if let Ok(body) = serde_json::to_vec(&Request {
            service: "locale".into(),
            version: 1,
            change: None,
        }) {
            if let Ok(reply) = seeddesk_app_services::desktop_service::call(&body) {
                if let Ok(Reply::Preferences {
                    version: 1,
                    preferences,
                }) = serde_json::from_slice(&reply)
                {
                    self.preferences = preferences;
                    self.presentation_at_read =
                        seeddesk_app_services::regional::preferences_available()
                            .then(seeddesk_app_services::regional::preferences);
                }
            }
        }
        self.read();
    }
    fn refresh_within(&self) -> Option<Duration> {
        Some(if self.status.is_some() { TICK } else { RETRY })
    }
}

#[cfg(test)]
mod presentation_tests {
    use super::*;
    fn lookup_fixture(
        zone: &str,
    ) -> Result<timezone::Snapshot, crate::service_locale::DeferredText> {
        if zone != "Asia/Tokyo" {
            return Err(crate::service_locale::deferred(
                "The selected time zone is unavailable.",
                &[],
            ));
        }
        Ok(timezone::Snapshot {
            zone: zone.into(),
            microseconds: 0,
            civil: Civil {
                year: 1970,
                month: 1,
                day: 1,
                hour: 9,
                minute: 0,
                second: 0,
            },
            offset: "UTC+09".into(),
        })
    }
    fn activate(settings: &mut Settings, id: &str) {
        settings.action(Action::Activate {
            id: id.into(),
            fields: Default::default(),
        });
    }
    #[test]
    fn named_zone_lookup_is_deliberate_read_only_and_retains_failed_snapshot() {
        let mut settings = Settings::new();
        settings.lookup_provider = Some(lookup_fixture);
        settings.service_path = Some(std::path::PathBuf::from(
            "/no-time-service-for-read-only-lookup",
        ));
        settings.zones = vec!["Asia/Tokyo".into(), "UTC".into()];
        settings.status = Some(Status {
            timezone: "Europe/Berlin".into(),
            can_ntp: true,
            ntp: true,
            synchronized: true,
            microseconds: 123,
        });
        activate(&mut settings, "zone:Asia/Tokyo");
        assert!(
            settings.lookup.is_none(),
            "selecting never queries or applies a zone"
        );
        activate(&mut settings, "lookup-zone");
        let snapshot = settings.lookup.clone().unwrap();
        assert_eq!(snapshot.zone, "Asia/Tokyo");
        assert_eq!(snapshot.civil.hour, 9);
        assert!(settings.error.is_none());
        assert_eq!(settings.status.as_ref().unwrap().timezone, "Europe/Berlin");
        assert_eq!(settings.status.as_ref().unwrap().microseconds, 123);
        activate(&mut settings, "zone:UTC");
        assert_eq!(settings.lookup.as_ref(), Some(&snapshot));
        activate(&mut settings, "lookup-zone");
        assert_eq!(settings.lookup.as_ref(), Some(&snapshot));
        assert!(settings
            .error
            .as_ref()
            .unwrap()
            .as_str()
            .contains("unavailable"));
        activate(&mut settings, "clear-zone-lookup");
        assert!(settings.lookup.is_none());
        assert!(settings.error.is_none());
        assert_eq!(settings.selected, "UTC");
        assert_eq!(settings.status.as_ref().unwrap().timezone, "Europe/Berlin");
    }

    #[test]
    fn the_page_is_called_date_and_time_and_its_clock_and_week_follow_the_person() {
        let mut settings = Settings::new();
        assert_eq!(settings.view().title, "Date & Time");
        settings.presentation_at_read = Some(Preferences::default());
        settings.status = Some(Status {
            timezone: "Fixture/Zone".into(),
            can_ntp: true,
            ntp: true,
            synchronized: true,
            microseconds: 0,
        });
        settings.shown.keep("Fixture/Zone", "JST-9");
        let clock = |settings: &Settings| {
            let view = settings.view();
            let row = view.rows.iter().find(|row| row.id == "current-time");
            row.unwrap().label.clone()
        };
        settings.now = || Some(0);
        assert!(
            clock(&settings).contains("09:00:00"),
            "{}",
            clock(&settings)
        );
        settings.now = || Some(2_000_000);
        assert!(
            clock(&settings).contains("09:00:02"),
            "{}",
            clock(&settings)
        );

        let wednesday = Preferences {
            first_weekday: Some(seeddesk_locale::FirstWeekday::Wednesday),
            ..Preferences::default()
        };
        seeddesk_app_services::regional::with_preferences(&wednesday, || {
            let view = settings.view();
            let seeddesk_control_ui::RowKind::Picker(picker) = &view
                .rows
                .iter()
                .find(|row| row.id == "manual")
                .unwrap()
                .kind
            else {
                panic!("the manual time has a picker");
            };
            assert_eq!(picker.first_weekday, Some(Weekday::Wednesday));
        });
    }

    #[test]
    fn a_search_says_how_it_went_and_the_zone_in_use_cannot_be_applied() {
        let mut settings = Settings::new();
        settings.zones = vec!["Asia/Tokyo".into(), "UTC".into()];
        settings.status = Some(Status {
            timezone: "UTC".into(),
            can_ntp: true,
            ntp: true,
            synchronized: true,
            microseconds: 0,
        });
        settings.selected = "UTC".into();
        let row = |settings: &Settings, id: &str| {
            settings.view().rows.into_iter().find(|row| row.id == id)
        };
        assert!(row(&settings, "search-help").is_none(), "nothing is typed");
        assert!(!row(&settings, "apply-zone").unwrap().enabled);
        for (typed, said) in [
            ("tokyo", "Showing up to four"),
            ("zzz", "No time zones match."),
        ] {
            settings.action(Action::Edit {
                id: "search".into(),
                value: typed.into(),
            });
            let help = row(&settings, "search-help").unwrap().label;
            assert!(help.starts_with(said), "{help}");
        }
        activate(&mut settings, "zone:Asia/Tokyo");
        assert!(row(&settings, "apply-zone").unwrap().enabled);
    }

    #[test]
    fn german_time_form_preserves_iso_draft_zone_and_action_tokens() {
        let mut settings = Settings::new();
        settings.preferences.language = seeddesk_locale::Language::German;
        settings.preferences.region = Some(seeddesk_locale::Region::UnitedStates);
        settings.manual = "2026-10-25 02:30:00".into();
        settings.selected = "Europe/Berlin".into();
        let view = settings.view();
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "manual-format" && row.label.contains("YYYY-MM-DD HH:MM:SS")));
        assert!(
            view.rows
                .iter()
                .any(|row| row.id == "apply-zone"
                    && row.label == "Zeitzone übernehmen: Europe/Berlin")
        );
        assert_eq!(
            view.rows
                .iter()
                .find(|row| row.id == "manual")
                .unwrap()
                .kind
                .field_value(),
            Some("2026-10-25 02:30:00")
        );
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "refresh" && row.label == "Aktualisieren"));
        assert_eq!(settings.manual.as_bytes(), b"2026-10-25 02:30:00");
        assert_eq!(settings.selected, "Europe/Berlin");
    }
    #[test]
    fn live_german_time_projection_keeps_unsaved_iso_text() {
        let mut settings = Settings::new();
        settings.manual = "2026-10-25 02:30:00".into();
        settings.search = "Europe/{value}-ä".into();
        settings.selected = "Europe/Berlin".into();
        settings.presentation_at_read = Some(Preferences::default());
        crate::service_locale::in_language(seeddesk_locale::Language::German, || {
            let view = settings.view();
            assert!(view
                .rows
                .iter()
                .any(|row| row.id == "refresh" && row.label == "Aktualisieren"));
            assert_eq!(settings.manual.as_bytes(), b"2026-10-25 02:30:00");
            assert_eq!(settings.search.as_bytes(), "Europe/{value}-ä".as_bytes());
            assert_eq!(settings.selected, "Europe/Berlin");
        });
        assert_eq!(settings.preferences, Preferences::default());
    }
}
