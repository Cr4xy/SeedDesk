//! Sends typed keyboard requests via the authenticated app-service relay so the desktop decides.
//! Replies reflect desktop settings, not the compositor's seat keymap (see
//! crate::keyboard::keymap).

use crate::localization::Failure;
#[cfg(not(test))]
use seeddesk_app_services::desktop_service;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

/// All keyboard services share one relay. Report the first failure of an
/// outage even when successive requests run on different worker threads.
#[derive(Default)]
struct TransportLog(AtomicBool);
impl TransportLog {
    fn failure(&self, reason: &str, write: impl FnOnce(&str)) {
        if !self.0.swap(true, Ordering::AcqRel) {
            write(reason);
        }
    }

    fn answer<T>(&self, answer: Result<T, String>) -> Result<T, String> {
        if answer.is_ok() {
            self.0.store(false, Ordering::Release);
        }
        answer
    }
}
static TRANSPORT_LOG: TransportLog = TransportLog(AtomicBool::new(false));

/// The version of the request and answer this window speaks. A desktop that
/// answers another one is a desktop that does not know this window.
const SERVICE_VERSION: u32 = 1;
const SERVICE: &str = "keyboard";

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Query {
        service: &'static str,
        version: u32,
    },
    SetIfCurrent {
        service: &'static str,
        version: u32,
        expected: &'a Declaration,
        layout: &'a str,
        variant: &'a str,
        options: &'a str,
    },
    Reset {
        service: &'static str,
        version: u32,
    },
    SetInputMethod {
        service: &'static str,
        version: u32,
        engine: Option<&'a str>,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    Keyboard {
        version: u32,
        #[serde(flatten)]
        settings: Settings,
    },
    /// The keyboard changed since the answer a change was built on, so the
    /// desktop changed nothing; these are its fields now.
    ChangedElsewhere {
        version: u32,
        #[serde(flatten)]
        settings: Settings,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

/// Everything one answer says about the layouts, exactly as it said it: what
/// a change built on that answer expects the desktop still to have.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Declaration {
    pub layout: String,
    pub variant: String,
    pub options: String,
    pub chosen: bool,
    pub default_layout: String,
    pub default_variant: String,
    pub default_options: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Keyboard(Settings),
    /// A change it did not make, because another window changed the keyboard
    /// since the answer the change was built on; the keyboard it has instead.
    ChangedElsewhere(Settings),
}

impl Answer {
    #[must_use]
    pub fn settings(self) -> Settings {
        match self {
            Self::Keyboard(settings) | Self::ChangedElsewhere(settings) => settings,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub layout: String,
    pub variant: String,
    pub options: String,
    /// Whether somebody chose this, rather than it being the keyboard the
    /// desktop starts on.
    pub chosen: bool,
    pub default_layout: String,
    pub default_variant: String,
    pub default_options: String,
    /// The input method chosen, by the name the desktop spells it with, which
    /// a desktop that offers none leaves out.
    #[serde(default)]
    pub input_method: Option<String>,
    #[serde(default)]
    pub input_method_active: bool,
}

impl Settings {
    #[must_use]
    pub fn declaration(&self) -> Declaration {
        Declaration {
            layout: self.layout.clone(),
            variant: self.variant.clone(),
            options: self.options.clone(),
            chosen: self.chosen,
            default_layout: self.default_layout.clone(),
            default_variant: self.default_variant.clone(),
            default_options: self.default_options.clone(),
        }
    }
}

pub fn query() -> Result<Settings, Failure> {
    settle(
        &Request::Query {
            service: SERVICE,
            version: SERVICE_VERSION,
        },
        relay,
    )
    .map(Answer::settings)
}

/// Sets the layout only if the desktop still matches expected (otherwise no-op returning current
/// settings). On error or refusal, the session keeps its previous keyboard.
pub fn set_if_current(
    expected: &Declaration,
    layout: &str,
    variant: &str,
    options: &str,
) -> Result<Answer, Failure> {
    settle(
        &Request::SetIfCurrent {
            service: SERVICE,
            version: SERVICE_VERSION,
            expected,
            layout,
            variant,
            options,
        },
        relay,
    )
}

pub fn reset() -> Result<Settings, Failure> {
    settle(
        &Request::Reset {
            service: SERVICE,
            version: SERVICE_VERSION,
        },
        relay,
    )
    .map(Answer::settings)
}

pub fn set_input_method(engine: Option<&str>) -> Result<Settings, Failure> {
    settle(
        &Request::SetInputMethod {
            service: SERVICE,
            version: SERVICE_VERSION,
            engine,
        },
        relay,
    )
    .map(Answer::settings)
}

/// Must never reach the real socket under test-support, as tests run inside a live SeedDesk
/// session.
#[cfg(not(test))]
pub(crate) fn relay(body: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(feature = "test-support")]
    if let Some(reply) = PRETEND.with(|p| p.borrow().as_ref().map(|desktop| desktop(body))) {
        return reply;
    }

    TRANSPORT_LOG.answer(
        desktop_service::call_for_answer(body).map_err(|failure| match failure {
            desktop_service::NoAnswer::StillWorking(reason) => format!("uncertain: {reason}"),
            desktop_service::NoAnswer::Unreachable(reason) => reason,
        }),
    )
}

/// As [`relay`], for a request the desktop answers only once the person has
/// finished with a dialog it opened: only sending the request is bounded,
/// and the answer is waited for as long as the person takes.
#[cfg(not(test))]
pub(crate) fn relay_after_person(body: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(feature = "test-support")]
    if has_test_desktop() {
        return relay(body);
    }

