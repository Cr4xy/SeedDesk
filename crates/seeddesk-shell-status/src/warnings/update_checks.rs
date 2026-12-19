//! Judges update-check freshness by age alone (dependency scans cache up to 1 day, Rust checks run
//! every 6h; older than `STALE_AFTER` becomes an out-of-date row). Disabled/fresh-install checks
//! raise no failure and keep dated results; `UpdateCheckFacts` only explains causes and dates unrun
//! checks from first expectation.

use std::{
    path::Path,
    sync::{Mutex, PoisonError},
};

use anyhow::Result;
use seeddesk_core::desktop_protocol::BackgroundJobOutcome;
use seeddesk_ui::network_activity::{self, Preferences};
use serde::{Deserialize, Serialize};

use super::{bounded_line, read_dated_notice, Warning, MAX_WARNING_DETAIL_CHARS};

/// How old, in seconds, a check's result may be and still be shown as
/// current: two days, well past the day a healthy dependency scan reuses its
/// result for.
pub const STALE_AFTER: u64 = 2 * 24 * 60 * 60;

/// The key of the row saying a check's result is out of date. It names no
/// offer, so a press on it opens Settings rather than an upgrade chat.
pub const OUT_OF_DATE_KEY: &str = "out-of-date";

/// The Settings section holding the switches for these checks: the Network
/// page's Network activity tab, named the way Settings names it.
const NETWORK_ACTIVITY_SECTION: &str = "network-activity";

/// What the desktop's scheduler alone knows about the automatic checks. The
/// desktop keeps it in its generation state, so a reload carries it, and
/// hands it to the collector on every tick ([`publish`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateCheckFacts {
    /// The last time the scheduler looked, it could not read the person's
    /// choices, and so started no check.
    pub choices_unreadable: bool,
    pub last_outcome: Option<BackgroundJobOutcome>,
    /// Since when, in seconds since the epoch, the scheduler has expected
    /// each check to run; `None` while the person has it switched off.
    pub dependencies_expected_since: Option<u64>,
    pub rust_expected_since: Option<u64>,
    pub official_expected_since: Option<u64>,
}

impl UpdateCheckFacts {
    /// Records scheduler choices at `now`: unreadable saved choices (`None`) halt checks without
    /// user opt-out, so all checks stay marked expected (`Preferences::ENABLED`). A missing config
    /// file instead reads as all checks off.
    pub fn note_choices(&mut self, choices: Option<Preferences>, now: u64) {
        self.choices_unreadable = choices.is_none();
        let expected = choices.unwrap_or(Preferences::ENABLED);
        let since = |earlier: Option<u64>, expected: bool| expected.then(|| earlier.unwrap_or(now));
        self.dependencies_expected_since = since(
            self.dependencies_expected_since,
            expected.dependency_updates,
        );
        self.rust_expected_since = since(self.rust_expected_since, expected.rust_releases);
        self.official_expected_since =
            since(self.official_expected_since, expected.official_updates);
    }
}

static PUBLISHED: Mutex<Option<UpdateCheckFacts>> = Mutex::new(None);

thread_local! {
    static NEXT_REFRESH: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

pub fn begin_scan() {
    NEXT_REFRESH.set(None);
}

pub fn next_wait(now: u64) -> Option<std::time::Duration> {
    NEXT_REFRESH
        .get()
        .map(|at| std::time::Duration::from_secs(at.saturating_sub(now)))
}

/// Hands the collector what the scheduler knows. Until the desktop's first
/// tick it knows nothing, which explains nothing and excuses nothing.
pub fn publish(facts: UpdateCheckFacts) {
    let mut current = PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner);
    let changed = *current != Some(facts);
    *current = Some(facts);
    drop(current);
    if changed {
        super::wake_collector();
    }
}

fn published() -> UpdateCheckFacts {
    PUBLISHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Dependencies,
    RustReleases,
    OfficialUpdates,
}

