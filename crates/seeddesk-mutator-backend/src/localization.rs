//! Mutator-owned non-UI localization helpers backed by `seeddesk-mutator-locale`.
use seeddesk_locale::{presentation, Language};

pub use seeddesk_mutator_locale::navigation::{
    format_message, plural_message, read_preferences, text, CATALOG,
};

pub fn message_time(at: crate::CivilTime, now: crate::CivilTime) -> String {
    let preferences = presentation::preferences();
    if preferences.language == Language::English && preferences.region.is_none() {
        return crate::message_time_label(at, now);
    }
    let civil = seeddesk_locale::Civil {
        year: at.year,
        month: at.month,
        day: at.day,
        hour: at.hour,
        minute: at.minute,
        second: 0,
    };
    let clock = preferences.display_time(civil, false);
    if (at.year, at.month, at.day) == (now.year, now.month, now.day) {
        clock
    } else {
        format!("{} {clock}", preferences.display_date(civil))
    }
}

pub fn done_fact(done: &crate::done::ChatDone, now_unix_ms: u64) -> String {
    let preferences = presentation::preferences();
    if preferences.language == Language::English && preferences.region.is_none() {
        return crate::done::fact_text(done, now_unix_ms);
    }
    let when = match (
        crate::local_civil_time(done.at_unix_ms),
        crate::local_civil_time(now_unix_ms),
    ) {
        (Some(at), Some(now)) => message_time(at, now),
        _ => text("An unknown time").to_owned(),
    };
    let key = match (done.by, done.landed) {
        (crate::done::DoneBy::Person, _) => "done.person",
        (crate::done::DoneBy::Agent, true) => "done.agent.landed",
        (crate::done::DoneBy::Agent, false) => "done.agent.pending",
    };
    format_message(key, &[("when", &when)])
}

pub fn restart_wait_status(commit: Option<&str>) -> String {
    commit.map_or_else(
        || text("Waiting for a SeedDesk restart").to_owned(),
        |commit| format_message("wait.restart.revision", &[("commit", &commit[..10])]),
    )
}

pub fn timed_wait_status(timer: &crate::timed_park::TimerWire, now_unix_ms: u64) -> String {
    let wake = match (
        crate::local_civil_time(timer.deadline_unix_ms),
        crate::local_civil_time(now_unix_ms),
    ) {
        (Some(at), Some(now)) => message_time(at, now),
        _ => text("An unknown time").to_owned(),
    };
    format_message("wait.timed", &[("time", &wake), ("reason", &timer.reason)])
}