    TRANSPORT_LOG.answer(
        desktop_service::subscribe(body).and_then(|mut subscription| {
            subscription
                .next_message()
                .map(<[u8]>::to_vec)
                .map_err(|reason| format!("uncertain: {reason}"))
        }),
    )
}

pub(crate) const UNCONFIRMED_CHANGE: &str = "SeedDesk did not confirm this change in time. Close and reopen Settings to see what is in use.";
pub(crate) const UNREACHABLE: &str = "SeedDesk could not be reached to change the keyboard. Close and reopen Settings, then try again.";
pub(super) const VERSION_MISMATCH: &str = "This desktop and Settings do not agree about changing the keyboard. Restart SeedDesk, then try again.";
pub(super) const BAD_ANSWER: &str = "This desktop answered about the keyboard in a way Settings does not understand. Restart SeedDesk, then try again.";

pub(super) fn call_keyboard<Req: Serialize, Rep: serde::de::DeserializeOwned>(
    request: &Req,
    changes: bool,
    context: &str,
) -> Result<Rep, Failure> {
    call_json(request, changes, UNREACHABLE, BAD_ANSWER, context, relay)
}

pub(super) fn call_json<Req: Serialize, Rep: serde::de::DeserializeOwned>(
    request: &Req,
    changes: bool,
    unreachable: &'static str,
    bad_answer: &'static str,
    context: &str,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Rep, Failure> {
    let body = serde_json::to_vec(request).map_err(|error| {
        eprintln!("settings: cannot prepare {context} request: {error}");
        Failure::owned(
            "Settings could not prepare the request. Close and reopen Settings, then try again.",
            &[],
        )
    })?;
    let answer = call(&body).map_err(|reason| transport_failure(reason, unreachable, changes))?;
    serde_json::from_slice(&answer).map_err(|error| {
        eprintln!("settings: cannot read {context} answer: {error}");
        Failure::owned(bad_answer, &[])
    })
}

pub(super) fn version_mismatch(context: &str, version: u32) -> Failure {
    eprintln!("settings: {context} answered at version {version}");
    Failure::owned(VERSION_MISMATCH, &[])
}

pub(crate) fn transport_failure(
    reason: String,
    unreachable: &'static str,
    changes: bool,
) -> Failure {
    TRANSPORT_LOG.failure(&reason, |reason| {
        eprintln!("settings: desktop request failed: {reason}")
    });
    if changes && reason.starts_with("uncertain: ") {
        Failure::owned(UNCONFIRMED_CHANGE, &[])
    } else {
        Failure::owned(unreachable, &[])
    }
}

#[cfg(test)]
pub(crate) fn relay(body: &[u8]) -> Result<Vec<u8>, String> {
    TRANSPORT_LOG.answer(PRETEND.with(|pretend| {
        pretend.borrow().as_ref().map_or_else(
            || Err("no desktop was stood up for this test".to_owned()),
            |desktop| desktop(body),
        )
    }))
}

#[cfg(test)]
pub(crate) fn relay_after_person(body: &[u8]) -> Result<Vec<u8>, String> {
    relay(body)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The desktop a test is answering as, if any.
    #[allow(clippy::type_complexity)]
    static PRETEND: std::cell::RefCell<Option<Box<dyn Fn(&[u8]) -> Result<Vec<u8>, String>>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_a_desktop_up(desktop: impl Fn(&[u8]) -> Result<Vec<u8>, String> + 'static) {
    PRETEND.with(|pretend| *pretend.borrow_mut() = Some(Box::new(desktop)));
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn keyboard_answer(settings: &Settings) -> Vec<u8> {
    serde_json::to_vec(&Reply::Keyboard {
        version: SERVICE_VERSION,
        settings: settings.clone(),
    })
    .expect("a bounded keyboard answer")
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn changed_elsewhere_answer(settings: &Settings) -> Vec<u8> {
    serde_json::to_vec(&Reply::ChangedElsewhere {
        version: SERVICE_VERSION,
        settings: settings.clone(),
    })
    .expect("a bounded keyboard answer")
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn refusal_answer(reason: &str) -> Vec<u8> {
    serde_json::to_vec(&Reply::Unavailable {
        version: SERVICE_VERSION,
        reason: reason.to_owned(),
    })
    .expect("a bounded refusal")
}

fn settle(
    request: &Request<'_>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Answer, Failure> {
    let reply: Reply = call_json(
        request,
        !matches!(request, Request::Query { .. }),
        UNREACHABLE,
        BAD_ANSWER,
        "keyboard",
        call,
    )?;
    match reply {
        Reply::Keyboard {
            version: SERVICE_VERSION,
            settings,
        } => Ok(Answer::Keyboard(settings)),
        Reply::ChangedElsewhere {
            version: SERVICE_VERSION,
            settings,
        } => Ok(Answer::ChangedElsewhere(settings)),
        Reply::Unavailable {
            version: SERVICE_VERSION,
            reason,
        } => Err(Failure::External(reason)),
        Reply::Keyboard { version, .. }
        | Reply::ChangedElsewhere { version, .. }
        | Reply::Unavailable { version, .. } => Err(version_mismatch("keyboard service", version)),
    }
}

#[cfg(feature = "test-support")]
pub(crate) fn has_test_desktop() -> bool {
    PRETEND.with(|p| p.borrow().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn relay_failures_log_once_across_workers_until_a_success() {
        let log = TransportLog::default();
        let written = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for at in 0..8 {
                let (log, written) = (&log, &written);
                scope.spawn(move || {
                    log.failure(&format!("outage {at}"), |reason| {
                        written.lock().unwrap().push(reason.to_owned())
                    })
                });
            }
        });
        assert_eq!(written.lock().unwrap().len(), 1);
        assert!(log.answer::<()>(Err("still unreachable".into())).is_err());
        log.failure("still unreachable", |reason| {
            written.lock().unwrap().push(reason.to_owned())
        });
        assert_eq!(written.lock().unwrap().len(), 1);
        log.answer(Ok(())).unwrap();
        log.failure("after recovery", |reason| {
            written.lock().unwrap().push(reason.to_owned())
        });
        log.failure("same new outage", |reason| {
            written.lock().unwrap().push(reason.to_owned())
        });
        let written = written.lock().unwrap();
        assert_eq!(written.len(), 2);
        assert_eq!(written[1], "after recovery");
    }

    fn keyboard_answer(layout: &str, chosen: bool) -> Vec<u8> {
        super::keyboard_answer(&Settings {
            layout: layout.to_owned(),
            chosen,
            default_layout: "de".to_owned(),
            ..Settings::default()
        })
    }

    fn query_with(reply: Result<Vec<u8>, String>) -> Result<Answer, Failure> {
        settle(
            &Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            },
            |_| reply.clone(),
        )
    }

    #[track_caller]
    fn query_err(reply: Result<Vec<u8>, String>) -> String {
        query_with(reply).unwrap_err().render()
    }

    /// Wire contract tested in lockstep with crates/seeddesk-desktop/src/tests/keyboard_policy.rs
    /// (no shared crate dependency).
    #[test]
    fn every_request_is_exactly_the_bytes_the_desktop_decodes() {
        let encoded = |request: &Request<'_>| {
            String::from_utf8(serde_json::to_vec(request).unwrap()).unwrap()
        };
        assert_eq!(
            encoded(&Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            }),
            r#"{"operation":"query","service":"keyboard","version":1}"#
        );
        assert_eq!(
            encoded(&Request::Reset {
                service: SERVICE,
                version: SERVICE_VERSION,
            }),
            r#"{"operation":"reset","service":"keyboard","version":1}"#
        );
        let declared = crate::keyboard::fixture::DEFAULT_LAYOUT;
        assert_eq!(
            encoded(&Request::SetIfCurrent {
                service: SERVICE,
                version: SERVICE_VERSION,
                expected: &Declaration {
                    layout: declared.to_owned(),
                    chosen: false,
                    default_layout: declared.to_owned(),
                    ..Declaration::default()
                },
                layout: "de,us",
                variant: "nodeadkeys,",
                options: "grp:alt_shift_toggle",
            }),
            concat!(
                r#"{"operation":"set_if_current","service":"keyboard","version":1,"#,
                r#""expected":{"layout":"de","variant":"","options":"","chosen":false,"#,
                r#""default_layout":"de","default_variant":"","default_options":""},"#,
                r#""layout":"de,us","variant":"nodeadkeys,","#,
                r#""options":"grp:alt_shift_toggle"}"#
            )
        );
        assert_eq!(
            encoded(&Request::SetInputMethod {
                service: SERVICE,
                version: SERVICE_VERSION,
                engine: Some("fcitx5"),
            }),
            r#"{"operation":"set_input_method","service":"keyboard","version":1,"engine":"fcitx5"}"#
        );
        assert_eq!(
            encoded(&Request::SetInputMethod {
                service: SERVICE,
                version: SERVICE_VERSION,
                engine: None,
            }),
            r#"{"operation":"set_input_method","service":"keyboard","version":1,"engine":null}"#
        );
    }
    #[test]
    fn unconfirmed_changes_name_an_existing_action_and_reads_claim_no_change() {
        stand_a_desktop_up(|_| Err("uncertain: internal request identifier 42".into()));
        assert_eq!(query().unwrap_err().render(), UNREACHABLE);
        assert_eq!(
            set_if_current(&Declaration::default(), "us", "", "")
                .unwrap_err()
                .render(),
            UNCONFIRMED_CHANGE
        );
        assert_eq!(reset().unwrap_err().render(), UNCONFIRMED_CHANGE);
        assert_eq!(
            set_input_method(None).unwrap_err().render(),
            UNCONFIRMED_CHANGE
        );
    }

    #[test]
    fn the_desktops_own_answers_are_read_as_the_desktop_writes_them() {
        let keyboard = concat!(
            r#"{"result":"keyboard","version":1,"layout":"de","variant":"","options":"","#,
            r#""chosen":false,"default_layout":"de","default_variant":"","default_options":""}"#
        );
        let settings = query_with(Ok(keyboard.as_bytes().to_vec()))
            .map(Answer::settings)
            .expect("the desktop's own answer");
        assert_eq!(settings.layout, "de");
        assert!(!settings.chosen);
        assert_eq!(
            settings.input_method, None,
            "a desktop that offers no input method says nothing about one"
        );

        let with_input_method = concat!(
            r#"{"result":"keyboard","version":1,"layout":"de","variant":"","options":"","#,
            r#""chosen":false,"default_layout":"de","default_variant":"","default_options":"","#,
            r#""input_method":"fcitx5","input_method_active":true}"#
        );
        let settings = query_with(Ok(with_input_method.as_bytes().to_vec()))
            .map(Answer::settings)
            .expect("the desktop's own answer");
        assert_eq!(settings.input_method.as_deref(), Some("fcitx5"));
        assert!(settings.input_method_active);

        let changed_elsewhere = concat!(
            r#"{"result":"changed_elsewhere","version":1,"layout":"de,us","variant":",","#,
            r#""options":"compose:ralt","chosen":true,"default_layout":"de","#,
            r#""default_variant":"","default_options":"","input_method":null,"#,
            r#""input_method_active":false}"#
        );
        let answer = query_with(Ok(changed_elsewhere.as_bytes().to_vec()))
            .expect("the desktop's own answer");
        let Answer::ChangedElsewhere(settings) = answer else {
            panic!("a change made elsewhere must not read as this window's own: {answer:?}");
        };
        assert_eq!(settings.layout, "de,us");
        assert_eq!(settings.variant, ",");
        assert_eq!(settings.options, "compose:ralt");
        assert!(settings.chosen);

        let refusal = r#"{"result":"unavailable","version":1,"reason":"No layout was chosen."}"#;
        assert_eq!(
            query_err(Ok(refusal.as_bytes().to_vec())),
            "No layout was chosen."
        );
    }

    #[test]
    fn a_chosen_keyboard_crosses_exactly_as_it_was_chosen() {
        let seen = RefCell::new(None);
        let read = Settings {
            layout: "us".to_owned(),
            options: "compose:ralt".to_owned(),
            chosen: true,
            default_layout: "de".to_owned(),
            ..Settings::default()
        };
        let settings = settle(
            &Request::SetIfCurrent {
                service: SERVICE,
                version: SERVICE_VERSION,
                expected: &read.declaration(),
                layout: "de,us",
                variant: "nodeadkeys,",
                options: "grp:alt_shift_toggle",
            },
            |body| {
                *seen.borrow_mut() =
                    Some(serde_json::from_slice::<serde_json::Value>(body).unwrap());
                Ok(keyboard_answer("de,us", true))
            },
        )
        .map(Answer::settings)
        .expect("an answered request");
        let request = seen.into_inner().expect("one request");
        assert_eq!(request["operation"], "set_if_current");
        assert_eq!(
            request["expected"],
            serde_json::json!({
                "layout": "us", "variant": "", "options": "compose:ralt", "chosen": true,
                "default_layout": "de", "default_variant": "", "default_options": "",
            }),
            "the change carries every field of the answer it was built on"
        );
        assert_eq!(request["service"], SERVICE);
        assert_eq!(request["version"], SERVICE_VERSION);
        assert_eq!(request["layout"], "de,us");
        assert_eq!(request["variant"], "nodeadkeys,");
        assert_eq!(request["options"], "grp:alt_shift_toggle");
        assert_eq!(settings.layout, "de,us");
        assert!(settings.chosen);
        assert_eq!(
            settings.default_layout, "de",
            "the way back is carried with every answer"
        );
    }

    #[test]
    fn asking_what_the_keyboard_is_asks_for_nothing_else() {
        let seen = RefCell::new(None);
        let settings = settle(
            &Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            },
            |body| {
                *seen.borrow_mut() =
                    Some(serde_json::from_slice::<serde_json::Value>(body).unwrap());
                Ok(keyboard_answer("de", false))
            },
        )
        .map(Answer::settings)
        .expect("an answered request");
        let request = seen.into_inner().expect("one request");
        assert_eq!(request["operation"], "query");
        assert_eq!(request.as_object().expect("an object").len(), 3);
        assert!(!settings.chosen);
    }

    #[test]
    fn a_desktop_refusal_is_said_in_the_desktops_own_words() {
        let reason = "A keyboard can hold 4 layouts at once. Remove one, then try again.";
        let error = settle(
            &Request::Reset {
                service: SERVICE,
                version: SERVICE_VERSION,
            },
            |_| {
                Ok(serde_json::to_vec(&Reply::Unavailable {
                    version: SERVICE_VERSION,
                    reason: reason.to_owned(),
                })
                .unwrap())
            },
        )
        .unwrap_err()
        .render();
        assert_eq!(error, reason);
    }

    #[test]
    fn a_desktop_that_speaks_another_version_is_said_to_be_one() {
        let error = query_err(Ok(serde_json::to_vec(&Reply::Keyboard {
            version: SERVICE_VERSION + 1,
            settings: Settings {
                layout: "us".to_owned(),
                chosen: true,
                default_layout: "de".to_owned(),
                ..Settings::default()
            },
        })
        .unwrap()));
        assert!(error.contains("Restart SeedDesk"), "{error}");
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_is_said_to_be_unreachable() {
        let error = query_err(Err("no such socket".to_owned()));
        assert!(error.contains("could not be reached"), "{error}");
        assert!(
            !error.contains("socket"),
            "the person is told what happened, not what a socket is: {error}"
        );
    }

    #[test]
    fn an_answer_this_cannot_read_is_not_read_as_a_keyboard() {
        let error = query_err(Ok(b"{\"result\":\"something else\"}".to_vec()));
        assert!(error.contains("does not understand"), "{error}");
    }
}
