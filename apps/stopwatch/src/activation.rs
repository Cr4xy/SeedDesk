//! Receives desktop section activation asks (`stopwatch` or `countdown`) over the
//! broker-authenticated application-service relay so Start search and warning rows can open the
//! right tab directly. Unrecognized sections leave the current tab unchanged.

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use seeddesk_app_services::desktop_service;
use seeddesk_app_window::shell::calloop::channel::Sender as Wake;

use crate::app::Tab;

const SERVICE: &str = "app_activation";
const VERSION: u32 = 1;
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

pub const SECTION_STOPWATCH: &str = "stopwatch";
pub const SECTION_COUNTDOWN: &str = "countdown";

#[must_use]
pub fn tab_of(section: &str) -> Option<Tab> {
    match section {
        SECTION_STOPWATCH => Some(Tab::Stopwatch),
        SECTION_COUNTDOWN => Some(Tab::Countdown),
        _ => None,
    }
}

/// Starts the background activation listener thread; the window never waits on it, and an
/// unreachable relay or missing/refused service leaves the window unaffected.
pub fn start(asks: &Wake<Tab>) -> io::Result<()> {
    let asks = asks.clone();
    thread::Builder::new()
        .name("stopwatch-activation".to_owned())
        .spawn(move || run(&asks))
        .map(|_| ())
}

fn run(asks: &Wake<Tab>) {
    loop {
        if follow(asks).is_err() {
            // A desktop that is not there, or one that replaced its generation, ends the stream;
            // subscribing again catches the replacement.
        }
        let retry = Instant::now() + RETRY_INTERVAL;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a desktop that replaces its generation tells no window, so the window
        // subscribes again after a short pause
        let _ = seeddesk_wait::pause(&|| retry.checked_duration_since(Instant::now()));
    }
}

fn follow(asks: &Wake<Tab>) -> Result<(), String> {
    let mut subscription = desktop_service::subscribe(subscription_request().as_bytes())?;
    loop {
        if let Some(tab) = tab_of_message(subscription.next_message()?) {
            if asks.send(tab).is_err() {
                return Err("the window has gone".to_owned());
            }
        }
    }
}

fn subscription_request() -> String {
    format!(r#"{{"operation":"subscribe","service":"{SERVICE}","version":{VERSION}}}"#)
}

fn tab_of_message(body: &[u8]) -> Option<Tab> {
    let message: serde_json::Value = serde_json::from_slice(body).ok()?;
    if message.get("event").and_then(serde_json::Value::as_str) != Some("show") {
        return None;
    }
    let section = message.get("section").and_then(serde_json::Value::as_str)?;
    tab_of(section)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_messages_map_known_sections_to_tabs() {
        assert_eq!(
            tab_of_message(br#"{"event":"show","version":1,"section":"stopwatch"}"#),
            Some(Tab::Stopwatch)
        );
        assert_eq!(
            tab_of_message(br#"{"event":"show","version":1,"section":"countdown","device":null}"#),
            Some(Tab::Countdown)
        );
    }

    #[test]
    fn non_show_and_unknown_messages_are_ignored() {
        for message in [
            br#"{"event":"ready","version":1}"#.as_slice(),
            br#"{"event":"unavailable","version":1,"reason":"no"}"#.as_slice(),
            br#"{"event":"show","version":1,"section":"unknown"}"#.as_slice(),
            br#"{"event":"show","version":1}"#.as_slice(),
            b"not json".as_slice(),
        ] {
            assert_eq!(tab_of_message(message), None);
        }
    }

    #[test]
    fn subscription_names_the_activation_service_and_version() {
        assert_eq!(
            subscription_request(),
            r#"{"operation":"subscribe","service":"app_activation","version":1}"#
        );
    }

    fn manifest_place_sections() -> Vec<&'static str> {
        let mut sections = Vec::new();
        let mut in_place = false;
        for line in include_str!("../seeddesk-app.toml").lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_place = line == "[[places]]";
            } else if let Some(value) = line.strip_prefix("section = ").filter(|_| in_place) {
                sections.push(value.trim_matches('"'));
            }
        }
        sections
    }

    #[test]
    fn every_manifest_place_opens_a_tab_and_every_tab_is_offered() {
        let sections = manifest_place_sections();
        assert_eq!(sections.len(), Tab::ALL.len());
        for section in &sections {
            assert!(tab_of(section).is_some(), "{section} opens no tab");
        }
        assert!(sections.contains(&SECTION_STOPWATCH));
        assert!(sections.contains(&SECTION_COUNTDOWN));
    }
}