impl Check {
    fn source(self) -> &'static str {
        match self {
            Self::Dependencies => super::DEPENDENCY_SOURCE,
            Self::RustReleases => super::rust_toolchain::SOURCE,
            Self::OfficialUpdates => super::official_updates::SOURCE,
        }
    }

    fn switched_on(self, choices: Preferences) -> bool {
        match self {
            Self::Dependencies => choices.dependency_updates,
            Self::RustReleases => choices.rust_releases,
            Self::OfficialUpdates => choices.official_updates,
        }
    }

    fn expected_since(self, facts: &UpdateCheckFacts) -> Option<u64> {
        match self {
            Self::Dependencies => facts.dependencies_expected_since,
            Self::RustReleases => facts.rust_expected_since,
            Self::OfficialUpdates => facts.official_expected_since,
        }
    }

    fn subject(self) -> &'static str {
        match self {
            Self::Dependencies => "dependency updates",
            Self::RustReleases => "new Rust releases",
            Self::OfficialUpdates => "official SeedDesk updates",
        }
    }

    /// Its switch, as Settings → Network names it, within a sentence.
    fn switch(self) -> &'static str {
        match self {
            Self::Dependencies => "dependency update checks",
            Self::RustReleases => "Rust release checks",
            Self::OfficialUpdates => "official SeedDesk update checks",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    /// At this many seconds since the epoch.
    At(u64),
    Never,
    /// The notice does not say. One written before notices said is as old as
    /// its file, which its scan rewrote on every success.
    Unstated,
}

impl Checked {
    /// A notice's `checked_unix`: present or not, and `null` for never.
    pub fn stated(seconds: Option<Option<f64>>) -> Self {
        match seconds {
            Some(Some(seconds)) => Self::At(seconds.max(0.0) as u64),
            Some(None) => Self::Never,
            None => Self::Unstated,
        }
    }
}

pub struct Circumstances {
    /// Wall time, in seconds since the epoch.
    pub now: u64,
    /// The person's choices as this collector reads them, or `None` when it
    /// cannot read them. Without Maintainer Mode they keep the checks of
    /// SeedDesk's own sources off ([`Preferences::for_maintainer_mode`]).
    pub choices: Option<Preferences>,
    pub facts: UpdateCheckFacts,
    /// Whether the Mutator published Maintainer Mode as on: only then do the
    /// results about SeedDesk's own sources concern the person.
    pub maintainer_mode: bool,
}

impl Circumstances {
    pub fn of(home: &Path) -> Self {
        let maintainer_mode = network_activity::read_maintainer_mode(home);
        Self {
            now: seeddesk_core::clock::wall_since_epoch().as_secs(),
            choices: network_activity::read(&network_activity::path_for_home(home))
                .ok()
                .map(|choices| choices.for_maintainer_mode(maintainer_mode)),
            facts: published(),
            maintainer_mode,
        }
    }
}

/// Reads rows and freshness from `path`: unparseable notices fall back to file mtime and unopenable
/// ones yield no result, letting the collector retain prior rows until `STALE_AFTER` elapses before
/// showing out-of-date.
pub fn current_rows(
    check: Check,
    path: &Path,
    limit: u64,
    at: &Circumstances,
    parse: impl FnOnce(&[u8]) -> Result<(Vec<Warning>, Checked)>,
) -> Result<Vec<Warning>> {
    let (reading, written) = match read_dated_notice(path, limit) {
        Ok(None) => return Ok(judged(check, Vec::new(), None, at)),
        Ok(Some((bytes, written))) => (parse(&bytes), Some(written)),
        Err(error) => (Err(error), None),
    };
    match reading {
        Ok((rows, checked)) => {
            let checked = match checked {
                Checked::At(seconds) => Some(seconds),
                Checked::Never => None,
                Checked::Unstated => written,
            };
            Ok(judged(check, rows, checked, at))
        }
        Err(error) => {
            let rows = judged(check, Vec::new(), written, at);
            if rows.is_empty() {
                Err(error)
            } else {
                Ok(rows)
            }
        }
    }
}

