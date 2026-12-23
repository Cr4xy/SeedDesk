//! Language & Region preferences are SeedDesk-only via the desktop's authenticated service relay;
//! nothing here touches the system locale or other desktops.

use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::{Action, Model, Row, UnsavedForm, View};
use seeddesk_locale::{
    Change, ChineseCharacters, Civil, Language, Measurement, Preferences, Region, SaveStatus,
    SettingsReply, SettingsRequest, SETTINGS_VERSION,
};

/// Characters whose forms differ visibly between the regions, shown in the
/// forms the person chose once the choice reaches this window's text.
const CHINESE_CHARACTER_EXAMPLE: &str = "直 骨 誤 角 今";
type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;
pub struct Settings {
    relay: Relay,
    preferences: Preferences,
    presentation_at_read: Option<Preferences>,
    available: bool,
    error: Option<crate::service_locale::DeferredText>,
    /// Whether the preferences shown are on disk, as the desktop last said.
    /// Only the desktop's own answer changes it: reading again never clears
    /// a failed save.
    save: SaveStatus,
}
impl Settings {
    pub fn new() -> Self {
        Self {
            relay: Box::new(relay),
            preferences: Preferences::default(),
            presentation_at_read: None,
            available: false,
            error: None,
            save: SaveStatus::Saved,
        }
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
    fn request(&mut self, call: SettingsRequest) {
        let changing = !matches!(call, SettingsRequest::Query { .. });
        let result = serde_json::to_vec(&call)
            .map_err(|_| None)
            .and_then(|body| (self.relay)(&body).map_err(Some))
            .and_then(|body| serde_json::from_slice::<SettingsReply>(&body).map_err(|_| None));
        match result {
            Ok(SettingsReply::Preferences {
                version: SETTINGS_VERSION,
                preferences,
                save,
            }) => {
                self.preferences = preferences;
                self.presentation_at_read =
                    seeddesk_app_services::regional::preferences_available()
                        .then(seeddesk_app_services::regional::preferences);
                self.available = true;
                self.error = None;
                self.save = save;
            }
            Ok(SettingsReply::Unavailable { reason, .. }) => {
                self.available = false;
                self.error = Some(crate::service_locale::with_detail(
                    "Could not read SeedDesk preferences.",
                    reason,
                ));
            }
            // The desktop has the change and is still saving it: whether it
            // was saved is what its answer to the next refresh says.
            Err(Some(NoAnswer::StillWorking(_))) if changing => {
                self.save = SaveStatus::Saving;
            }
            _ => {
                self.available = false;
                self.error = Some(crate::service_locale::deferred(
                    "SeedDesk could not be reached. Refresh to try again.",
                    &[],
                ));
            }
        }
    }
    fn settings_request(change: Option<Change>, retry: bool) -> SettingsRequest {
        let (service, version) = ("locale".to_owned(), SETTINGS_VERSION);
        match (change, retry) {
            (Some(change), _) => SettingsRequest::Set {
                service,
                version,
                change,
            },
            (None, true) => SettingsRequest::Retry { service, version },
            (None, false) => SettingsRequest::Query { service, version },
        }
    }
}
/// A language choice's row identity: the name its preference is saved under,
/// such as `english`, `german` or `brazilian_portuguese`.
fn language_id(language: Language) -> String {
    match serde_json::to_value(language) {
        Ok(serde_json::Value::String(name)) => name,
        _ => language.tag().to_owned(),
    }
}
#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}
#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}
impl Model for Settings {
    fn view(&self) -> View {
        let preferences = self.display_preferences();
        let p = &preferences;
        let mut rows = vec![
            Row::text(
                "scope",
                self.tr("SeedDesk preferences only. Keyboard settings are separate."),
            ),
            Row::heading("language-label", self.tr("Interface language")),
        ];
        for language in Language::ALL {
            let label = match language {
                Language::English if p.language.complete() => self.tr("English"),
                Language::German if p.language.complete() => self.tr("German"),
                // Each language by its own name, so a person who cannot read
                // the current language still finds theirs.
                _ => language.native_name().to_owned(),
            };
            rows.push(
                Row::choice(
                    language_id(language),
                    label,
                    p.language == language,
                    self.available,
                )
                .in_group("language"),
            );
        }
        rows.push(Row::heading("region-label", self.tr("Region")));
        rows.push(
            Row::choice(
                "legacy",
                self.tr("Day.Month.Year and a 24-hour clock"),
                p.region.is_none(),
                self.available,
            )
            .in_group("region"),
        );
        for region in Region::ALL {
            rows.push(
                Row::choice(
                    region.tag(),
                    self.tr(region.label()),
                    p.region == Some(region),
                    self.available,
                )
                .in_group("region"),
            );
        }
        // Examples use regional defaults, independently of clock overrides.
        let defaults = Preferences {
            region: p.region,
            ..Preferences::default()
        };
        let example = Civil {
            year: 2026,
            month: 11,
            day: 23,
            ..Civil::EXAMPLE
        };
        let (currency, measurement) = match p.region {
            Some(region) => (
                seeddesk_locale::number(region, 1234.56, true).unwrap_or_else(|_| "—".into()),
                self.tr(match seeddesk_locale::conventions(region).measurement {
                    Measurement::Metric => "Metric (kilometres, Celsius)",
                    Measurement::Us => "US customary (miles, Fahrenheit)",
                    Measurement::Uk => "UK conventions (miles, Celsius)",
                }),
            ),
            None => (self.tr("Not set"), self.tr("Not set")),
        };
        rows.push(Row::heading("formats-label", self.tr("Regional formats")));
        for (id, label, value) in [
            ("date", "Date", defaults.date_label(example)),
            ("time", "Time", defaults.time_label(example)),
            ("number", "Number", defaults.decimal(1234567.89, 2)),
            ("currency", "Currency", currency),
            ("measurement", "Measurement", measurement),
        ] {
            rows.push(Row::text(
                id,
                crate::service_locale::CATALOG
                    .format(
                        p.language,
                        "{label}: {value}",
                        &[("label", &self.tr(label)), ("value", &value)],
                        None,
                    )
                    .expect("validated format preview"),
            ));
        }
        rows.push(Row::heading(
            "chinese-characters-label",
            self.tr("Chinese characters"),
        ));
        rows.push(Row::text(
            "chinese-characters-help",
            self.tr("Many Chinese characters are written differently in mainland China, Taiwan, Hong Kong, Japan and Korea. Choose the forms you read. Japanese and Korean text, and text that states its language, keep their own forms."),
        ));
        for forms in ChineseCharacters::ALL {
            rows.push(
                Row::choice(
                    forms.id(),
                    self.tr(forms.label()),
                    p.chinese_characters == forms,
                    self.available,
                )
                .in_group("chinese-characters"),
            );
        }
        rows.push(Row::text(
            "chinese-characters-example",
            crate::service_locale::CATALOG
                .format(
                    p.language,
                    "{label}: {value}",
                    &[
                        ("label", &self.tr("Example")),
                        ("value", CHINESE_CHARACTER_EXAMPLE),
                    ],
                    None,
                )
                .expect("validated format preview"),
        ));
        rows.push(Row::text(
            "reopen",
            self.tr("SeedDesk applications update while open. Reopen external applications to use new preferences."),
        ));
        rows.push(Row::text("coverage",crate::service_locale::CATALOG.static_text(p.language, "Translations cover SeedDesk's own controls in the desktop, Settings and built-in applications; text not yet translated appears in English. Documents, chats and external content keep their original language.").to_owned()));
        match &self.save {
            SaveStatus::Saved => {}
            SaveStatus::Saving => {
                rows.push(Row::text("saving", self.tr("Saving these preferences…")));
            }
            SaveStatus::Failed { .. } => {
                rows.push(Row::button("retry", self.tr("Try saving again"), true));
            }
        }
        rows.push(Row::button("refresh", self.tr("Refresh"), true));
        let failed = match &self.save {
            SaveStatus::Failed { reason } => Some(crate::service_locale::with_detail(
                "These preferences are in use but could not be saved.",
                reason.clone(),
            )),
            _ => None,
        };
        View {
            title: self.tr("Language & Region"),
            rows,
            notice: self
                .error
                .as_ref()
                .or(failed.as_ref())
                .map(|error| error.for_language(p.language)),
        }
    }
    fn action(&mut self, action: Action) {
        if let Action::Activate { id, .. } = action {
            let change = match id.as_str() {
                "legacy" => Some(Change::Region(None)),
                "refresh" | "retry" => None,
                _ => Language::ALL
                    .into_iter()
                    .find(|language| language_id(*language) == id)
                    .map(Change::Language)
                    .or_else(|| {
                        Region::ALL
                            .into_iter()
                            .find(|r| r.tag() == id)
                            .map(|r| Change::Region(Some(r)))
                    })
                    .or_else(|| {
                        ChineseCharacters::ALL
                            .into_iter()
                            .find(|forms| forms.id() == id)
                            .map(Change::ChineseCharacters)
                    }),
            };
            self.request(Self::settings_request(change, id == "retry"));
        }
    }
    fn refresh(&mut self) {
        self.request(Self::settings_request(None, false));
    }
    /// Only a save under way changes the page on its own: the desktop's
    /// answer to the next reading says how it ended.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        (self.save == SaveStatus::Saving).then_some(seeddesk_control_ui::form::REFRESH_EVERY)
    }
    /// A failed save, or one still under way when the desktop stopped
    /// answering, is not on disk yet: closing asks first, and saving presses
    /// the same Retry the page offers.
    fn unsaved(&self) -> Option<UnsavedForm> {
        (self.save != SaveStatus::Saved).then(|| UnsavedForm {
            what: self.tr("the language and region preferences"),
            save: "retry".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_settings_ui::test_support::form_helpers::{self, press};
    use std::sync::{Arc, Mutex};

    fn answer(preferences: &Preferences, save: SaveStatus) -> Vec<u8> {
        serde_json::to_vec(&SettingsReply::Preferences {
            version: SETTINGS_VERSION,
            preferences: preferences.clone(),
            save,
        })
        .unwrap()
    }
    #[test]
    fn the_examples_of_the_regions_formats_stand_under_their_own_heading() {
        use crate::test_support::{keep_form_at_every_size, outline};
        let settings = Settings::new();
        let view = settings.view();
        let headings: Vec<_> = outline(&view).into_iter().map(|(label, _)| label).collect();
        assert_eq!(
            headings,
            [
                "Interface language",
                "Region",
                "Regional formats",
                "Chinese characters"
            ]
        );
        let start = view
            .rows
            .iter()
            .position(|row| row.id == "formats-label")
            .unwrap();
        let under: Vec<_> = view.rows[start + 1..start + 6]
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(under, ["date", "time", "number", "currency", "measurement"]);
        keep_form_at_every_size(&view);
    }
    fn has_row(settings: &Settings, id: &str) -> bool {
        form_helpers::row(&settings.view(), id).is_some()
    }

    /// A desktop whose disk fails the next `failures` writes, recording each
    /// operation the page sends. A Query reports the standing save state and
    /// never changes it; a Set or Retry writes, as the desktop does.
    fn failing_desktop(
        settings: &mut Settings,
        failures: usize,
    ) -> (Arc<Mutex<Vec<&'static str>>>, Arc<Mutex<usize>>) {
        let operations = Arc::new(Mutex::new(Vec::new()));
        let failing = Arc::new(Mutex::new(failures));
        let (recorded, remaining) = (operations.clone(), failing.clone());
        let mut preferences = Preferences::default();
        let mut save = SaveStatus::Saved;
        settings.relay = Box::new(move |body| {
            let request: SettingsRequest = serde_json::from_slice(body).unwrap();
            let operation = match request {
                SettingsRequest::Query { .. } => "query",
                SettingsRequest::Set { change, .. } => {
                    preferences.apply(change);
                    "set"
                }
                SettingsRequest::Retry { .. } => "retry",
            };
            recorded.lock().unwrap().push(operation);
            if operation != "query" {
                let mut remaining = remaining.lock().unwrap();
                save = if *remaining > 0 {
                    *remaining -= 1;
                    SaveStatus::Failed {
                        reason: "Disk is full.".into(),
                    }
                } else {
                    SaveStatus::Saved
                };
            }
            Ok(answer(&preferences, save.clone()))
        });
        (operations, failing)
    }

    #[test]
    fn a_failed_save_stays_visible_until_a_real_same_value_retry_saves_it() {
        let mut settings = Settings::new();
        let (operations, _) = failing_desktop(&mut settings, 2);
        settings.refresh();
        press(&mut settings, "german");
        assert_eq!(settings.preferences.language, Language::German, "applied");
        let notice = settings.view().notice.expect("the failed save is said");
        assert!(notice.contains("Disk is full."), "{notice}");
        assert!(has_row(&settings, "retry"));
        assert_eq!(
            settings.unsaved().map(|form| form.save),
            Some("retry".into())
        );
        // Reading again never clears it while the desktop still says so.
        settings.refresh();
        assert!(settings.view().notice.is_some());
        assert!(settings.unsaved().is_some());
        // Choosing what already stands asks the desktop again, rather than
        // being dropped here as no change.
        press(&mut settings, "german");
        assert!(settings.unsaved().is_some(), "the second write failed too");
        press(&mut settings, "retry");
        assert_eq!(
            *operations.lock().unwrap(),
            ["query", "set", "query", "set", "retry"]
        );
        assert!(settings.view().notice.is_none());
        assert!(!has_row(&settings, "retry"));
        assert!(settings.unsaved().is_none());
        assert_eq!(settings.preferences.language, Language::German);
    }

    #[test]
    fn only_a_save_under_way_is_looked_at_again_and_each_question_is_one_radio_group() {
        let mut settings = Settings::new();
        failing_desktop(&mut settings, 0);
        settings.refresh();
        assert_eq!(settings.refresh_within(), None);
        let mut groups = std::collections::BTreeMap::<String, usize>::new();
        for row in settings.view().rows {
            if matches!(row.kind, seeddesk_control_ui::RowKind::Choice(_)) {
                *groups.entry(row.group.expect("a group")).or_default() += 1;
            }
        }
        assert_eq!(
            groups.into_iter().collect::<Vec<_>>(),
            [
                (
                    "chinese-characters".to_owned(),
                    ChineseCharacters::ALL.len()
                ),
                ("language".to_owned(), Language::ALL.len()),
                ("region".to_owned(), Region::ALL.len() + 1),
            ]
        );
        settings.relay = Box::new(|_| Err(NoAnswer::StillWorking("slow".into())));
        press(&mut settings, "german");
        assert!(settings.unsaved().is_some());
        assert!(settings.refresh_within().is_some());
    }

    #[test]
    fn every_language_is_offered_by_its_own_name_and_saved_by_its_choice() {
        let mut settings = Settings::new();
        failing_desktop(&mut settings, 0);
        settings.refresh();
        let english = settings.view();
        assert!(english
            .rows
            .iter()
            .any(|row| row.id == "german" && row.label == "German"));
        assert!(english
            .rows
            .iter()
            .any(|row| row.id == "brazilian_portuguese" && row.label == "Português (Brasil)"));
        press(&mut settings, "japanese");
        assert_eq!(settings.preferences.language, Language::Japanese);
        let view = settings.view();
        // Away from English and German, every language reads as its own
        // name, English included, so the way back is always legible.
        for (id, label) in [
            ("english", "English"),
            ("german", "Deutsch"),
            ("french", "Français"),
            ("ukrainian", "Українська"),
            ("japanese", "日本語"),
        ] {
            assert!(
                view.rows
                    .iter()
                    .any(|row| row.id == id && row.label == label),
                "{id}"
            );
        }
        assert_eq!(
            view.rows
                .iter()
                .filter(|row| Language::ALL.iter().any(|l| language_id(*l) == row.id))
                .count(),
            Language::ALL.len()
        );
        press(&mut settings, "english");
        assert_eq!(settings.preferences.language, Language::English);
    }

    #[test]
    fn an_unreachable_refresh_keeps_the_failure_it_cannot_disprove() {
        let mut settings = Settings::new();
        failing_desktop(&mut settings, 1);
        press(&mut settings, "de-DE");
        assert!(settings.unsaved().is_some());
        settings.relay = Box::new(|_| Err(NoAnswer::Unreachable("gone".into())));
        settings.refresh();
        assert!(!settings.available);
        assert!(
            settings.unsaved().is_some(),
            "closing still asks about the unsaved preferences"
        );
    }

    #[test]
    fn a_change_still_saving_when_the_desktop_stops_answering_is_not_called_saved() {
        let mut settings = Settings::new();
        failing_desktop(&mut settings, 0);
        settings.refresh();
        let saved = Arc::new(Mutex::new(false));
        let answered = saved.clone();
        settings.relay =
            Box::new(
                move |body| match serde_json::from_slice::<SettingsRequest>(body).unwrap() {
                    SettingsRequest::Set { .. } => Err(NoAnswer::StillWorking("busy".into())),
                    SettingsRequest::Query { .. } | SettingsRequest::Retry { .. } => {
                        let save = if *answered.lock().unwrap() {
                            SaveStatus::Saved
                        } else {
                            SaveStatus::Saving
                        };
                        Ok(answer(&Preferences::default(), save))
                    }
                },
            );
        press(&mut settings, "german");
        assert!(
            settings.available,
            "a busy desktop is not an unreachable one"
        );
        assert!(settings.view().notice.is_none());
        assert!(has_row(&settings, "saving"));
        assert_eq!(
            settings.unsaved().map(|form| form.save),
            Some("retry".into())
        );
        settings.refresh();
        assert!(has_row(&settings, "saving"), "the desktop is still saving");
        *saved.lock().unwrap() = true;
        settings.refresh();
        assert!(!has_row(&settings, "saving"));
        assert!(settings.unsaved().is_none());
    }
    #[test]
    fn observation_never_writes_and_region_language_and_previews_remain_independent() {
        let saved = Arc::new(Mutex::new(Preferences::default()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let memory = saved.clone();
        let calls = requests.clone();
        let mut settings = Settings::new();
        settings.relay = Box::new(move |body| {
            let request: SettingsRequest = serde_json::from_slice(body).unwrap();
            let mut state = memory.lock().unwrap();
            match request {
                SettingsRequest::Set {
                    service,
                    version,
                    change,
                } => {
                    assert_eq!((service.as_str(), version), ("locale", SETTINGS_VERSION));
                    calls.lock().unwrap().push(true);
                    state.apply(change);
                }
                SettingsRequest::Query { service, version } => {
                    assert_eq!((service.as_str(), version), ("locale", SETTINGS_VERSION));
                    calls.lock().unwrap().push(false);
                }
                SettingsRequest::Retry { .. } => panic!("nothing failed"),
            }
            Ok(answer(&state, SaveStatus::Saved))
        });
        settings.refresh();
        settings.refresh();
        assert_eq!(*requests.lock().unwrap(), [false, false]);
        assert_eq!(*saved.lock().unwrap(), Preferences::default());
        press(&mut settings, "de-DE");
        assert_eq!(settings.preferences.language, Language::English);
        assert_eq!(settings.preferences.region, Some(Region::Germany));
        assert_eq!(
            form_helpers::row_label(&settings.view(), "number"),
            "Number: 1.234.567,89"
        );
        press(&mut settings, "german");
        let view = settings.view();
        assert_eq!(view.title, "Sprache und Region");
        assert!(view
            .rows
            .iter()
            .any(|r| r.id == "number" && r.label.ends_with("1.234.567,89")));
        drop(settings);
        assert_eq!(saved.lock().unwrap().region, Some(Region::Germany));
        assert_eq!(saved.lock().unwrap().language, Language::German);
    }
    #[test]
    fn chinese_character_forms_are_one_choice_saved_like_the_others() {
        let saved = Arc::new(Mutex::new(Preferences {
            region: Some(Region::Germany),
            ..Preferences::default()
        }));
        let memory = saved.clone();
        let mut settings = Settings::new();
        settings.relay = Box::new(move |body| {
            let mut state = memory.lock().unwrap();
            if let SettingsRequest::Set { change, .. } = serde_json::from_slice(body).unwrap() {
                state.apply(change);
            }
            Ok(answer(&state, SaveStatus::Saved))
        });
        settings.refresh();
        let chosen = |settings: &Settings| {
            settings
                .view()
                .rows
                .into_iter()
                .filter(|row| {
                    row.id.starts_with("han-")
                        && matches!(row.kind, seeddesk_control_ui::RowKind::Choice(true))
                })
                .map(|row| row.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(chosen(&settings), ["han-simplified"]);
        let view = settings.view();
        let labels: Vec<_> = view
            .rows
            .iter()
            .filter(|row| row.id.starts_with("han-"))
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(
            labels,
            [
                "Simplified Chinese (mainland China)",
                "Traditional Chinese (Taiwan)",
                "Traditional Chinese (Hong Kong)",
                "Japanese",
                "Korean",
            ]
        );
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "chinese-characters-example"
                && row.label == format!("Example: {CHINESE_CHARACTER_EXAMPLE}")));
        press(&mut settings, "han-japanese");
        assert_eq!(chosen(&settings), ["han-japanese"]);
        let state = saved.lock().unwrap().clone();
        assert_eq!(state.chinese_characters, ChineseCharacters::Japanese);
        assert_eq!(state.region, Some(Region::Germany), "no other choice moves");
        assert_eq!(state.language, Language::English);
        settings.preferences.language = Language::German;
        let view = settings.view();
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "chinese-characters-label"
                && row.label == "Chinesische Schriftzeichen"));
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "han-hong-kong"
                && row.label == "Traditionelles Chinesisch (Hongkong)"));
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "chinese-characters-example"
                && row.label == format!("Beispiel: {CHINESE_CHARACTER_EXAMPLE}")));
    }
    #[test]
    fn the_examples_follow_the_region_and_return_to_fixed_formats() {
        let mut settings = Settings::new();
        failing_desktop(&mut settings, 0);
        settings.refresh();
        for (region, date, number, currency, units) in [
            (
                Region::UnitedStates,
                "11/23/2026",
                "1,234,567.89",
                '$',
                "US customary (miles, Fahrenheit)",
            ),
            (
                Region::UnitedKingdom,
                "23/11/2026",
                "1,234,567.89",
                '£',
                "UK conventions (miles, Celsius)",
            ),
            (
                Region::Germany,
                "23.11.2026",
                "1.234.567,89",
                '€',
                "Metric (kilometres, Celsius)",
            ),
        ] {
            press(&mut settings, region.tag());
            let view = settings.view();
            assert_eq!(
                form_helpers::row_label(&view, "date"),
                format!("Date: {date}")
            );
            assert_eq!(
                form_helpers::row_label(&view, "number"),
                format!("Number: {number}")
            );
            assert!(form_helpers::row_label(&view, "currency").contains(currency));
            assert_eq!(
                form_helpers::row_label(&view, "measurement"),
                format!("Measurement: {units}")
            );
            let time = form_helpers::row_label(&view, "time");
            if region == Region::UnitedStates {
                assert!(
                    time.starts_with("Time: 1:05:09") && time.ends_with("PM"),
                    "{time}"
                );
            } else {
                assert_eq!(time, "Time: 13:05:09");
            }
        }
        press(&mut settings, "legacy");
        assert_eq!(settings.preferences.region, None);
        let view = settings.view();
        for (id, expected) in [
            ("legacy", "Day.Month.Year and a 24-hour clock"),
            ("date", "Date: 23.11.2026"),
            ("time", "Time: 13:05:09"),
            ("number", "Number: 1234567.89"),
            ("currency", "Currency: Not set"),
            ("measurement", "Measurement: Not set"),
        ] {
            assert_eq!(form_helpers::row_label(&view, id), expected);
        }
    }
    #[test]
    fn an_unavailable_or_refused_relay_never_claims_the_requested_choice() {
        let mut settings = Settings::new();
        settings.available = true;
        settings.relay = Box::new(|_| {
            Ok(serde_json::to_vec(&SettingsReply::Unavailable {
                version: SETTINGS_VERSION,
                reason: "SeedDesk could not be reached. Refresh to try again.".into(),
            })
            .unwrap())
        });
        press(&mut settings, "german");
        assert_eq!(settings.preferences.language, Language::English);
        assert!(!settings.available);
        assert!(settings.view().notice.is_some());
        assert!(settings
            .view()
            .rows
            .iter()
            .filter(|r| r.id != "refresh")
            .all(|r| !r.enabled));
    }
    #[test]
    fn german_language_choices_keep_region_actions_and_regional_syntax() {
        let mut settings = Settings::new();
        settings.preferences.language = Language::German;
        settings.preferences.region = Some(Region::UnitedStates);
        settings.available = true;
        let view = settings.view();
        assert_eq!(view.title, "Sprache und Region");
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "english" && row.label == "Englisch"));
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "de-DE" && row.label == "Deutschland"));
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "number" && row.label == "Zahl: 1,234,567.89"));
        assert!(view
            .rows
            .iter()
            .any(|row| row.id == "date" && row.label.ends_with("11/23/2026")));
    }
    #[test]
    fn live_language_context_reprojects_choices_without_a_relay_write() {
        let mut settings = Settings::new();
        settings.available = true;
        settings.presentation_at_read = Some(Preferences::default());
        settings.relay = Box::new(|_| panic!("presentation must not call the relay"));
        crate::service_locale::in_language(Language::German, || {
            let view = settings.view();
            assert_eq!(view.title, "Sprache und Region");
            assert_eq!(
                form_helpers::row_label(&view, "legacy"),
                "Tag.Monat.Jahr und 24-Stunden-Uhr"
            );
            assert_eq!(
                form_helpers::row_label(&view, "currency"),
                "Währung: $1,234.56"
            );
            assert!(view
                .rows
                .iter()
                .any(|row| row.id == "german" && row.label == "Deutsch"));
            assert_eq!(
                form_helpers::row_label(&view, "number"),
                "Zahl: 1,234,567.89"
            );
        });
        let fixed = Preferences {
            language: Language::German,
            ..Preferences::default()
        };
        seeddesk_app_services::regional::with_preferences(&fixed, || {
            let view = settings.view();
            assert_eq!(
                form_helpers::row_label(&view, "currency"),
                "Währung: Nicht festgelegt"
            );
            assert_eq!(form_helpers::row_label(&view, "number"), "Zahl: 1234567.89");
        });
        assert_eq!(settings.preferences, Preferences::default());
    }
}
