//! Relays Super+Escape configuration via crate::keyboard::service::relay to the running desktop
//! generation, which owns the chord, persists it, and applies it on the next press.

use super::work::{Job as WorkJob, Lane};
use crate::localization::{text as t, Failure};
use seeddesk_app_storage::owned_work::{Completion, WorkerReply};
use serde::{Deserialize, Serialize};

const SERVICE_VERSION: u32 = 1;
const SERVICE: &str = "shutdown_shortcut";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Power off at once, asking no application anything.
    Immediate,
    /// Ask first, with the ordinary shutdown question. The desktop's default.
    Ask,
    Off,
}

impl Choice {
    pub const ALL: [Self; 3] = [Self::Immediate, Self::Ask, Self::Off];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::Ask => "ask",
            Self::Off => "off",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|choice| choice.key() == key)
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Immediate => t("Immediate"),
            Self::Ask => t("Ask"),
            Self::Off => t("Off"),
        }
    }

    #[must_use]
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Immediate => {
                t("Powers off at once. Applications are not asked to save first, so unsaved work is lost.")
            }
            Self::Ask => {
                t("Asks before shutting down, and applications can save their work first. The default.")
            }
            Self::Off => t("Super+Escape does nothing."),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Query {
        service: &'static str,
        version: u32,
    },
    Set {
        service: &'static str,
        version: u32,
        choice: &'a str,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    ShutdownShortcut { version: u32, choice: String },
    Unavailable { version: u32, reason: String },
}

#[derive(Clone)]
enum Job {
    Query,
    Choose(Choice),
}
impl WorkJob for Job {
    type Answer = Result<Choice, Failure>;
    fn control(&self) -> String {
        match self {
            Self::Query => "query",
            Self::Choose(_) => CHOOSE,
        }
        .into()
    }
    fn run(self) -> Self::Answer {
        match self {
            Self::Query => settle(&Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            }),
            Self::Choose(choice) => settle(&Request::Set {
                service: SERVICE,
                version: SERVICE_VERSION,
                choice: choice.key(),
            }),
        }
    }
}
const CHOOSE: &str = "Super+Escape";

#[derive(Default)]
pub struct Section {
    work: Lane<Job>,
    confirmed: Option<Choice>,
    pub choice: Option<Choice>,
    pub reason: Option<Failure>,
    /// A choice the desktop refused or could not be told, kept for the close
    /// question to send again or let go.
    failed: Option<Choice>,
}

impl Section {
    pub fn refresh(&mut self) {
        self.work.submit(Job::Query);
        self.poll();
    }
    pub fn choose(&mut self, choice: Choice) {
        self.choice = Some(choice);
        self.failed = None;
        self.work.submit(Job::Choose(choice));
        self.poll();
    }
    /// Whether a choice made here is still on its way to the desktop. A read
    /// alone is not: closing may abandon it.
    pub fn saving(&self) -> bool {
        self.work.has(CHOOSE)
    }
    pub fn unsaved(&self) -> bool {
        self.failed.is_some()
    }
    pub fn retry(&mut self) {
        if let Some(choice) = self.failed.take() {
            self.choose(choice);
        }
    }
    pub fn discard(&mut self) {
        self.failed = None;
    }
    pub fn work(&self) -> Option<&seeddesk_app_ui::inventory::WorkSnapshot> {
        self.work.work()
    }
    pub fn busy(&self) -> bool {
        self.work.busy()
    }
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Some((job, answer, token)) = self.work.receive() {
            let completion = match answer {
                WorkerReply::Answer(Ok(choice)) => {
                    self.confirmed = Some(choice);
                    if self.work.queued.is_empty() {
                        self.choice = Some(choice);
                        self.reason = None;
                    }
                    Completion::Succeeded
                }
                failure => {
                    if self.work.queued.is_empty() {
                        self.choice = self.confirmed;
                    }
                    if let Job::Choose(choice) = job {
                        if !self.work.has(CHOOSE) {
                            self.failed = Some(choice);
                        }
                    }
                    self.reason = Some(match failure {
                        WorkerReply::Answer(Err(reason)) => reason,
                        _ => super::service::transport_failure(
                            "uncertain: Super+Escape worker ended without an answer".into(),
                            UNREACHABLE,
                            !matches!(job, Job::Query),
                        ),
                    });
                    Completion::Failed
                }
            };
            self.work.accept(token, completion);
            changed = true;
        }
        changed
    }
}