pub fn release_check_wait_status(wait: &crate::release_check_wait::ReleaseCheckWaitWire) -> String {
    use crate::landing_wait::WakeOn;
    let count = wait.runs.len();
    if count == 1 {
        return format_message("wait.release_check.one", &[("check", wait.runs[0].label())]);
    }
    let mut labels = Vec::new();
    for run in &wait.runs {
        let label = run.label();
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    let count_text = count.to_string();
    if wait.wake_on == WakeOn::Any {
        if labels.len() <= 2 {
            let checks = labels.join(", ");
            return plural_message(
                "wait.release_check.any",
                count as u64,
                &[("count", &count_text), ("checks", &checks)],
            );
        }
        return plural_message(
            "wait.release_check.any_many",
            count as u64,
            &[("count", &count_text)],
        );
    }
    let done_text = wait.settled_count().to_string();
    if labels.len() <= 2 {
        let checks = labels.join(", ");
        return plural_message(
            "wait.release_check.all",
            count as u64,
            &[
                ("count", &count_text),
                ("checks", &checks),
                ("done", &done_text),
            ],
        );
    }
    plural_message(
        "wait.release_check.all_many",
        count as u64,
        &[("count", &count_text), ("done", &done_text)],
    )
}

pub fn landing_wait_status(wait: &crate::landing_wait::LandingWaitWire) -> String {
    use crate::landing_wait::{Until, WakeOn};
    let count = wait.chats.len();
    if wait.submission().is_some() {
        return text("Waiting for this chat's work to land").to_owned();
    }
    if wait.coordinator {
        return text("Waiting for a message from the coordinator").to_owned();
    }
    if wait.children && count == 0 {
        return text("Waiting for news from child chats").to_owned();
    }
    if wait.children {
        return plural_message(
            "wait.children",
            count as u64,
            &[("count", &count.to_string())],
        );
    }
    if wait.wake_on == WakeOn::Any {
        return plural_message("wait.any", count as u64, &[("count", &count.to_string())]);
    }
    if count == 1 {
        return text(if wait.until == Until::Done {
            "Waiting for another chat to be done"
        } else {
            "Waiting for another chat's work to land"
        })
        .to_owned();
    }
    plural_message(
        if wait.until == Until::Done {
            "wait.done"
        } else {
            "wait.landed"
        },
        count as u64,
        &[
            ("count", &count.to_string()),
            ("done", &wait.landed().to_string()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landing_wait::WakeOn;
    use crate::release_check_wait::{ReleaseCheckRunWire, ReleaseCheckWaitWire};

    fn run_wire(
        run_id: &str,
        check: &str,
        name: Option<&str>,
        settled: bool,
    ) -> ReleaseCheckRunWire {
        ReleaseCheckRunWire {
            run_id: run_id.to_owned(),
            check: check.to_owned(),
            check_name: name.map(str::to_owned),
            settled,
        }
    }

    #[test]
    fn release_check_wait_status_renders_plain_english_and_german() {
        let single = ReleaseCheckWaitWire {
            wake_on: WakeOn::All,
            runs: vec![run_wire(
                "20261216T210000Z-all-tests-a1b2c3",
                "all-tests",
                Some("All tests"),
                false,
            )],
        };
        let two_all = ReleaseCheckWaitWire {
            wake_on: WakeOn::All,
            runs: vec![
                run_wire(
                    "20261216T210000Z-all-tests-a1b2c3",
                    "all-tests",
                    Some("All tests"),
                    true,
                ),
                run_wire(
                    "20261216T210500Z-fresh-install-mint-d4e5f6",
                    "fresh-install-mint",
                    Some("Fresh install: Linux Mint"),
                    false,
                ),
            ],
        };
        let two_any = ReleaseCheckWaitWire {
            wake_on: WakeOn::Any,
            runs: two_all.runs.clone(),
        };
        let three_all = ReleaseCheckWaitWire {
            wake_on: WakeOn::All,
            runs: vec![
                two_all.runs[0].clone(),
                two_all.runs[1].clone(),
                run_wire(
                    "20261216T210600Z-fresh-install-ubuntu-010203",
                    "fresh-install-ubuntu",
                    None,
                    false,
                ),
            ],
        };
        let three_any = ReleaseCheckWaitWire {
            wake_on: WakeOn::Any,
            runs: three_all.runs.clone(),
        };

        presentation::with_preferences(
            &seeddesk_locale::Preferences {
                language: Language::English,
                ..Default::default()
            },
            || {
                assert_eq!(
                    release_check_wait_status(&single),
                    "Waiting for Release Gate: All tests"
                );
                assert_eq!(
                    release_check_wait_status(&two_all),
                    "Waiting for 2 Release Gate runs (All tests, Fresh install: Linux Mint) · 1 of 2 finished"
                );
                assert_eq!(
                    release_check_wait_status(&two_any),
                    "Waiting for the first of 2 Release Gate runs (All tests, Fresh install: Linux Mint)"
                );
                assert_eq!(
                    release_check_wait_status(&three_all),
                    "Waiting for 3 Release Gate runs · 1 of 3 finished"
                );
                assert_eq!(
                    release_check_wait_status(&three_any),
                    "Waiting for the first of 3 Release Gate runs"
                );
            },
        );

        presentation::with_preferences(
            &seeddesk_locale::Preferences {
                language: Language::German,
                ..Default::default()
            },
            || {
                assert_eq!(
                    release_check_wait_status(&single),
                    "Auf Release Gate wird gewartet: All tests"
                );
                assert_eq!(
                    release_check_wait_status(&two_all),
                    "Auf 2 Release-Gate-Läufe (All tests, Fresh install: Linux Mint) wird gewartet · 1 von 2 abgeschlossen"
                );
                assert_eq!(
                    release_check_wait_status(&two_any),
                    "Auf den ersten von 2 Release-Gate-Läufen (All tests, Fresh install: Linux Mint) wird gewartet"
                );
                assert_eq!(
                    release_check_wait_status(&three_all),
                    "Auf 3 Release-Gate-Läufe wird gewartet · 1 von 3 abgeschlossen"
                );
                assert_eq!(
                    release_check_wait_status(&three_any),
                    "Auf den ersten von 3 Release-Gate-Läufen wird gewartet"
                );
            },
        );
    }
}
