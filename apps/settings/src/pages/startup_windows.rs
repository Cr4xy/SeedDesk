//! Window Rules section for saved window, tab-group, and desktop arrangements launched at startup.
//! Changes nothing itself: delegates all listing, launching, and removal to the desktop via the
//! authenticated application-service relay.

use crate::localization::{message, text as t, Failure};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::Row;
use serde::{Deserialize, Serialize};

const SERVICE: &str = "startup_arrangements";
const SERVICE_VERSION: u32 = 1;

pub(super) const HEADING: &str = "startup-windows-heading";
const EXPLAINED: &str = "startup-windows-explained";
const NONE: &str = "startup-windows-none";
const UNAVAILABLE: &str = "startup-windows-unavailable";
/// Each arrangement's summary line is this followed by its place in the list.
const SUMMARY: &str = "startup-windows-arrangement#";
/// Each button's press names the arrangement it acts on after one of these,
/// so a press acts on the arrangement its button named even if the list
/// changed between the press and the answer.
const START: &str = "startup-windows-start:";
const REMOVE: &str = "startup-windows-remove:";

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    Query {
        service: &'static str,
        version: u32,
    },
    Remove {
        service: &'static str,
        version: u32,
        arrangement: u32,
    },
    Start {
        service: &'static str,
        version: u32,
        arrangement: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Arrangement {
    id: u32,
    /// The desktop it is the whole of, counted from 1.
    desktop: Option<u8>,
    /// What each of its windows' programs is called, bottom to top.
    programs: Vec<String>,
    /// How many of its windows were tabs of a group.
    tabs: usize,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    Arrangements {
        version: u32,
        arrangements: Vec<Arrangement>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub(super) type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

#[cfg(not(test))]
pub(super) fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}

/// Under test no request reaches the desktop running the tests: starting
/// or forgetting its windows would change the session of whoever ran them.
#[cfg(test)]
pub(super) fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}

pub(super) struct StartupWindows {
    relay: Relay,
    standing: Option<Vec<Arrangement>>,
    error: Option<Failure>,
}

impl StartupWindows {
    pub(super) fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            standing: None,
            error: None,
        }
    }

    fn call(&mut self, request: &Request) {
        let body = serde_json::to_vec(request).expect("serialize a startup windows request");
        let answer = match (self.relay)(&body) {
            Ok(answer) => answer,
            Err(NoAnswer::StillWorking(reason) | NoAnswer::Unreachable(reason)) => {
                eprintln!("settings: startup windows request failed: {reason}");
                self.error = Some(Failure::owned(
                    "SeedDesk could not be reached to list the windows that start automatically. Press Refresh to try again.",
                    &[],
                ));
                return;
            }
        };
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::Arrangements {
                version: SERVICE_VERSION,
                arrangements,
            }) => {
                self.standing = Some(arrangements);
                self.error = None;
            }
            Ok(Reply::Unavailable {
                version: SERVICE_VERSION,
                reason,
            }) => self.error = Some(Failure::External(reason)),
            Ok(Reply::Arrangements { .. } | Reply::Unavailable { .. }) | Err(_) => {
                self.standing = None;
                self.error = Some(Failure::owned(
                    "This desktop does not start windows automatically yet. Restart SeedDesk to use it.",
                    &[],
                ));
            }
        }
    }

    pub(super) fn refresh(&mut self) {
        self.call(&Request::Query {
            service: SERVICE,
            version: SERVICE_VERSION,
        });
    }

    pub(super) fn choose(&mut self, id: &str) -> bool {
        if let Some(arrangement) = id.strip_prefix(START).and_then(|id| id.parse().ok()) {
            self.call(&Request::Start {
                service: SERVICE,
                version: SERVICE_VERSION,
                arrangement,
            });
            true
        } else if let Some(arrangement) = id.strip_prefix(REMOVE).and_then(|id| id.parse().ok()) {
            self.call(&Request::Remove {
                service: SERVICE,
                version: SERVICE_VERSION,
                arrangement,
            });
            true
        } else {
            false
        }
    }

    fn name(arrangement: &Arrangement) -> String {
        let programs = arrangement.programs.join(", ");
        match arrangement.desktop {
            Some(desktop) => message(
                "startup-windows-desktop",
                &[("number", &desktop.to_string()), ("programs", &programs)],
            ),
            None if arrangement.tabs > 0 => {
                message("startup-windows-group", &[("programs", &programs)])
            }
            None => programs,
        }
    }

    pub(super) fn rows(&self, rows: &mut Vec<Row>) {
        rows.push(Row::heading(HEADING, t("Windows that start automatically")));
        rows.push(Row::text(
            EXPLAINED,
            t("Each time SeedDesk starts, these windows open again where they stood. Save a window with Always automatically start like this in its menu, or a whole desktop from the desktop's menu."),
        ));
        if let Some(error) = &self.error {
            rows.push(Row::text(UNAVAILABLE, error.render()));
        }
        let Some(standing) = &self.standing else {
            return;
        };
        if standing.is_empty() {
            rows.push(Row::text(NONE, t("No window starts automatically.")));
        }
        for (index, arrangement) in standing.iter().enumerate() {
            let name = Self::name(arrangement);
            rows.push(Row::text(&format!("{SUMMARY}{index}"), name.clone()));
            rows.push(
                Row::button(
                    format!("{START}#{index}"),
                    message("startup-windows-start", &[("name", &name)]),
                    true,
                )
                .with_action(format!("{START}{}", arrangement.id)),
            );
            rows.push(
                Row::button(
                    format!("{REMOVE}#{index}"),
                    message("startup-windows-remove", &[("name", &name)]),
                    true,
                )
                .with_action(format!("{REMOVE}{}", arrangement.id)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn listed() -> serde_json::Value {
        serde_json::json!({
            "result": "arrangements",
            "version": 1,
            "maximum": 32,
            "arrangements": [
                {"id": 4, "desktop": null, "programs": ["SeedTerm"], "tabs": 0},
                {"id": 7, "desktop": 2, "programs": ["Files", "Notepad"], "tabs": 2},
            ],
        })
    }

    /// A desktop that answers every request with what it keeps, forgetting an
    /// arrangement it is asked to remove, and records every request's bytes.
    fn desktop() -> (StartupWindows, Arc<Mutex<Vec<String>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let mut kept = listed();
        let section = StartupWindows::with_relay(Box::new(move |body| {
            seen.lock()
                .unwrap()
                .push(String::from_utf8(body.to_vec()).unwrap());
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            if request["operation"] == "remove" {
                let gone = request["arrangement"].clone();
                kept["arrangements"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|arrangement| arrangement["id"] != gone);
            }
            Ok(serde_json::to_vec(&kept).unwrap())
        }));
        (section, sent)
    }

    fn rows(section: &StartupWindows) -> Vec<Row> {
        let mut rows = Vec::new();
        section.rows(&mut rows);
        rows
    }

    fn label(section: &StartupWindows, id: &str) -> String {
        rows(section)
            .into_iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("the section shows {id}"))
            .label
    }

    #[test]
    fn the_section_lists_each_arrangement_and_its_buttons_name_it() {
        let (mut section, sent) = desktop();
        section.refresh();
        assert_eq!(
            *sent.lock().unwrap(),
            [r#"{"operation":"query","service":"startup_arrangements","version":1}"#]
        );
        assert_eq!(label(&section, "startup-windows-arrangement#0"), "SeedTerm");
        assert_eq!(
            label(&section, "startup-windows-arrangement#1"),
            "Desktop 2: Files, Notepad"
        );
        let start = rows(&section)
            .into_iter()
            .find(|row| row.id == "startup-windows-start:#1")
            .unwrap();
        assert_eq!(start.label, "Open Desktop 2: Files, Notepad now");
        assert_eq!(start.action_id.as_deref(), Some("startup-windows-start:7"));
    }

    #[test]
    fn a_press_starts_or_forgets_the_arrangement_its_button_named() {
        let (mut section, sent) = desktop();
        section.refresh();
        assert!(section.choose("startup-windows-start:7"));
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"start","service":"startup_arrangements","version":1,"arrangement":7}"#
        );
        assert!(section.choose("startup-windows-remove:4"));
        assert_eq!(
            label(&section, "startup-windows-arrangement#0"),
            "Desktop 2: Files, Notepad",
            "the list is what the desktop answered"
        );
        assert!(
            !section.choose("window-rules-save"),
            "not a press of this section"
        );
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_or_predates_the_feature_says_so() {
        let mut section = StartupWindows::with_relay(Box::new(relay));
        section.refresh();
        assert!(label(&section, "startup-windows-unavailable").contains("could not be reached"));
        let mut older = StartupWindows::with_relay(Box::new(|_| {
            Ok(br#"{"result":"window_rules","version":1}"#.to_vec())
        }));
        older.refresh();
        assert!(label(&older, "startup-windows-unavailable").contains("Restart SeedDesk"));
    }
}
