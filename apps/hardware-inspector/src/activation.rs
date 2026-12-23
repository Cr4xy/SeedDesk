//! Section-activation asks from the desktop (e.g. Start search opening a named place inside
//! Hardware Inspector), over the broker-authenticated `app_activation` service. Connecting happens
//! off the window thread and an unreachable relay leaves the window unaffected.

use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use seeddesk_app_services::desktop_service::{self, Subscription};
use seeddesk_app_storage::saved::ReadTask;
use seeddesk_app_window::shell::calloop::{
    generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};

const REQUEST: &[u8] = br#"{"operation":"subscribe","service":"app_activation","version":1}"#;
const RETRY: Duration = Duration::from_secs(2);
const CONNECT_POLL: Duration = Duration::from_millis(50);

/// Every section ID this window can jump to when asked by the desktop.
pub const SECTIONS: &[&str] = &[
    "overview",
    "readiness",
    "system",
    "processor",
    "memory",
    "graphics",
    "displays",
    "storage",
    "network",
    "sound",
    "input",
    "usb",
    "pci",
    "power",
    "sensors",
    "kernel",
];

pub fn is_known_section(section: &str) -> bool {
    SECTIONS.contains(&section)
}

#[derive(serde::Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Show {
        version: u32,
        section: String,
    },
    #[serde(other)]
    Other,
}

pub fn section_from(body: &[u8]) -> Option<String> {
    let Event::Show {
        version: 1,
        section,
    } = serde_json::from_slice(body).ok()?
    else {
        return None;
    };
    is_known_section(&section).then_some(section)
}

#[derive(Default)]
pub struct Listener {
    connecting: Option<ReadTask<Subscription>>,
    connection: Option<Subscription>,
    retry_at: Option<Instant>,
    source: Option<RegistrationToken>,
}

impl Listener {
    pub fn start(now: Instant) -> Self {
        let mut listener = Self::default();
        listener.connect(now);
        listener
    }

    fn connect(&mut self, now: Instant) {
        self.connecting = ReadTask::start(|| desktop_service::subscribe(REQUEST)).ok();
        self.retry_at = Some(now + RETRY);
    }

    pub fn wait(&self, now: Instant) -> Option<Duration> {
        if self.connecting.is_some() {
            Some(CONNECT_POLL)
        } else if self.connection.is_none() {
            self.retry_at.map(|at| at.saturating_duration_since(now))
        } else {
            None
        }
    }

    pub fn poll<D: 'static>(
        &mut self,
        now: Instant,
        handle: &LoopHandle<'static, D>,
    ) -> Vec<String> {
        if let Some(answer) = self.connecting.as_ref().and_then(ReadTask::poll) {
            self.connecting = None;
            self.connection = answer.ok();
            self.retry_at = Some(now + RETRY);
            if let Some(connection) = &self.connection {
                self.source = connection.as_fd().try_clone_to_owned().ok().and_then(|fd| {
                    handle
                        .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, _| {
                            Ok(PostAction::Continue)
                        })
                        .ok()
                });
                if self.source.is_none() {
                    self.connection = None;
                }
            }
        }
        let mut sections = Vec::new();
        if let Some(connection) = self.connection.as_mut() {
            for _ in 0..16 {
                match connection.try_next_message() {
                    Ok(Some(body)) => sections.extend(section_from(body)),
                    Ok(None) => break,
                    Err(_) => {
                        if let Some(source) = self.source.take() {
                            handle.remove(source);
                        }
                        self.connection = None;
                        self.retry_at = Some(now + RETRY);
                        break;
                    }
                }
            }
        }
        if self.connection.is_none()
            && self.connecting.is_none()
            && self.retry_at.is_none_or(|at| now >= at)
        {
            self.connect(now);
        }
        sections
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_show_events_parse_and_unknown_events_or_sections_are_ignored() {
        assert_eq!(
            section_from(br#"{"event":"show","version":1,"section":"sensors","device":null}"#)
                .as_deref(),
            Some("sensors")
        );
        assert_eq!(
            section_from(br#"{"event":"show","version":1,"section":"readiness"}"#).as_deref(),
            Some("readiness")
        );
        for ignored in [
            br#"{"event":"show","version":2,"section":"sensors"}"#.as_slice(),
            br#"{"event":"show","version":1,"section":"unknown-page"}"#.as_slice(),
            br#"{"event":"ready","version":1}"#.as_slice(),
            b"not json".as_slice(),
        ] {
            assert_eq!(section_from(ignored), None);
        }
    }

    #[test]
    fn every_manifest_place_maps_to_a_known_hardware_inspector_section() {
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
        assert!(!sections.is_empty(), "manifest declares places");
        for section in &sections {
            assert!(
                is_known_section(section),
                "manifest place {section:?} is not handled"
            );
        }
    }
}
