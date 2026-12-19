//! Receives desktop page/section activation asks over the broker-authenticated application-service
//! relay.
//! Unprivileged and never obeyed blindly: unrecognized sections and vanished devices leave the
//! current view unchanged.

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use seeddesk_app_services::desktop_service;
use seeddesk_app_window::shell::calloop::channel::Sender as Wake;

use crate::page::{PageId, CATALOG};

/// The service name this subscription carries, and the version of it this
/// window speaks. A desktop that speaks another one refuses the subscription
/// and says so, and this window goes on working exactly as it did before.
const SERVICE: &str = "app_activation";
const VERSION: u32 = 1;

/// How long this window waits before subscribing again after the connection
/// ended. A desktop being replaced is the ordinary reason, and it takes about
/// a second.
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

pub use seeddesk_settings_ui::activation::*;

pub fn page_of(section: &str) -> Option<PageId> {
    match section {
        SECTION_OUTPUTS | SECTION_INPUTS => Some(PageId::Sound),
        SECTION_SHORTCUTS | SECTION_DESKTOP_SHORTCUTS => Some(PageId::Keyboard),
        _ => CATALOG
            .iter()
            .find(|entry| {
                entry.section == section || entry.tabs.iter().any(|tab| tab.section == section)
            })
            .map(|entry| entry.id),
    }
}

/// Starts the background activation listener thread; the window never waits on it, and an
/// unreachable relay or missing/refused service leaves the window unaffected.
pub fn start(asks: &Wake<Show>) -> io::Result<()> {
    let asks = asks.clone();
    thread::Builder::new()
        .name("settings-activation".to_owned())
        .spawn(move || run(&asks))
        .map(|_| ())
}

fn run(asks: &Wake<Show>) {
    loop {
        if follow(asks).is_err() {
            // A desktop that is not there, or one that ended the connection.
            // Both are ordinary: a generation is replaced while its windows go
            // on running, and the replacement is subscribed to next.
        }
        let retry = Instant::now() + RETRY_INTERVAL;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a desktop that replaces its generation tells no window,
        // so the window asks again
        let _ = seeddesk_wait::pause(&|| retry.checked_duration_since(Instant::now()));
    }
}

/// Runs one activation subscription using the shared app crate's packet boundary so framing cannot
/// drift from the desktop relay.
fn follow(asks: &Wake<Show>) -> Result<(), String> {
    let mut subscription = desktop_service::subscribe(subscription_request().as_bytes())?;
    loop {
        // A message this window cannot read is a desktop saying something a
        // newer one understands. It is skipped rather than treated as the end
        // of the subscription.
        if let Some(show) = show_of(subscription.next_message()?) {
            if asks.send(show).is_err() {
                return Err("the window has gone".to_owned());
            }
        }
    }
}

