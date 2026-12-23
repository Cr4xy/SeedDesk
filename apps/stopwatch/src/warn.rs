//! Level-triggered desktop warnings (cleared immediately when false, and suppressed while a window
//! is open). Written solely by the background owner via WarningList so rows reflect one consistent
//! clock state.

use std::path::Path;

use seeddesk_app_services::localtime::TimeZone;
use seeddesk_app_services::warnings::{Warning, WarningList};

use crate::format::{phrase, time_of_day};
use crate::model::{label_of, Session};
use crate::store::Result;

const APPLICATION: &str = "stopwatch";

/// Key prefix for missed countdowns; each expiry gets a unique key so dismissing one does not
/// suppress or collide with the next.
pub const RANG_KEY: &str = "countdown-rang";
pub const RUNNING_KEY: &str = "stopwatch-running";
pub const UNREAD_KEY: &str = "clocks-unread";
pub const UNSAVED_KEY: &str = "clocks-unsaved";
pub const UNNOTIFIED_KEY: &str = "notification-failed";

/// Background clock and notification errors; displayed by the window when open, or published as
/// warning rows otherwise.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trouble {
    pub unread: Option<String>,
    pub unsaved: Option<String>,
    pub unnotified: Option<String>,
}

impl Trouble {
    /// The rows, most pressing first.
    fn rows(&self) -> Vec<Warning> {
        [
            (
                UNREAD_KEY,
                "The saved clocks could not be read",
                "Stopwatch keeps trying and saves nothing over them until it can. Their countdowns are not watched meanwhile: {reason}",
                &self.unread,
            ),
            (
                UNSAVED_KEY,
                "The clocks have not been saved",
                "Stopwatch keeps trying: {reason}",
                &self.unsaved,
            ),
            (
                UNNOTIFIED_KEY,
                "A finished countdown could not be announced",
                "Its notification could not be shown: {reason}",
                &self.unnotified,
            ),
        ]
        .into_iter()
        .filter_map(|(key, title, detail, reason)| {
            reason.as_ref().map(|reason| {
                Warning::new(
                    key,
                    crate::locale::text(title),
                    crate::locale::message(detail, &[("reason", reason)]),
                )
            })
        })
        .collect()
    }
}

fn rows(session: &Session, window_open: bool, zone: &TimeZone, trouble: &Trouble) -> Vec<Warning> {
    if window_open {
        return Vec::new();
    }
    let mut rows = trouble.rows();
    let available = seeddesk_app_services::warnings::MAX_WARNINGS
        - rows.len()
        - usize::from(session.stopwatch.is_running());
    let visible = if session.missed.len() > available {
        available - 1
    } else {
        session.missed.len()
    };
    let mut missed: Vec<_> = session.missed.iter().collect();
    missed.sort_by_key(|missed| std::cmp::Reverse(missed.at));
    let mut occurrences = std::collections::BTreeMap::<_, usize>::new();
    for missed in missed.iter().take(visible) {
        let ordinal = occurrences.entry(missed.at).or_default();
        // Keep the existing key for the first record. Stable append order
        // gives simultaneous expiries their own keys on every publication.
        let key = if *ordinal == 0 {
            format!("{RANG_KEY}:{}", missed.at)
        } else {
            format!("{RANG_KEY}:{}:{ordinal}", missed.at)
        };
        *ordinal += 1;
        rows.push(Warning {
            section: Some(crate::activation::SECTION_COUNTDOWN.to_owned()),
            ..Warning::new(
                key,
                crate::locale::text("A countdown ran out while Stopwatch was closed"),
                crate::locale::message(
                    "{name} was set for {duration} and finished at {time}",
                    &[
                        (
                            "name",
                            &(seeddesk_app_documents::markup::shortened(
                                label_of(&missed.name),
                                crate::lock_card::MAX_TEXT_CHARS - 1,
                            ))
                            .to_string(),
                        ),
                        ("duration", &(phrase(missed.total)).to_string()),
                        ("time", &(time_of_day(missed.at, zone)).to_string()),
                    ],
                ),
            )
        });
    }
    if missed.len() > visible {
        rows.push(Warning {
            section: Some(crate::activation::SECTION_COUNTDOWN.to_owned()),
            ..Warning::new(
                "countdowns-more",
                crate::locale::message(
                    "{count} more countdowns",
                    &[("count", &(missed.len() - visible).to_string())],
                ),
                crate::locale::text("Open Stopwatch to see them"),
            )
        });
    }
    if let Some(since) = session.stopwatch.since {
        rows.push(Warning {
            section: Some(crate::activation::SECTION_STOPWATCH.to_owned()),
            ..Warning::new(
                RUNNING_KEY,
                crate::locale::text("The stopwatch is still running"),
                crate::locale::message(
                    "It was started at {time}",
                    &[("time", &(time_of_day(since, zone)).to_string())],
                ),
            )
        });
    }
    rows
}

