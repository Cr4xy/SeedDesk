//! Keyboard Typing tab model: queries/applies repeat via the authenticated keyboard service without
//! duplicating desktop limits.
//! Runs on its own actor rather than the window thread so slow desktop replies never block input.

use super::service;
use crate::localization::{message, text as t, Failure};
use seeddesk_control_ui::{Action, Model, Row, UnsavedForm, View};
use serde::{Deserialize, Serialize};

/// How a held key repeats, in the terms the desktop states it in: the wait
/// before the first repetition, then repetitions per second.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Repeat {
    Disabled,
    Enabled { delay_millis: u32, rate_hz: u32 },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct Settings {
    pub repeat: Repeat,
    /// Whether this is a choice somebody made, rather than the desktop's own.
    pub chosen: bool,
    pub default: Repeat,
    /// The delays and rates a choice may name, inclusive.
    pub delay_millis: (u32, u32),
    pub rate_hz: (u32, u32),
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    QueryKeyRepeat {
        service: &'static str,
        version: u32,
    },
    SetKeyRepeat {
        service: &'static str,
        version: u32,
        repeat: Option<Repeat>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    KeyRepeat {
        version: u32,
        #[serde(flatten)]
        settings: Settings,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

fn call(request: &Request) -> Result<Settings, Failure> {
    let changes = matches!(request, Request::SetKeyRepeat { .. });
    match service::call_keyboard(request, changes, "key repeat")? {
        Reply::KeyRepeat {
            version: 1,
            settings,
        } => Ok(settings),
        Reply::Unavailable { version: 1, reason } => Err(Failure::External(reason)),
        Reply::KeyRepeat { version, .. } | Reply::Unavailable { version, .. } => {
            Err(service::version_mismatch("key repeat service", version))
        }
    }
}

pub fn query() -> Result<Settings, Failure> {
    call(&Request::QueryKeyRepeat {
        service: "keyboard",
        version: 1,
    })
}

/// Sets key repeat (None reverts to the desktop default).
/// An uncertain reply is returned as an error and never treated as confirmed.
pub fn set(repeat: Option<Repeat>) -> Result<Settings, Failure> {
    call(&Request::SetKeyRepeat {
        service: "keyboard",
        version: 1,
        repeat,
    })
}

const DELAY: &str = "key-repeat-delay";
const RATE: &str = "key-repeat-rate";
const APPLY: &str = "key-repeat-apply";

#[derive(Default)]
pub struct Typing {
    settings: Option<Settings>,
    draft_delay: Option<i64>,
    draft_rate: Option<i64>,
    error: Option<Failure>,
}

impl Typing {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The delay and rate the fields stand at: what is typed, or the repeat in
    /// force, or, while repeating is off, the desktop's own.
    fn shown(&self, settings: &Settings) -> (i64, i64) {
        let (delay, rate) = Self::standing(settings);
        (
            self.draft_delay.unwrap_or(delay),
            self.draft_rate.unwrap_or(rate),
        )
    }

    /// What the fields stand at with nothing typed.
    fn standing(settings: &Settings) -> (i64, i64) {
        match (settings.repeat, settings.default) {
            (
                Repeat::Enabled {
                    delay_millis,
                    rate_hz,
                },
                _,
            )
            | (
                Repeat::Disabled,
                Repeat::Enabled {
                    delay_millis,
                    rate_hz,
                },
            ) => (i64::from(delay_millis), i64::from(rate_hz)),
            (Repeat::Disabled, Repeat::Disabled) => (
                i64::from(settings.delay_millis.0),
                i64::from(settings.rate_hz.1),
            ),
        }
    }

    /// Whether something typed is not the repeat in force. While repeating is
    /// off the fields are too, and what they hold is nobody's choice.
    fn drafted(&self) -> bool {
        let Some(settings) = &self.settings else {
            return self.draft_delay.is_some() || self.draft_rate.is_some();
        };
        matches!(settings.repeat, Repeat::Enabled { .. })
            && self.shown(settings) != Self::standing(settings)
    }

    fn change(&mut self, repeat: Option<Repeat>) {
        match set(repeat) {
            Ok(settings) => {
                self.settings = Some(settings);
                self.draft_delay = None;
                self.draft_rate = None;
                self.error = None;
            }
            Err(failure) => self.error = Some(failure),
        }
    }

    /// The repeat the fields describe, held to the limits the desktop stated.
    fn described(
        &self,
        settings: &Settings,
        fields: &std::collections::BTreeMap<String, String>,
    ) -> Repeat {
        let (shown_delay, shown_rate) = self.shown(settings);
        let read = |id: &str, shown: i64, (low, high): (u32, u32)| {
            let value = fields
                .get(id)
                .and_then(|text| text.trim().parse::<i64>().ok())
                .unwrap_or(shown);
            u32::try_from(value.clamp(i64::from(low), i64::from(high)))
                .expect("a value held between two u32 limits")
        };
        Repeat::Enabled {
            delay_millis: read(DELAY, shown_delay, settings.delay_millis),
            rate_hz: read(RATE, shown_rate, settings.rate_hz),
        }
    }
}

fn describe(repeat: Repeat) -> String {
    match repeat {
        Repeat::Disabled => t("Held keys do not repeat").to_owned(),
        Repeat::Enabled {
            delay_millis,
            rate_hz,
        } => message(
            "key-repeat-schedule",
            &[
                ("delay", &delay_millis.to_string()),
                ("rate", &rate_hz.to_string()),
            ],
        ),
    }
}

impl Model for Typing {
    fn view(&self) -> View {
        let mut rows = vec![
            Row::heading("key-repeat-heading", t("Key repeat")),
            Row::text(
                "key-repeat-scope",
                t("Holding a key down types it again and again. This applies to every app and to the desktop's own text boxes."),
            ),
        ];
        let loaded = self.settings.is_some();
        let settings = self.settings.unwrap_or(Settings {
            repeat: Repeat::Disabled,
            chosen: false,
            default: Repeat::Disabled,
            delay_millis: (0, 0),
            rate_hz: (0, 0),
        });
        let on = matches!(settings.repeat, Repeat::Enabled { .. });
        rows.push(Row::check(
            "key-repeat-on",
            t("Repeat a held key"),
            loaded && on,
            loaded,
        ));
        let (delay, rate) = self.shown(&settings);
        let number_row = |id, label, value, (low, high): (u32, u32), unit| {
            let mut row =
                Row::number(id, label, value, (i64::from(low), i64::from(high)), unit).indented();
            row.enabled = loaded && on;
            row
        };
        rows.push(number_row(
            DELAY,
            t("Wait before repeating"),
            delay,
            settings.delay_millis,
            "ms",
        ));
        rows.push(number_row(
            RATE,
            t("Repetitions per second"),
            rate,
            settings.rate_hz,
            "",
        ));
        rows.push(
            Row::button(
                APPLY,
                t("Apply repeat speed"),
                loaded && on && self.drafted(),
            )
            .indented(),
        );
        if loaded {
            rows.push(Row::text("key-repeat-now", describe(settings.repeat)));
        }
        rows.push(Row::button(
            "key-repeat-default",
            if loaded {
                message(
                    "key-repeat-use-default",
                    &[("schedule", &describe(settings.default))],
                )
            } else {
                t("Use the desktop's own repeat").to_owned()
            },
            loaded && settings.chosen,
        ));
        rows.push(Row::text(
            "key-repeat-try",
            t("To try a change, hold a key down in any text box."),
        ));
        rows.push(Row::button("key-repeat-refresh", t("Refresh"), true));
        View {
            title: t("Typing").into(),
            rows,
            notice: self.error.as_ref().map(Failure::render),
        }
    }

    fn action(&mut self, action: Action) {
        match action {
            Action::Edit { id, value } => {
                // Text that says no number drafts none, rather than leaving
                // the number typed before it to be applied.
                let value = value.trim().parse::<i64>().ok();
                match id.as_str() {
                    DELAY => self.draft_delay = value,
                    RATE => self.draft_rate = value,
                    _ => {}
                }
            }
            Action::Activate { id, fields } => {
                if id == "key-repeat-refresh" {
                    self.refresh();
                    return;
                }
                let Some(settings) = self.settings else {
                    return;
                };
                match id.as_str() {
                    "key-repeat-on" if matches!(settings.repeat, Repeat::Enabled { .. }) => {
                        self.change(Some(Repeat::Disabled));
                    }
                    "key-repeat-on" | APPLY => {
                        let repeat = self.described(&settings, &fields);
                        self.change(Some(repeat));
                    }
                    "key-repeat-default" => self.change(None),
                    _ => {}
                }
            }
        }
    }

    fn refresh(&mut self) {
        match query() {
            Ok(settings) => {
                self.settings = Some(settings);
                self.error = None;
            }
            Err(failure) => {
                self.settings = None;
                self.error = Some(failure);
            }
        }
    }

    /// Read as the page opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }

    fn unsaved(&self) -> Option<UnsavedForm> {
        self.drafted().then(|| UnsavedForm {
            what: t("the key repeat settings").into(),
            save: APPLY.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_control_ui::RowKind;
    use seeddesk_settings_ui::test_support::form_helpers::{
        edit, press_with as press, require_row,
    };
    use std::{cell::RefCell, rc::Rc};

    const ANSWER: &[u8] = br#"{"result":"key_repeat","version":1,"repeat":{"kind":"enabled","delay_millis":600,"rate_hz":25},"chosen":false,"default":{"kind":"enabled","delay_millis":600,"rate_hz":25},"delay_millis":[150,1000],"rate_hz":[5,50]}"#;

    fn desktop() -> Rc<RefCell<Vec<String>>> {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let seen = sent.clone();
        let kept = Rc::new(RefCell::new(None::<serde_json::Value>));
        service::stand_a_desktop_up(move |body| {
            seen.borrow_mut()
                .push(String::from_utf8(body.to_vec()).unwrap());
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            if request["operation"] == "set_key_repeat" {
                *kept.borrow_mut() = Some(request["repeat"].clone()).filter(|v| !v.is_null());
            }
            let mut answer: serde_json::Value = serde_json::from_slice(ANSWER).unwrap();
            if let Some(repeat) = kept.borrow().clone() {
                answer["repeat"] = repeat;
                answer["chosen"] = true.into();
            }
            Ok(serde_json::to_vec(&answer).unwrap())
        });
        sent
    }

    #[track_caller]
    fn row(page: &Typing, id: &str) -> Row {
        require_row(&page.view(), id).clone()
    }

    #[test]
    fn key_repeat_wire_matches_the_desktop_exactly() {
        let sent = desktop();
        assert_eq!(
            query().unwrap(),
            Settings {
                repeat: Repeat::Enabled {
                    delay_millis: 600,
                    rate_hz: 25
                },
                chosen: false,
                default: Repeat::Enabled {
                    delay_millis: 600,
                    rate_hz: 25
                },
                delay_millis: (150, 1000),
                rate_hz: (5, 50),
            }
        );
        set(Some(Repeat::Enabled {
            delay_millis: 250,
            rate_hz: 40,
        }))
        .unwrap();
        set(Some(Repeat::Disabled)).unwrap();
        set(None).unwrap();
        assert_eq!(
            *sent.borrow(),
            [
                r#"{"operation":"query_key_repeat","service":"keyboard","version":1}"#,
                r#"{"operation":"set_key_repeat","service":"keyboard","version":1,"repeat":{"kind":"enabled","delay_millis":250,"rate_hz":40}}"#,
                r#"{"operation":"set_key_repeat","service":"keyboard","version":1,"repeat":{"kind":"disabled"}}"#,
                r#"{"operation":"set_key_repeat","service":"keyboard","version":1,"repeat":null}"#,
            ]
        );
        service::stand_a_desktop_up(|_| {
            Ok(br#"{"result":"unavailable","version":1,"reason":"Keyboard unavailable"}"#.to_vec())
        });
        assert_eq!(query().unwrap_err().render(), "Keyboard unavailable");
    }

    #[test]
    fn typed_speeds_wait_for_apply_and_are_held_to_the_desktops_limits() {
        let sent = desktop();
        let mut page = Typing::new();
        page.refresh();
        assert_eq!(row(&page, "key-repeat-on").kind, RowKind::Check(true));
        assert!(!row(&page, "key-repeat-apply").enabled);
        assert!(!row(&page, "key-repeat-default").enabled);
        for typed in ["2", "25", "250"] {
            edit(&mut page, DELAY, typed);
        }
        assert_eq!(sent.borrow().len(), 1, "only the opening query was sent");
        assert!(row(&page, "key-repeat-apply").enabled);
        press(
            &mut page,
            "key-repeat-apply",
            &[(DELAY, "250"), (RATE, "500")],
        );
        assert_eq!(
            sent.borrow().last().unwrap(),
            r#"{"operation":"set_key_repeat","service":"keyboard","version":1,"repeat":{"kind":"enabled","delay_millis":250,"rate_hz":50}}"#
        );
        assert!(
            !row(&page, "key-repeat-apply").enabled,
            "nothing is left to apply"
        );
        assert!(row(&page, "key-repeat-default").enabled);
        let RowKind::Number(delay) = row(&page, DELAY).kind else {
            panic!("the delay is a number row");
        };
        assert_eq!((delay.value, delay.low, delay.high), (250, 150, 1000));
    }

    #[test]
    fn repeating_can_be_turned_off_and_given_back_to_the_desktop() {
        let sent = desktop();
        let mut page = Typing::new();
        page.refresh();
        press(&mut page, "key-repeat-on", &[]);
        assert_eq!(row(&page, "key-repeat-on").kind, RowKind::Check(false));
        assert_eq!(row(&page, DELAY).indent, 1, "the speed stands in under it");
        assert!(
            !row(&page, DELAY).enabled,
            "a delay means nothing while off"
        );
        press(&mut page, "key-repeat-default", &[]);
        assert_eq!(
            sent.borrow().last().unwrap(),
            r#"{"operation":"set_key_repeat","service":"keyboard","version":1,"repeat":null}"#
        );
        assert_eq!(row(&page, "key-repeat-on").kind, RowKind::Check(true));
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_offers_nothing_to_change() {
        service::stand_a_desktop_up(|_| Err("no desktop".into()));
        let mut page = Typing::new();
        page.refresh();
        let view = page.view();
        assert!(view.notice.is_some());
        assert!(!row(&page, "key-repeat-on").enabled);
        assert!(row(&page, "key-repeat-refresh").enabled);
    }

    #[test]
    fn a_typed_speed_is_unsaved_until_applied_and_a_cleared_one_is_none() {
        let sent = desktop();
        let mut page = Typing::new();
        page.refresh();
        assert_eq!(page.refresh_within(), None);
        edit(&mut page, DELAY, "600");
        assert!(page.unsaved().is_none(), "that is the repeat in force");
        edit(&mut page, DELAY, "250");
        assert!(page.unsaved().is_some());
        edit(&mut page, DELAY, "");
        assert!(page.unsaved().is_none());
        assert!(!row(&page, APPLY).enabled);

        edit(&mut page, RATE, "40");
        let unsaved = page.unsaved().expect("a rate is only typed");
        press(&mut page, &unsaved.save, &[(DELAY, "600"), (RATE, "40")]);
        assert_eq!(
            sent.borrow().last().unwrap(),
            r#"{"operation":"set_key_repeat","service":"keyboard","version":1,"repeat":{"kind":"enabled","delay_millis":600,"rate_hz":40}}"#
        );
        assert!(page.unsaved().is_none());
    }
}