fn subscription_request() -> String {
    format!(r#"{{"operation":"subscribe","service":"{SERVICE}","version":{VERSION}}}"#)
}

fn show_of(body: &[u8]) -> Option<Show> {
    let text = std::str::from_utf8(body).ok()?;
    if field(text, "event")? != "show" {
        return None;
    }
    Some(Show {
        section: field(text, "section")?.to_owned(),
        device: field(text, "device").map(str::to_owned),
    })
}

/// Extracts one string field from a flat JSON object without a JSON parser; safe because it only
/// reads three fields of a bounded generation-written message and compares them against known names
/// or service IDs.
fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("\"{name}\":\"");
    let start = text.find(&key)? + key.len();
    let rest = &text[start..];
    // Reject escaped JSON values rather than half-decoding; section names and IDs are plain.
    let end = rest.find('"')?;
    let value = &rest[..end];
    (!value.is_empty() && !value.contains('\\')).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_ask_is_read_out_of_the_message_the_desktop_sends() {
        let show = show_of(
            br#"{"event":"show","version":1,"section":"inputs","device":"alsa_input.usb-Mic"}"#,
        )
        .expect("a complete ask reads");
        assert_eq!(show.section, SECTION_INPUTS);
        assert_eq!(show.device.as_deref(), Some("alsa_input.usb-Mic"));
    }

    #[test]
    fn an_ask_without_a_device_names_none() {
        let show = show_of(br#"{"event":"show","version":1,"section":"outputs","device":null}"#)
            .expect("an ask about a section alone reads");
        assert_eq!(show.section, SECTION_OUTPUTS);
        assert_eq!(show.device, None);
    }

    #[test]
    fn every_other_message_is_skipped_rather_than_read_as_an_ask() {
        for message in [
            br#"{"event":"ready","version":1}"#.as_slice(),
            br#"{"event":"unavailable","version":1,"reason":"no"}"#.as_slice(),
            b"not json at all".as_slice(),
            // A value carrying an escape is refused rather than half-decoded.
            br#"{"event":"show","version":1,"section":"in\"puts"}"#.as_slice(),
        ] {
            assert_eq!(show_of(message), None, "{:?}", std::str::from_utf8(message));
        }
    }

    #[test]
    fn the_subscription_names_the_activation_service_and_its_version() {
        assert_eq!(
            subscription_request(),
            r#"{"operation":"subscribe","service":"app_activation","version":1}"#
        );
    }

    #[test]
    fn every_page_is_reached_by_its_own_section_and_no_two_share_one() {
        for entry in &CATALOG {
            assert_eq!(page_of(entry.section), Some(entry.id), "{}", entry.title);
            for tab in entry.tabs {
                assert_eq!(page_of(tab.section), Some(entry.id), "{}", tab.title);
            }
        }
        // A page's first tab answers to the page's own section, which is
        // counted once.
        let mut sections = CATALOG
            .iter()
            .flat_map(|entry| {
                std::iter::once(entry.section)
                    .chain(entry.tabs.iter().skip(1).map(|tab| tab.section))
            })
            .collect::<Vec<_>>();
        // The Keyboard page's shortcut sections are its own tabs.
        sections.extend([SECTION_OUTPUTS, SECTION_INPUTS]);
        let count = sections.len();
        sections.sort_unstable();
        sections.dedup();
        assert_eq!(sections.len(), count, "two pages answer to one section");
    }

    #[test]
    fn the_sections_the_desktop_sends_reach_the_pages_they_mean() {
        for (section, page) in [
            ("appearance", PageId::Appearance),
            ("time", PageId::Time),
            ("keyboard", PageId::Keyboard),
            ("shortcuts", PageId::Keyboard),
            ("desktop-shortcuts", PageId::Keyboard),
            ("outputs", PageId::Sound),
            ("inputs", PageId::Sound),
            ("network", PageId::Network),
            ("network-activity", PageId::Network),
            ("bluetooth", PageId::Bluetooth),
        ] {
            assert_eq!(page_of(section), Some(page), "{section}");
        }
        assert_eq!(page_of("active"), None);
        assert_eq!(page_of(""), None);
    }

    /// The sections of the places this window's manifest offers the desktop.
    /// The catalog tool validates the manifest's shape; this reads only the
    /// section line of each `[[places]]` table.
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
    fn every_place_the_manifest_offers_opens_a_page_and_every_page_is_offered() {
        let sections = manifest_place_sections();
        for section in &sections {
            assert!(page_of(section).is_some(), "{section} opens no page");
        }
        for entry in &CATALOG {
            assert!(
                sections.contains(&entry.section),
                "{} is not offered",
                entry.title
            );
            for tab in entry.tabs {
                assert!(
                    sections.contains(&tab.section),
                    "{} is not offered",
                    tab.title
                );
            }
        }
        for section in [
            SECTION_OUTPUTS,
            SECTION_INPUTS,
            SECTION_SHORTCUTS,
            SECTION_DESKTOP_SHORTCUTS,
        ] {
            assert!(sections.contains(&section), "{section} is not offered");
        }
    }
}