#[cfg(test)]
pub fn document(session: &Session, window_open: bool, zone: &TimeZone) -> Result<String> {
    WarningList::document(&rows(session, window_open, zone, &Trouble::default()))
}

#[cfg(test)]
#[must_use]
pub fn path(home: &Path) -> std::path::PathBuf {
    WarningList::below(home, APPLICATION).path().to_owned()
}

/// Writes the warning document only if its content changed; returns whether anything was written.
pub fn publish(
    home: &Path,
    session: &Session,
    window_open: bool,
    zone: &TimeZone,
    trouble: &Trouble,
) -> Result<bool> {
    WarningList::below(home, APPLICATION).publish(&rows(session, window_open, zone, trouble))
}

#[cfg(test)]
mod tests {
    use super::{
        document, path, publish, rows, Trouble, RANG_KEY, RUNNING_KEY, UNNOTIFIED_KEY, UNREAD_KEY,
        UNSAVED_KEY,
    };
    use crate::format::MINUTE;
    use crate::model::{Missed, Session};
    use crate::store::scratch;
    use seeddesk_app_services::localtime::TimeZone;
    use seeddesk_app_services::warnings::Warning;

    const AFTERNOON: u64 = (14 * 3_600 + 32 * 60) * 1_000;

    fn missed(name: &str, total: u64, at: u64) -> Missed {
        Missed {
            name: name.to_owned(),
            total,
            at,
        }
    }

    /// Warning rows evaluated in UTC so written times are machine-independent.
    fn rows_for(session: &Session, open: bool, trouble: &Trouble) -> Vec<Warning> {
        rows(session, open, &TimeZone::utc(), trouble)
    }

    #[test]
    fn a_clock_nobody_is_worrying_about_states_no_warnings() {
        let session = Session::default();
        assert!(rows_for(&session, false, &Trouble::default()).is_empty());
        let encoded = document(&session, false, &TimeZone::utc()).expect("a document");
        assert!(encoded.contains("\"warnings\": []"), "{encoded}");
        assert!(encoded.contains("\"schema\": 1"), "{encoded}");
    }