const UNREACHABLE: &str = "SeedDesk could not be reached to change Super+Escape. Close and reopen Settings, then try again.";
const UNKNOWN_CHOICE: &str = "This desktop does not know this choice yet. Restart SeedDesk to choose what Super+Escape does.";

fn settle(request: &Request<'_>) -> Result<Choice, Failure> {
    let reply: Reply = super::service::call_json(
        request,
        !matches!(request, Request::Query { .. }),
        UNREACHABLE,
        UNKNOWN_CHOICE,
        "Super+Escape",
        super::service::relay,
    )?;
    let unknown = || Failure::owned(UNKNOWN_CHOICE, &[]);
    match reply {
        Reply::ShutdownShortcut {
            version: SERVICE_VERSION,
            choice,
        } => Choice::from_key(&choice).ok_or_else(unknown),
        Reply::Unavailable {
            version: SERVICE_VERSION,
            reason,
        } => Err(Failure::External(reason)),
        _ => Err(unknown()),
    }
}

#[cfg(test)]
#[must_use]
pub fn answer(choice: Choice) -> Vec<u8> {
    serde_json::to_vec(&Reply::ShutdownShortcut {
        version: SERVICE_VERSION,
        choice: choice.key().to_owned(),
    })
    .expect("a bounded answer")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::service::stand_a_desktop_up;
    use seeddesk_settings_ui::test_support::ControlledLane;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn controlled_section() -> (Section, ControlledLane<Job, Result<Choice, Failure>>) {
        let sent = ControlledLane::new();
        let mut section = Section::default();
        section.work.start = sent.starter();
        (section, sent)
    }

    fn reason(section: &Section) -> Option<String> {
        section.reason.as_ref().map(Failure::render)
    }

    #[test]
    fn a_failed_read_remains_visible_while_a_choice_is_pending() {
        let (mut section, sent) = controlled_section();
        section.refresh();
        section.choose(Choice::Off);
        sent.reply(0, Err("Could not read Super+Escape".into()));
        section.poll();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            reason(&section).as_deref(),
            Some("Could not read Super+Escape")
        );
        assert_eq!(section.choice, Some(Choice::Off));
    }

    /// Tests that a choice (Off) queued behind an in-flight read still dispatches even if the read
    /// returns Immediate, keeps saving() true while a read alone does not, and retains failed
    /// choices for close handling.
    #[test]
    fn a_choice_waiting_behind_a_read_is_kept_until_the_desktop_has_it() {
        let (mut section, sent) = controlled_section();
        section.refresh();
        assert!(!section.saving(), "a read alone keeps nothing open");
        section.choose(Choice::Off);
        assert!(section.saving());
        sent.reply(0, Ok(Choice::Immediate));
        section.poll();
        sent.with_calls(|calls| assert!(matches!(calls[1].0, Job::Choose(Choice::Off))));
        assert_eq!(section.choice, Some(Choice::Off));
        assert!(section.saving());
        sent.reply(1, Err("Super+Escape could not be changed.".into()));
        section.poll();
        assert!(!section.saving());
        assert!(section.unsaved());
        assert_eq!(section.choice, Some(Choice::Immediate));
        section.retry();
        assert!(section.saving() && !section.unsaved());
        sent.with_calls(|calls| assert!(matches!(calls[2].0, Job::Choose(Choice::Off))));
        sent.reply(2, Ok(Choice::Off));
        section.poll();
        assert!(!section.saving() && !section.unsaved());
        assert_eq!(section.choice, Some(Choice::Off));

        section.choose(Choice::Ask);
        sent.reply(3, Err("Super+Escape could not be changed.".into()));
        section.poll();
        assert!(section.unsaved());
        section.discard();
        assert!(!section.unsaved());
        assert_eq!(sent.len(), 4, "letting go sends nothing");
    }

    /// Wire contract matched by desktop test
    /// the_requests_settings_sends_about_super_escape_are_understood.
    #[test]
    fn the_requests_and_answers_are_the_ones_the_desktop_speaks() {
        assert_eq!(
            serde_json::to_string(&Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            })
            .unwrap(),
            r#"{"operation":"query","service":"shutdown_shortcut","version":1}"#
        );
        for choice in Choice::ALL {
            assert_eq!(
                serde_json::to_string(&Request::Set {
                    service: SERVICE,
                    version: SERVICE_VERSION,
                    choice: choice.key(),
                })
                .unwrap(),
                format!(
                    r#"{{"operation":"set","service":"shutdown_shortcut","version":1,"choice":"{}"}}"#,
                    choice.key()
                )
            );
        }
        assert_eq!(
            serde_json::from_str::<Reply>(
                r#"{"result":"shutdown_shortcut","version":1,"choice":"immediate"}"#
            )
            .unwrap(),
            Reply::ShutdownShortcut {
                version: 1,
                choice: "immediate".to_owned(),
            }
        );
        assert_eq!(
            serde_json::from_str::<Reply>(r#"{"result":"unavailable","version":1,"reason":"No."}"#)
                .unwrap(),
            Reply::Unavailable {
                version: 1,
                reason: "No.".to_owned(),
            }
        );
    }

    #[test]
    fn a_choice_is_sent_and_what_the_desktop_keeps_is_shown() {
        let kept = Rc::new(RefCell::new("ask".to_owned()));
        let asked = Rc::new(RefCell::new(Vec::new()));
        {
            let kept = kept.clone();
            let asked = asked.clone();
            stand_a_desktop_up(move |body| {
                let request: serde_json::Value = serde_json::from_slice(body).unwrap();
                asked.borrow_mut().push(request.clone());
                if let Some(choice) = request["choice"].as_str() {
                    *kept.borrow_mut() = choice.to_owned();
                }
                Ok(answer(Choice::from_key(&kept.borrow()).unwrap()))
            });
        }
        let mut section = Section::default();
        section.refresh();
        assert_eq!(section.choice, Some(Choice::Ask));
        section.choose(Choice::Immediate);
        assert_eq!(section.choice, Some(Choice::Immediate));
        assert_eq!(*kept.borrow(), "immediate");
        section.choose(Choice::Off);
        section.refresh();
        assert_eq!(section.choice, Some(Choice::Off));
        assert!(section.reason.is_none());
        assert_eq!(
            asked
                .borrow()
                .iter()
                .map(|request| request["operation"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
            ["query", "set", "set", "query"]
        );
    }

    #[test]
    fn a_refusal_or_an_older_desktop_keeps_the_choice_shown_and_says_why() {
        stand_a_desktop_up(|_| Ok(answer(Choice::Ask)));
        let mut section = Section::default();
        section.refresh();

        stand_a_desktop_up(|_| {
            Ok(serde_json::to_vec(&Reply::Unavailable {
                version: SERVICE_VERSION,
                reason: "Not now.".to_owned(),
            })
            .unwrap())
        });
        section.choose(Choice::Off);
        assert_eq!(section.choice, Some(Choice::Ask));
        assert_eq!(reason(&section).as_deref(), Some("Not now."));

        stand_a_desktop_up(|_| Ok(br#"{"error":"unknown service"}"#.to_vec()));
        section.choose(Choice::Off);
        assert_eq!(section.choice, Some(Choice::Ask));
        assert!(reason(&section)
            .as_deref()
            .is_some_and(|r| r.contains("Restart SeedDesk")));

        stand_a_desktop_up(|_| Err("gone".to_owned()));
        section.refresh();
        assert_eq!(section.choice, Some(Choice::Ask));
        assert!(reason(&section)
            .as_deref()
            .is_some_and(|r| r.contains("could not be reached")));
    }

    #[test]
    fn immediate_is_explained_with_the_work_it_can_lose() {
        assert!(Choice::Immediate
            .explanation()
            .contains("unsaved work is lost"));
        assert_eq!(
            Choice::ALL.map(Choice::label),
            ["Immediate", "Ask", "Off"],
            "exactly the three choices, in the order the page offers them"
        );
    }
}

#[cfg(test)]
mod work_tests {
    use super::*;
    use seeddesk_settings_ui::test_support::ControlledLane;

    #[test]
    fn held_query_and_choices_have_one_physical_worker_and_latest_intent() {
        let sent = ControlledLane::new();
        let mut section = Section::default();
        section.work.start = sent.starter();
        section.refresh();
        section.choose(Choice::Immediate);
        section.choose(Choice::Off);
        assert_eq!(sent.len(), 1);
        assert!(section.busy());
        sent.reply(0, Ok(Choice::Ask));
        section.poll();
        assert_eq!(section.choice, Some(Choice::Off));
        assert_eq!(sent.len(), 2);
        sent.with_calls(|calls| assert!(matches!(calls[1].0, Job::Choose(Choice::Off))));
        sent.reply(1, Ok(Choice::Off));
        section.poll();
        assert!(!section.busy());
        assert_eq!(
            section.work().unwrap().state,
            seeddesk_app_ui::inventory::WorkState::Succeeded
        );
    }
}
