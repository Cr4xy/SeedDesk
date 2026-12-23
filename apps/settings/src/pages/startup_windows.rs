//! Startup Applications' tab for saved window, tab-group, and desktop arrangements launched at
//! startup.
//! Changes nothing itself: delegates all listing, launching, and removal to the desktop via the
//! authenticated application-service relay.

use crate::localization::{message, text as t, Failure, Failures};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::{Action, Model, Row, View};
use serde::{Deserialize, Serialize};

const SERVICE: &str = "startup_arrangements";
const SERVICE_VERSION: u32 = 1;

const HEADING: &str = "startup-windows-heading";
const EXPLAINED: &str = "startup-windows-explained";
const NONE: &str = "startup-windows-none";
/// Each arrangement's summary line is this followed by its place in the list.
const SUMMARY: &str = "startup-windows-arrangement#";
/// Each button's press names the arrangement it acts on after one of these,
/// so a press acts on the arrangement its button named even if the list
/// changed between the press and the answer.
const START: &str = "startup-windows-start:";
const REMOVE: &str = "startup-windows-remove:";
const REFRESH: &str = "startup-windows-refresh";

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

type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}

/// Under test no request reaches the desktop running the tests: starting
/// or forgetting its windows would change the session of whoever ran them.
#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}

pub struct StartupWindows {
    relay: Relay,
    standing: Option<Vec<Arrangement>>,
    failures: Failures,
}

impl StartupWindows {
    #[must_use]
    pub fn new() -> Self {
        Self::with_relay(Box::new(relay))
    }

    fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            standing: None,
            failures: Failures::default(),
        }
    }

    fn call(&mut self, request: &Request) {
        let changes = !matches!(request, Request::Query { .. });
        match self.answer(request, changes) {
            Ok(arrangements) => {
                self.standing = Some(arrangements);
                self.failures.read(Ok(()));
                if changes {
                    self.failures.acted();
                }
            }
            Err(failure) if changes => self.failures.refuse(failure),
            // The list read last stays in view beside the notice.
            Err(failure) => self.failures.read(Err(failure)),
        }
    }

    fn answer(&mut self, request: &Request, changes: bool) -> Result<Vec<Arrangement>, Failure> {
        let body = serde_json::to_vec(request).expect("serialize a startup windows request");
        let answer = (self.relay)(&body).map_err(|failure| match failure {
            NoAnswer::StillWorking(reason) if changes => {
                eprintln!("settings: startup windows change unconfirmed: {reason}");
                Failure::owned(
                    "SeedDesk did not confirm this change in time. Press Refresh to see what is in use.",
                    &[],
                )
            }
            NoAnswer::StillWorking(reason) | NoAnswer::Unreachable(reason) => {
                eprintln!("settings: startup windows request failed: {reason}");
                Failure::owned(
                    "SeedDesk could not be reached to list the windows that start automatically. Press Refresh to try again.",
                    &[],
                )
            }
        })?;
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::Arrangements {
                version: SERVICE_VERSION,
                arrangements,
            }) => Ok(arrangements),
            Ok(Reply::Unavailable {
                version: SERVICE_VERSION,
                reason,
            }) => Err(Failure::External(reason)),
            Ok(Reply::Arrangements { .. } | Reply::Unavailable { .. }) | Err(_) => {
                self.standing = None;
                Err(Failure::owned(
                    "This desktop does not start windows automatically yet. Restart SeedDesk to use it.",
                    &[],
                ))
            }
        }
    }

    fn choose(&mut self, id: &str) {
        let request = if let Some(arrangement) =
            id.strip_prefix(START).and_then(|id| id.parse().ok())
        {
            Request::Start {
                service: SERVICE,
                version: SERVICE_VERSION,
                arrangement,
            }
        } else if let Some(arrangement) = id.strip_prefix(REMOVE).and_then(|id| id.parse().ok()) {
            Request::Remove {
                service: SERVICE,
                version: SERVICE_VERSION,
                arrangement,
            }
        } else {
            return;
        };
        self.failures.acted();
        self.call(&request);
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

    fn rows(&self, rows: &mut Vec<Row>) {
        rows.push(Row::heading(HEADING, t("Windows that start automatically")));
        rows.push(Row::text(
            EXPLAINED,
            t("Each time SeedDesk starts, these windows open again where they stood. Save a window with Always automatically start like this in its menu, or a whole desktop from the desktop's menu."),
        ));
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

impl Default for StartupWindows {
    fn default() -> Self {
        Self::new()
    }
}

impl Model for StartupWindows {
    fn view(&self) -> View {
        let mut rows = Vec::new();
        self.rows(&mut rows);
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        View {
            title: t("Startup windows").into(),
            rows,
            notice: self.failures.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        if id == REFRESH {
            self.failures.acted();
            self.refresh();
        } else {
            self.choose(&id);
        }
    }

    fn refresh(&mut self) {
        self.call(&Request::Query {
            service: SERVICE,
            version: SERVICE_VERSION,
        });
    }

    /// Read as the tab opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{entry, PageId};
    use seeddesk_settings_ui::test_support::{form_helpers, relay};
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

    #[track_caller]
    fn row(section: &StartupWindows, id: &str) -> Row {
        form_helpers::require_row(&section.view(), id).clone()
    }

    #[track_caller]
    fn press(section: &mut StartupWindows, id: &str) {
        let row = row(section, id);
        assert!(row.enabled, "{id} is not enabled");
        form_helpers::press(section, &row.action_id.unwrap_or(row.id));
    }

    #[track_caller]
    fn notice(section: &StartupWindows) -> String {
        section.view().notice.expect("the tab says what went wrong")
    }

    #[test]
    fn the_section_lists_each_arrangement_and_its_buttons_name_it() {
        let (mut section, sent) = desktop();
        section.refresh();
        assert_eq!(
            *sent.lock().unwrap(),
            [r#"{"operation":"query","service":"startup_arrangements","version":1}"#]
        );
        assert_eq!(
            row(&section, "startup-windows-arrangement#0").label,
            "SeedTerm"
        );
        assert_eq!(
            row(&section, "startup-windows-arrangement#1").label,
            "Desktop 2: Files, Notepad"
        );
        let start = row(&section, "startup-windows-start:#1");
        assert_eq!(start.label, "Open Desktop 2: Files, Notepad now");
        assert_eq!(start.action_id.as_deref(), Some("startup-windows-start:7"));
    }

    #[test]
    fn a_press_starts_or_forgets_the_arrangement_its_button_named() {
        let (mut section, sent) = desktop();
        section.refresh();
        press(&mut section, "startup-windows-start:#1");
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"start","service":"startup_arrangements","version":1,"arrangement":7}"#
        );
        press(&mut section, "startup-windows-remove:#0");
        assert_eq!(
            row(&section, "startup-windows-arrangement#0").label,
            "Desktop 2: Files, Notepad",
            "the list is what the desktop answered"
        );
        assert_eq!(section.view().notice, None);
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_or_predates_the_feature_says_so_in_the_notice() {
        let mut section = StartupWindows::new();
        section.refresh();
        assert!(notice(&section).contains("could not be reached"));
        let mut older = StartupWindows::with_relay(Box::new(|_| {
            Ok(br#"{"result":"window_rules","version":1}"#.to_vec())
        }));
        older.refresh();
        assert!(notice(&older).contains("Restart SeedDesk"));
    }

    #[test]
    fn a_failed_reading_keeps_the_list_and_a_refused_change_outlasts_the_next_reading() {
        let good = || Ok(serde_json::to_vec(&listed()).unwrap());
        let (relay, _) = relay::queued([
            good(),
            Err(NoAnswer::Unreachable("gone".into())),
            good(),
            Err(NoAnswer::StillWorking("slow".into())),
            good(),
            good(),
        ]);
        let mut section = StartupWindows::with_relay(relay);
        section.refresh();
        section.refresh();
        assert!(notice(&section).contains("could not be reached"));
        assert_eq!(
            row(&section, "startup-windows-arrangement#0").label,
            "SeedTerm"
        );
        section.refresh();
        assert_eq!(section.view().notice, None, "a good reading ends it");

        press(&mut section, "startup-windows-start:#0");
        assert!(notice(&section).contains("did not confirm this change in time"));
        section.refresh();
        assert!(
            notice(&section).contains("did not confirm this change in time"),
            "the page reading itself anew never takes a refusal away unread"
        );
        press(&mut section, "startup-windows-refresh");
        assert_eq!(section.view().notice, None, "Refresh does");
    }

    /// The tab as a person finds it: beside the startup applications, with the windows that start
    /// or, when the desktop did not answer, the reason in the notice band.
    #[test]
    fn the_tab_shows_the_windows_beside_the_startup_applications() {
        use crate::form::FormPage;
        use crate::pages::startup::StartupPage;
        use crate::tabbed::Tabbed;
        use seeddesk_app_drawing::text::Text;
        let text = || Text::new().unwrap();
        for reached in [true, false] {
            let section = if reached {
                desktop().0
            } else {
                StartupWindows::new()
            };
            let startup = entry(PageId::Startup);
            let (answer, answered) = std::sync::mpsc::channel();
            let form = FormPage::new(
                text(),
                startup.tabs[1].title,
                Box::new(section),
                Box::new(move || {
                    let _ = answer.send(());
                }),
            );
            let page = Tabbed::new(
                text(),
                startup.tabbed(),
                vec![Box::new(StartupPage::fixture()), Box::new(form)],
            );
            let mut window = crate::test_support::open_page_window(
                1280,
                800,
                PageId::Startup,
                Box::new(page),
                true,
            );
            window.with(|settings, desk| {
                // A page the person does not see reads nothing, and this one was put in the
                // window without being chosen there.
                settings.shell.current().expect("the page").shown(true);
                assert!(settings.shell.show(
                    &crate::activation::Show {
                        section: "startup-windows".into(),
                        device: None,
                    },
                    desk.fields(),
                    &mut |_| unreachable!("it is open"),
                ));
            });
            loop {
                let shell = &mut window.app_mut().shell;
                let form = shell.page_mut::<FormPage>(PageId::Startup).unwrap();
                if form.controls().loaded() {
                    break;
                }
                answered.recv().expect("the form answers");
                window.turn();
            }
            let shell = &mut window.app_mut().shell;
            let form = shell.page_mut::<FormPage>(PageId::Startup).unwrap();
            let view = &form.controls().view;
            assert_eq!(
                form_helpers::row(view, "startup-windows-arrangement#1")
                    .map(|row| row.label.as_str()),
                reached.then_some("Desktop 2: Files, Notepad")
            );
            assert_eq!(view.notice.is_some(), !reached);
        }
    }
}