/// The rows a check raises now: `rows`, what its notice offers, while that
/// result is current. `checked` is when the check last succeeded, `None` for
/// a check with no result, which is dated from when it was first expected.
pub fn judged(
    check: Check,
    rows: Vec<Warning>,
    checked: Option<u64>,
    at: &Circumstances,
) -> Vec<Warning> {
    let Some(since) = checked.or_else(|| check.expected_since(&at.facts)) else {
        return rows;
    };
    // Age is a real input too. Wake when a current result becomes stale, or
    // an implausibly future-dated result first becomes current again.
    let deadline = if since > at.now && since - at.now >= STALE_AFTER {
        since.saturating_sub(STALE_AFTER).saturating_add(1)
    } else {
        since.saturating_add(STALE_AFTER)
    };
    if deadline > at.now {
        NEXT_REFRESH.set(Some(
            NEXT_REFRESH
                .get()
                .map_or(deadline, |next| next.min(deadline)),
        ));
    }
    // A result dated as far in the future as a stale one is in the past says
    // nothing about when the check last succeeded either.
    if at.now.abs_diff(since) < STALE_AFTER {
        return rows;
    }
    let day = day(since, at.now);
    if at
        .choices
        .is_some_and(|choices| !check.switched_on(choices))
    {
        return rows
            .into_iter()
            .map(|mut row| {
                row.update_check_note = Some(format!(
                    "{} last checked on {day}; checks are off.",
                    check.subject()
                ));
                row.detail = bounded_line(
                    &format!(
                        "Last checked on {day}; {} are off in Settings → Network. {}",
                        check.switch(),
                        row.detail
                    ),
                    MAX_WARNING_DETAIL_CHARS,
                );
                row
            })
            .collect();
    }
    let why = if at.choices.is_none() || at.facts.choices_unreadable {
        "SeedDesk could not read your choices for automatic checks, so it stopped checking."
    } else {
        match at.facts.last_outcome {
            Some(BackgroundJobOutcome::Failed) => {
                "The last check failed. SeedDesk tries again every few minutes; make sure this computer is online."
            }
            Some(BackgroundJobOutcome::TimedOut) => {
                "The last check took too long and was stopped. SeedDesk tries again every few minutes; make sure this computer is online."
            }
            Some(BackgroundJobOutcome::Completed) | None => {
                "No check has succeeded since then; make sure this computer is online."
            }
        }
    };
    let hidden = if checked.is_some() && !rows.is_empty() {
        " What it found then is hidden because it may be out of date."
    } else {
        ""
    };
    let Some(mut row) = Warning::new(
        check.source(),
        OUT_OF_DATE_KEY,
        &format!(
            "SeedDesk could not check for {} since {day}",
            check.subject()
        ),
        &format!("{why}{hidden} Press to open Settings → Network activity."),
    ) else {
        return Vec::new();
    };
    row.application = Some(seeddesk_core::shell_protocol::SETTINGS_APPLICATION_ID.to_owned());
    row.section = Some(NETWORK_ACTIVITY_SECTION.to_owned());
    vec![row]
}