    #[test]
    fn a_countdown_that_rang_with_nobody_there_is_still_true_afterwards() {
        let session = Session {
            missed: vec![missed("Pasta", 5 * MINUTE, AFTERNOON)],
            ..Session::default()
        };
        let rows = rows_for(&session, false, &Trouble::default());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, format!("{RANG_KEY}:{AFTERNOON}"));
        assert_eq!(
            rows[0].title,
            "A countdown ran out while Stopwatch was closed"
        );
        assert_eq!(
            rows[0].detail,
            "Pasta was set for 5 minutes and finished at 14:32"
        );
    }

    #[test]
    fn every_missed_countdown_is_its_own_row_under_its_own_key() {
        let session = Session {
            missed: vec![
                missed("Pasta", 5 * MINUTE, AFTERNOON),
                missed("", MINUTE, AFTERNOON + 3 * MINUTE),
            ],
            ..Session::default()
        };
        let rows = rows_for(&session, false, &Trouble::default());
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].key, rows[1].key);
        assert!(rows[1].key.starts_with(RANG_KEY));
        assert_eq!(
            rows.iter()
                .find(|row| row.key == format!("{RANG_KEY}:{}", AFTERNOON + 3 * MINUTE))
                .unwrap()
                .detail,
            "Countdown was set for 1 minute and finished at 14:35",
            "one nobody named is still called something"
        );
    }

    #[test]
    fn countdowns_finishing_together_keep_distinct_stable_warning_keys() {
        let session = Session {
            missed: vec![
                missed("Tea", MINUTE, AFTERNOON),
                missed("Pasta", 5 * MINUTE, AFTERNOON),
            ],
            ..Session::default()
        };
        let first = rows_for(&session, false, &Trouble::default());
        let again = rows_for(&session, false, &Trouble::default());
        assert_eq!(first.len(), 2);
        assert_ne!(first[0].key, first[1].key);
        assert_eq!(first[0].key, format!("{RANG_KEY}:{AFTERNOON}"));
        assert_eq!(
            first.iter().map(|row| &row.key).collect::<Vec<_>>(),
            again.iter().map(|row| &row.key).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_clock_left_running_says_when_it_was_started() {
        let mut session = Session::default();
        session.stopwatch.start(AFTERNOON);
        let rows = rows_for(&session, false, &Trouble::default());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, RUNNING_KEY);
        assert_eq!(rows[0].detail, "It was started at 14:32");
    }

    #[test]
    fn nothing_is_warned_about_while_somebody_is_looking_at_it() {
        let mut session = Session::default();
        session.stopwatch.start(AFTERNOON);
        session.missed.push(missed("", MINUTE, AFTERNOON));
        assert_eq!(rows_for(&session, false, &Trouble::default()).len(), 2);
        assert!(
            rows_for(&session, true, &Trouble::default()).is_empty(),
            "the window in front of somebody is not a row on a list"
        );
    }

    #[test]
    fn the_document_is_written_once_and_then_only_when_it_changes() {
        let home = scratch("warnings");
        let utc = TimeZone::utc();
        let mut session = Session::default();
        session.stopwatch.start(AFTERNOON);

        assert!(publish(&home, &session, false, &utc, &Trouble::default()).expect("a write"));
        let written = std::fs::read_to_string(path(&home)).expect("the document");
        assert!(written.contains(RUNNING_KEY), "{written}");
        assert!(
            !publish(&home, &session, false, &utc, &Trouble::default()).expect("no write"),
            "nothing changed, so nothing is written"
        );

        session.stopwatch.stop(AFTERNOON + 1_000);
        assert!(publish(&home, &session, false, &utc, &Trouble::default()).expect("a write"));
        let written = std::fs::read_to_string(path(&home)).expect("the document");
        assert!(!written.contains(RUNNING_KEY), "{written}");
        assert!(written.contains("\"warnings\": []"), "{written}");
    }

    #[test]
    fn the_document_is_where_the_desktop_looks_for_this_app() {
        let path = path(std::path::Path::new("/home/somebody"));
        assert_eq!(
            path,
            std::path::PathBuf::from(
                "/home/somebody/.local/state/seeddesk/warnings/stopwatch.json"
            )
        );
    }
    #[test]
    fn a_large_missed_list_keeps_urgent_rows_and_a_remainder_in_one_document() {
        let session = Session {
            missed: (0..100)
                .map(|at| Missed {
                    name: "🕰".repeat(300),
                    total: MINUTE,
                    at,
                })
                .collect(),
            ..Session::default()
        };
        let kept = rows_for(&session, false, &Trouble::default());
        assert_eq!(kept.len(), seeddesk_app_services::warnings::MAX_WARNINGS);
        assert!(kept[0].key.ends_with(":99"));
        assert_eq!(kept.last().unwrap().title, "69 more countdowns");
        assert!(document(&session, false, &TimeZone::utc()).is_ok());
        assert_eq!(
            session.missed.len(),
            100,
            "a public summary never cuts the session"
        );
    }
    #[test]
    fn trouble_keeping_the_clocks_comes_first_and_only_while_no_window_says_it() {
        let mut session = Session::default();
        session.stopwatch.start(0);
        let trouble = Trouble {
            unread: Some("Input/output error".into()),
            unsaved: Some("No space left on device".into()),
            unnotified: Some("The desktop is not answering".into()),
        };
        let shown = rows_for(&session, false, &trouble);
        let keys: Vec<_> = shown.iter().map(|row| row.key.as_str()).collect();
        assert_eq!(keys, [UNREAD_KEY, UNSAVED_KEY, UNNOTIFIED_KEY, RUNNING_KEY]);
        assert!(shown[0].detail.ends_with("Input/output error"));
        assert!(shown[1].detail.ends_with("No space left on device"));
        assert!(rows_for(&session, true, &trouble).is_empty());
        let partly = Trouble {
            unsaved: Some("No space left on device".into()),
            ..Trouble::default()
        };
        assert_eq!(rows_for(&session, false, &partly)[0].key, UNSAVED_KEY);
        assert_eq!(rows_for(&session, false, &partly)[0].section, None);
    }

    #[test]
    fn warning_rows_target_the_matching_tab_section() {
        let mut session = Session {
            missed: (0..40)
                .map(|at| missed("Tea", MINUTE, AFTERNOON + at))
                .collect(),
            ..Session::default()
        };
        session.stopwatch.start(AFTERNOON);
        let rows = rows_for(&session, false, &Trouble::default());
        assert_eq!(
            rows.first().unwrap().section.as_deref(),
            Some(crate::activation::SECTION_COUNTDOWN)
        );
        let more = rows.iter().find(|r| r.key == "countdowns-more").unwrap();
        assert_eq!(
            more.section.as_deref(),
            Some(crate::activation::SECTION_COUNTDOWN)
        );
        let running = rows.iter().find(|r| r.key == RUNNING_KEY).unwrap();
        assert_eq!(
            running.section.as_deref(),
            Some(crate::activation::SECTION_STOPWATCH)
        );
    }
}