/// The local calendar day `seconds` falls on, as "6 October", with its year
/// when that is not the year `now` falls in.
fn day(seconds: u64, now: u64) -> String {
    let local = |seconds: u64| {
        libc::time_t::try_from(seconds)
            .ok()
            .and_then(seeddesk_core::clock::local_time)
    };
    let Some(day) = local(seconds) else {
        return "a date this computer cannot show".to_owned();
    };
    let month =
        seeddesk_locale::formatting::english_month_name(u8::try_from(day.tm_mon + 1).unwrap_or(12));
    if local(now).is_some_and(|now| now.tm_year == day.tm_year) {
        format!("{} {month}", day.tm_mday)
    } else {
        format!("{} {month} {}", day.tm_mday, i64::from(day.tm_year) + 1900)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::clock::harness::HarnessClock;
    use std::time::{Duration, UNIX_EPOCH};

    /// `2026-01-01 12:00:00 UTC`, where the harness's wall time starts. Outside
    /// the harness the machine's zone names its day, so only the sealed test
    /// spells it out.
    const START: u64 = 1_767_268_800;

    #[test]
    fn official_check_freshness_is_independent_and_disabled_results_stay_dated() {
        let commit = "a".repeat(40);
        let mut facts = UpdateCheckFacts::default();
        facts.note_choices(
            Some(Preferences {
                official_updates: true,
                ..Preferences::DISABLED
            }),
            START,
        );
        assert_eq!(facts.official_expected_since, Some(START));
        assert_eq!(facts.dependencies_expected_since, None);
        let circumstances = Circumstances {
            now: START + STALE_AFTER,
            choices: Some(Preferences::ENABLED),
            facts,
            maintainer_mode: true,
        };
        let stale = judged(
            Check::OfficialUpdates,
            vec![super::super::official_for_test(&commit)],
            Some(START),
            &circumstances,
        );
        assert_eq!(stale.len(), 1);
        assert!(stale[0]
            .title
            .contains("could not check for official SeedDesk updates"));
        assert!(stale[0].official_update_key().is_none());
        let off = Circumstances {
            choices: Some(Preferences::DISABLED),
            ..circumstances
        };
        let dated = judged(
            Check::OfficialUpdates,
            vec![super::super::official_for_test(&commit)],
            Some(START),
            &off,
        );
        assert!(dated[0].detail.contains("checks are off"));
        assert!(dated[0].official_update_key().is_some());
        facts.note_choices(Some(Preferences::DISABLED), START + 1);
        assert_eq!(facts.official_expected_since, None);
    }
    const OFFER: &str = "0123456789abcdef0123456789abcdef";

    fn offer() -> Vec<Warning> {
        Warning::new(
            super::super::DEPENDENCY_SOURCE,
            OFFER,
            "SeedDesk dependency updates available",
            "3 automatic changes; 0 raised requirements. Open the update chat in Mutator to apply them.",
        )
        .into_iter()
        .collect()
    }

    fn at(now: u64, choices: Option<Preferences>, facts: UpdateCheckFacts) -> Circumstances {
        Circumstances {
            now,
            choices,
            facts,
            maintainer_mode: true,
        }
    }

    fn on() -> Option<Preferences> {
        Some(Preferences::ENABLED)
    }

    fn off() -> Option<Preferences> {
        Some(Preferences::DISABLED)
    }

    fn out_of_date(rows: &[Warning]) -> &Warning {
        let [row] = rows else {
            panic!("one out-of-date row, not {rows:?}")
        };
        assert_eq!(row.key, OUT_OF_DATE_KEY);
        row
    }

    fn home_with(dependencies: Option<f64>, rust: Option<Option<f64>>) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join(".local/state/seeddesk");
        std::fs::create_dir_all(&state).unwrap();
        // These results are SeedDesk's own, which only Maintainer Mode shows.
        seeddesk_atomic_file::write(
            network_activity::maintainer_mode_path(home.path()),
            serde_json::to_vec(&network_activity::MaintainerModeDocument::new(true)).unwrap(),
        )
        .unwrap();
        if let Some(checked) = dependencies {
            seeddesk_atomic_file::write(
                state.join("dependency-updates.json"),
                serde_json::to_vec(&serde_json::json!({
                    "schema": 1, "checked_unix": checked,
                    "notice": {"key": OFFER, "detail": "3 automatic changes. Open the update chat in Mutator."},
                }))
                .unwrap(),
            )
            .unwrap();
        }
        let mut document = serde_json::json!({"schema": 1, "root": "/repo", "notice": null});
        if let Some(checked) = rust {
            document["checked_unix"] = serde_json::json!(checked);
        }
        seeddesk_atomic_file::write(
            state.join("rust-toolchain-upgrade.json"),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        home
    }

    fn choose(home: &Path, text: &str) {
        let path = network_activity::path_for_home(home);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, text).unwrap();
    }

    #[test]
    fn a_current_result_shows_as_it_is_and_an_old_one_never_does() {
        let fresh = judged(
            Check::Dependencies,
            offer(),
            Some(START),
            &at(START + STALE_AFTER - 1, on(), UpdateCheckFacts::default()),
        );
        assert_eq!(fresh, offer());
        let stale = judged(
            Check::Dependencies,
            offer(),
            Some(START),
            &at(START + STALE_AFTER, on(), UpdateCheckFacts::default()),
        );
        let row = out_of_date(&stale);
        assert_eq!(
            row.title,
            format!(
                "SeedDesk could not check for dependency updates since {}",
                day(START, START + STALE_AFTER)
            )
        );
        assert!(row.detail.contains("hidden because it may be out of date"));
        assert!(row
            .detail
            .ends_with("Press to open Settings → Network activity."));
        assert_eq!(row.dependency_update_key(), None, "it offers no upgrade");
        assert_eq!(row.application.as_deref(), Some("settings"));
        assert_eq!(row.section.as_deref(), Some(NETWORK_ACTIVITY_SECTION));
        assert_ne!(row.identity(), offer()[0].identity());
        // A date as far in the future is no evidence of a current result.
        assert_eq!(
            judged(
                Check::Dependencies,
                offer(),
                Some(START + STALE_AFTER),
                &at(START, on(), UpdateCheckFacts::default())
            )[0]
            .key,
            OUT_OF_DATE_KEY
        );
        let a_year_on = START + 400 * 24 * 60 * 60;
        assert!(day(START, a_year_on).ends_with(" 2026"));
        assert!(!day(START, START).contains("2026"));
    }

    #[test]
    fn checks_the_person_switched_off_keep_their_last_result_dated_and_raise_no_failure() {
        let first = day(START, START + 3 * STALE_AFTER);
        let rows = judged(
            Check::Dependencies,
            offer(),
            Some(START),
            &at(START + 3 * STALE_AFTER, off(), UpdateCheckFacts::default()),
        );
        let [row] = rows.as_slice() else {
            panic!("the old offer stands")
        };
        assert_eq!(row.key, OFFER);
        assert_eq!(row.title, offer()[0].title);
        assert_eq!(
            row.detail,
            format!(
                "Last checked on {first}; dependency update checks are off in Settings → Network. {}",
                offer()[0].detail
            )
        );
        assert_eq!(
            row.identity(),
            offer()[0].identity(),
            "a deletion still holds"
        );
        // Only its own switch counts.
        let dependencies_only_off = Some(Preferences {
            dependency_updates: false,
            ..Preferences::ENABLED
        });
        assert_eq!(
            judged(
                Check::Dependencies,
                offer(),
                Some(START),
                &at(
                    START + STALE_AFTER,
                    dependencies_only_off,
                    UpdateCheckFacts::default()
                ),
            )[0]
            .key,
            OFFER
        );
        assert_eq!(
            out_of_date(&judged(
                Check::RustReleases,
                Vec::new(),
                Some(START),
                &at(
                    START + STALE_AFTER,
                    dependencies_only_off,
                    UpdateCheckFacts::default()
                ),
            ))
            .title,
            format!("SeedDesk could not check for new Rust releases since {first}")
        );
        // Switched off with nothing found, there is nothing to say.
        assert!(judged(
            Check::RustReleases,
            Vec::new(),
            Some(START),
            &at(START + STALE_AFTER, off(), UpdateCheckFacts::default()),
        )
        .is_empty());
    }

    /// A fresh installation never switched a check on: nothing is expected
    /// and nothing found, so the panel raises nothing at all, however long
    /// it waits, and a result from before the checks were off stands dated.
    #[test]
    fn a_check_never_switched_on_claims_nothing_and_reports_no_failure() {
        let never_chosen = Some(Preferences::default());
        let mut facts = UpdateCheckFacts::default();
        facts.note_choices(never_chosen, START);
        assert_eq!(
            facts,
            UpdateCheckFacts::default(),
            "nothing is expected and nothing is unreadable"
        );
        for check in [Check::Dependencies, Check::RustReleases] {
            for now in [START, START + STALE_AFTER, START + 100 * STALE_AFTER] {
                assert!(
                    judged(check, Vec::new(), None, &at(now, never_chosen, facts)).is_empty(),
                    "{check:?} raises nothing at {now}"
                );
            }
        }
        let rows = judged(
            Check::Dependencies,
            offer(),
            Some(START),
            &at(START + 3 * STALE_AFTER, never_chosen, facts),
        );
        let [row] = rows.as_slice() else {
            panic!("the old offer stands, and only it: {rows:?}")
        };
        assert_eq!(row.key, OFFER, "no failure row");
        assert!(row.detail.starts_with(&format!(
            "Last checked on {}; dependency update checks are off in Settings → Network.",
            day(START, START + 3 * STALE_AFTER)
        )));
        assert!(judged(
            Check::RustReleases,
            Vec::new(),
            Some(START),
            &at(START + 3 * STALE_AFTER, never_chosen, facts),
        )
        .is_empty());
    }

    #[test]
    fn unreadable_choices_are_a_failure_never_the_switch_being_off() {
        let scheduler_could_not_read = UpdateCheckFacts {
            choices_unreadable: true,
            ..UpdateCheckFacts::default()
        };
        for circumstances in [
            at(START + STALE_AFTER, on(), scheduler_could_not_read),
            at(START + STALE_AFTER, None, UpdateCheckFacts::default()),
        ] {
            let rows = judged(Check::Dependencies, offer(), Some(START), &circumstances);
            assert!(out_of_date(&rows)
                .detail
                .starts_with("SeedDesk could not read your choices for automatic checks"));
        }
        // While the result is current, the unreadable choices are not news.
        assert_eq!(
            judged(
                Check::Dependencies,
                offer(),
                Some(START),
                &at(START + 60, None, scheduler_could_not_read)
            ),
            offer()
        );
    }

    #[test]
    fn the_out_of_date_row_says_why_where_the_desktop_knows() {
        for (outcome, opening) in [
            (Some(BackgroundJobOutcome::Failed), "The last check failed."),
            (
                Some(BackgroundJobOutcome::TimedOut),
                "The last check took too long",
            ),
            (
                Some(BackgroundJobOutcome::Completed),
                "No check has succeeded since then",
            ),
            (None, "No check has succeeded since then"),
        ] {
            let facts = UpdateCheckFacts {
                last_outcome: outcome,
                rust_expected_since: Some(START),
                ..UpdateCheckFacts::default()
            };
            for (check, rows) in [
                (Check::Dependencies, offer()),
                (Check::RustReleases, Vec::new()),
            ] {
                for checked in [Some(START), None] {
                    let found = checked.is_some() && !rows.is_empty();
                    let judged = judged(
                        check,
                        if checked.is_some() {
                            rows.clone()
                        } else {
                            Vec::new()
                        },
                        checked,
                        &at(START + STALE_AFTER, on(), facts),
                    );
                    if checked.is_none() && check == Check::Dependencies {
                        assert!(judged.is_empty(), "nothing dates it");
                        continue;
                    }
                    let row = out_of_date(&judged);
                    assert!(
                        row.detail.starts_with(opening),
                        "{outcome:?}: {}",
                        row.detail
                    );
                    assert_eq!(row.detail.contains("hidden"), found);
                    assert!(
                        row.detail.chars().count() < MAX_WARNING_DETAIL_CHARS,
                        "every word fits: {}",
                        row.detail
                    );
                    assert!(row.dependency_update_key().is_none());
                    assert!(row.rust_toolchain_upgrade().is_none());
                }
            }
        }
    }

    #[test]
    fn a_check_that_never_succeeded_is_dated_from_when_it_was_expected() {
        let mut facts = UpdateCheckFacts::default();
        assert!(
            judged(
                Check::Dependencies,
                Vec::new(),
                None,
                &at(START + 10 * STALE_AFTER, on(), facts)
            )
            .is_empty(),
            "nobody expected it yet"
        );
        facts.note_choices(None, START);
        facts.note_choices(on(), START + 60);
        assert_eq!(facts.dependencies_expected_since, Some(START));
        assert!(!facts.choices_unreadable);
        assert!(judged(
            Check::Dependencies,
            Vec::new(),
            None,
            &at(START + STALE_AFTER - 1, on(), facts)
        )
        .is_empty());
        assert_eq!(
            out_of_date(&judged(
                Check::Dependencies,
                Vec::new(),
                None,
                &at(START + STALE_AFTER, on(), facts)
            ))
            .title,
            format!(
                "SeedDesk could not check for dependency updates since {}",
                day(START, START + STALE_AFTER)
            )
        );
        // Switching a check off forgets when it was expected.
        facts.note_choices(
            Some(Preferences {
                rust_releases: false,
                ..Preferences::ENABLED
            }),
            START + 120,
        );
        assert_eq!(facts.rust_expected_since, None);
        assert_eq!(facts.dependencies_expected_since, Some(START));
        facts.note_choices(None, START + 180);
        assert_eq!(facts.rust_expected_since, Some(START + 180));
        assert!(facts.choices_unreadable);
    }

    #[test]
    fn a_result_goes_out_of_date_on_the_manual_clock_and_a_fresh_one_clears_it() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(directory.path());
        let now = || seeddesk_core::clock::wall_since_epoch().as_secs();
        assert_eq!(now(), START);
        let home = home_with(Some(START as f64), Some(Some(START as f64)));
        choose(
            home.path(),
            &serde_json::to_string(&Preferences::ENABLED).unwrap(),
        );
        let read = |home: &Path| {
            let at = Circumstances::of(home);
            let mut rows = super::super::Dependencies::read(home, &at).unwrap();
            rows.extend(super::super::rust_toolchain::RustToolchain::read(home, &at).unwrap());
            rows
        };
        let fresh = read(home.path());
        assert_eq!(fresh.len(), 1);
        assert_eq!(
            fresh[0].dependency_update_key(),
            Some(format!("updates:{OFFER}:-").as_str())
        );

        clock.advance(Duration::from_secs(STALE_AFTER - 1));
        assert_eq!(read(home.path()), fresh);

        clock.advance(Duration::from_secs(1));
        let stale = read(home.path());
        assert_eq!(
            stale
                .iter()
                .map(|row| (row.key.as_str(), row.title.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    OUT_OF_DATE_KEY,
                    "SeedDesk could not check for dependency updates since 1 January"
                ),
                (
                    OUT_OF_DATE_KEY,
                    "SeedDesk could not check for new Rust releases since 1 January"
                ),
            ]
        );

        choose(
            home.path(),
            r#"{"schema":1,"dependency_updates":false,"rust_releases":false}"#,
        );
        let switched_off = read(home.path());
        assert_eq!(
            switched_off.len(),
            1,
            "the old offer stands; Rust found nothing"
        );
        assert_eq!(switched_off[0].key, fresh[0].key);
        assert!(switched_off[0]
            .detail
            .starts_with("Last checked on 1 January; dependency update checks are off"));

        choose(home.path(), "broken");
        let unreadable = read(home.path());
        assert_eq!(unreadable.len(), 2);
        assert!(unreadable.iter().all(|row| row
            .detail
            .starts_with("SeedDesk could not read your choices")));

        // Choices nobody saved leave every check off, exactly as switching
        // them off does: the old offer stands, dated, and nothing failed.
        std::fs::remove_file(network_activity::path_for_home(home.path())).unwrap();
        assert_eq!(read(home.path()), switched_off);

        let home = home_with(Some(now() as f64), Some(Some(now() as f64)));
        assert_eq!(read(home.path()), fresh, "a fresh check clears it");
    }

    /// Notices from before they said when their check succeeded are as old as
    /// their files, and one this version cannot read cannot keep an old
    /// result standing either.
    #[test]
    fn a_notice_that_does_not_say_is_as_old_as_its_file() {
        let home = home_with(None, None);
        let path = home
            .path()
            .join(".local/state/seeddesk/rust-toolchain-upgrade.json");
        let written_at = |path: &Path| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(START))
                .unwrap();
        };
        written_at(&path);
        let read = |now| {
            super::super::rust_toolchain::RustToolchain::read(
                home.path(),
                &at(now, on(), UpdateCheckFacts::default()),
            )
        };
        assert!(read(START + STALE_AFTER - 1).unwrap().is_empty());
        out_of_date(&read(START + STALE_AFTER).unwrap());

        seeddesk_atomic_file::write(&path, "partial").unwrap();
        written_at(&path);
        assert!(
            read(START + 60).is_err(),
            "the last rows stand while they may still be current"
        );
        out_of_date(&read(START + STALE_AFTER).unwrap());

        let never = br#"{"schema":1,"root":"/repo","notice":null,"checked_unix":null}"#;
        seeddesk_atomic_file::write(&path, never).unwrap();
        written_at(&path);
        assert!(
            read(START + STALE_AFTER).unwrap().is_empty(),
            "never checked, and nobody expected it: nothing to date it from"
        );
    }
}
