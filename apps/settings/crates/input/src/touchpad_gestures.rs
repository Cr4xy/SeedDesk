//! Touchpad gestures page: queries and updates desktop-owned preferences via the authenticated
//! application-service relay with no local copy of actions or translations.
//! Runs on its own actor off the window thread so slow desktop replies never block the UI.

use crate::localization::{message, text as t, Failure};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::{dropdown, Action, DropdownOption, Model, Row, View};
use serde::{Deserialize, Serialize};

const SERVICE: &str = "touchpad_gestures";
const SERVICE_VERSION: u32 = 1;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Query {
        service: &'static str,
        version: u32,
    },
    Enable {
        service: &'static str,
        version: u32,
        enabled: bool,
    },
    /// No action puts back what the swipe does by default.
    Choose {
        service: &'static str,
        version: u32,
        swipe: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        action: Option<&'a str>,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    TouchpadGestures {
        version: u32,
        enabled: bool,
        swipes: Vec<Swipe>,
        choices: Vec<Choice>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Swipe {
    /// Its identity, such as `three-left`.
    pub swipe: String,
    pub name: String,
    /// The identity of what it does now; empty for nothing.
    pub action: String,
    pub action_name: String,
    pub default: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    /// The identity choosing it sends; empty for nothing.
    pub action: String,
    pub name: String,
    /// Where the desktop files it, such as "Programs"; empty for nothing.
    pub place: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub enabled: bool,
    pub swipes: Vec<Swipe>,
    pub choices: Vec<Choice>,
}

type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}

/// Under test no request reaches the desktop running the tests: changing it
/// would change the touchpad of whoever ran them.
#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}

const ON: &str = "touchpad-gestures-on";
const SWIPE: &str = "touchpad-gestures-swipe:";
/// Dropdown answer IDs encode `<prefix><swipe>:<action>` so a choice applies to its original swipe
/// even if the list changes between press and answer.
const CHOOSE: &str = "touchpad-gestures-choose:";
const RESTORE: &str = "touchpad-gestures-restore:";
const REFRESH: &str = "touchpad-gestures-refresh";

/// The most swipes the page lists, well within the form's bound on its rows:
/// the desktop has eight.
const MOST_SWIPES: usize = 32;
/// The longest swipe identity the page lists, so its rows' identities stay
/// within the form's bounds. The desktop's are a dozen bytes.
const LONGEST_SWIPE: usize = 64;
/// The longest identity an answer may carry with its prefix and swipe,
/// within the form's bound on an answer's identity.
const LONGEST_ANSWER: usize = 256;
/// The longest name or place the page lists an action by, so a label stays
/// within the form's and the message catalog's bounds.
const LONGEST_NAME: usize = 1024;

pub struct TouchpadGestures {
    relay: Relay,
    preferences: Option<Preferences>,
    error: Option<Failure>,
}

impl Default for TouchpadGestures {
    fn default() -> Self {
        Self::with_relay(Box::new(relay))
    }
}

impl TouchpadGestures {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            preferences: None,
            error: None,
        }
    }

    fn call(&mut self, request: &Request<'_>) -> bool {
        let changes = !matches!(request, Request::Query { .. });
        match self.answer(request, changes) {
            Ok(preferences) => {
                self.preferences = Some(preferences);
                self.error = None;
                true
            }
            Err(failure) => {
                if !changes {
                    self.preferences = None;
                }
                self.error = Some(failure);
                false
            }
        }
    }

    fn answer(&mut self, request: &Request<'_>, changes: bool) -> Result<Preferences, Failure> {
        let body = serde_json::to_vec(request).expect("serialize a touchpad gestures request");
        let answer = (self.relay)(&body).map_err(|failure| match failure {
            NoAnswer::StillWorking(reason) if changes => {
                eprintln!("settings: touchpad gestures change unconfirmed: {reason}");
                Failure::owned(
                    "SeedDesk did not confirm this change in time. Press Refresh to see what is in use.",
                    &[],
                )
            }
            NoAnswer::StillWorking(reason) | NoAnswer::Unreachable(reason) => {
                eprintln!("settings: touchpad gestures request failed: {reason}");
                Failure::owned(
                    "SeedDesk could not be reached to change touchpad gestures. Press Refresh to try again.",
                    &[],
                )
            }
        })?;
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::TouchpadGestures {
                version: SERVICE_VERSION,
                enabled,
                swipes,
                choices,
            }) => Ok(Preferences {
                enabled,
                swipes: swipes
                    .into_iter()
                    .filter(|swipe| {
                        !swipe.swipe.is_empty()
                            && swipe.swipe.len() <= LONGEST_SWIPE
                            && !swipe.swipe.contains(':')
                            && swipe.name.len() <= LONGEST_NAME
                            && swipe.action_name.len() <= LONGEST_NAME
                    })
                    .take(MOST_SWIPES)
                    .collect(),
                choices: choices
                    .into_iter()
                    .filter(|choice| {
                        CHOOSE.len() + LONGEST_SWIPE + 1 + choice.action.len() <= LONGEST_ANSWER
                            && choice.name.len() <= LONGEST_NAME
                            && choice.place.len() <= LONGEST_NAME
                    })
                    .take(dropdown::MAX_OPTIONS)
                    .collect(),
            }),
            Ok(Reply::Unavailable {
                version: SERVICE_VERSION,
                reason,
            }) => Err(Failure::External(reason)),
            Ok(Reply::TouchpadGestures { version, .. } | Reply::Unavailable { version, .. }) => {
                eprintln!("settings: touchpad gestures service answered at version {version}");
                Err(Self::unknown())
            }
            Err(error) => {
                eprintln!("settings: cannot read touchpad gestures answer: {error}");
                Err(Self::unknown())
            }
        }
    }

    fn unknown() -> Failure {
        Failure::owned(
            "This desktop does not offer touchpad gestures yet. Restart SeedDesk to use them.",
            &[],
        )
    }

    /// Give `swipe` the action `action`, or its default when there is none.
    fn choose(&mut self, swipe: &str, action: Option<&str>) {
        let Some(preferences) = &self.preferences else {
            return;
        };
        // The controls are off while swipes go to programs; this holds the
        // model to the same rule for a press that arrives any other way.
        if !preferences.enabled || !preferences.swipes.iter().any(|row| row.swipe == swipe) {
            return;
        }
        self.call(&Request::Choose {
            service: SERVICE,
            version: SERVICE_VERSION,
            swipe,
            action,
        });
    }

    fn enable(&mut self, enabled: bool) {
        self.call(&Request::Enable {
            service: SERVICE,
            version: SERVICE_VERSION,
            enabled,
        });
    }
}

fn choice_label(choice: &Choice) -> String {
    if choice.place.is_empty() {
        choice.name.clone()
    } else {
        message(
            "touchpad-gestures-choice",
            &[("name", &choice.name), ("place", &choice.place)],
        )
    }
}

impl Model for TouchpadGestures {
    fn view(&self) -> View {
        let loaded = self.preferences.is_some();
        let enabled = self
            .preferences
            .as_ref()
            .is_some_and(|preferences| preferences.enabled);
        let mut rows = vec![Row::check(
            ON,
            t("Use three- and four-finger swipes for the desktop"),
            loaded && enabled,
            loaded,
        )];
        // Everything after the box, up to Refresh, is about the swipes the
        // desktop takes, so it stands in under it.
        let under = rows.len();
        rows.push(Row::text(
            "touchpad-gestures-programs",
            t("Scrolling and pinching with two fingers always go to programs, and so does a swipe set to Nothing."),
        ));

        rows.push(Row::heading(
            "touchpad-gestures-swipes-heading",
            t("Swipes"),
        ));
        if let Some(preferences) = &self.preferences {
            let options: Vec<(String, String)> = preferences
                .choices
                .iter()
                .map(|choice| (choice.action.clone(), choice_label(choice)))
                .collect();
            for swipe in &preferences.swipes {
                let chosen = options
                    .iter()
                    .position(|(action, _)| *action == swipe.action);
                rows.push(
                    Row::dropdown(
                        &format!("{SWIPE}{}", swipe.swipe),
                        swipe.name.clone(),
                        options
                            .iter()
                            .map(|(action, label)| {
                                DropdownOption::new(
                                    format!("{CHOOSE}{}:{action}", swipe.swipe),
                                    label.clone(),
                                )
                            })
                            .collect(),
                        chosen,
                        enabled,
                    )
                    // What the desktop says the swipe does when it does
                    // something the list does not offer.
                    .with_placeholder(swipe.action_name.clone()),
                );
                if !swipe.default {
                    rows.push(Row::button(
                        format!("{RESTORE}{}", swipe.swipe),
                        t("Restore default"),
                        enabled,
                    ));
                }
            }
        }
        rows.push(Row::text(
            "touchpad-gestures-direction",
            t("Swiping left brings in what is to the right, as the content follows your fingers. Super+K lists every swipe beside your keyboard shortcuts."),
        ));
        for row in &mut rows[under..] {
            row.indent = 1;
        }
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        View {
            title: t("Touchpad gestures").into(),
            rows,
            notice: self.error.as_ref().map(Failure::render),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        if id == REFRESH {
            self.refresh();
            return;
        }
        if self.preferences.is_none() {
            return;
        }
        match id.as_str() {
            ON => {
                let on = !self
                    .preferences
                    .as_ref()
                    .is_some_and(|preferences| preferences.enabled);
                self.enable(on);
            }
            other => {
                if let Some((swipe, action)) = other
                    .strip_prefix(CHOOSE)
                    .and_then(|choice| choice.split_once(':'))
                {
                    self.choose(swipe, Some(action));
                } else if let Some(swipe) = other.strip_prefix(RESTORE) {
                    self.choose(swipe, None);
                }
            }
        }
    }

    fn refresh(&mut self) {
        self.call(&Request::Query {
            service: SERVICE,
            version: SERVICE_VERSION,
        });
    }

    /// Read as the page opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_services::regional::Language;
    use seeddesk_control_ui::RowKind;
    use std::sync::{Arc, Mutex};

    /// The eight swipes in the order the desktop lists them, with their
    /// default actions.
    const SWIPES: [(&str, &str, &str); 8] = [
        (
            "three-left",
            "Swipe left with three fingers",
            "next-desktop",
        ),
        (
            "three-right",
            "Swipe right with three fingers",
            "previous-desktop",
        ),
        (
            "three-up",
            "Swipe up with three fingers",
            "@window-switcher",
        ),
        ("three-down", "Swipe down with three fingers", "start"),
        (
            "four-left",
            "Swipe left with four fingers",
            "window-next-desktop",
        ),
        (
            "four-right",
            "Swipe right with four fingers",
            "window-previous-desktop",
        ),
        ("four-up", "Swipe up with four fingers", "maximize"),
        ("four-down", "Swipe down with four fingers", "minimize"),
    ];

    const CHOICES: [(&str, &str, &str); 9] = [
        ("", "Nothing", ""),
        ("@window-switcher", "Walk the window switcher", "Window"),
        ("next-desktop", "Switch to the next desktop", "Desktops"),
        (
            "previous-desktop",
            "Switch to the previous desktop",
            "Desktops",
        ),
        ("start", "Open Start", "Desktop"),
        (
            "window-next-desktop",
            "Take the window to the next desktop",
            "Window",
        ),
        (
            "window-previous-desktop",
            "Take the window to the previous desktop",
            "Window",
        ),
        ("maximize", "Maximize or restore the window", "Window"),
        ("minimize", "Minimize the window", "Window"),
    ];

    fn choices() -> Vec<serde_json::Value> {
        CHOICES
            .iter()
            .map(|(action, name, place)| {
                serde_json::json!({"action": action, "name": name, "place": place})
            })
            .collect()
    }

    fn standing(enabled: bool, actions: &[String]) -> serde_json::Value {
        let swipes: Vec<_> = SWIPES
            .iter()
            .zip(actions)
            .map(|((swipe, name, default), action)| {
                let action_name = CHOICES
                    .iter()
                    .find(|(id, _, _)| id == action)
                    .map_or("An action this desktop no longer has", |(_, name, _)| *name);
                serde_json::json!({
                    "swipe": swipe,
                    "name": name,
                    "action": action,
                    "action_name": action_name,
                    "default": action == default,
                })
            })
            .collect();
        serde_json::json!({
            "result": "touchpad_gestures",
            "version": 1,
            "enabled": enabled,
            "swipes": swipes,
            "choices": choices(),
        })
    }

    fn desktop() -> (TouchpadGestures, Arc<Mutex<Vec<String>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let mut enabled = true;
        let mut actions: Vec<String> = SWIPES
            .iter()
            .map(|(_, _, default)| (*default).to_owned())
            .collect();
        let page = TouchpadGestures::with_relay(Box::new(move |body| {
            seen.lock()
                .unwrap()
                .push(String::from_utf8(body.to_vec()).unwrap());
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            match request["operation"].as_str().unwrap() {
                "enable" => enabled = request["enabled"].as_bool().unwrap(),
                "choose" => {
                    let at = SWIPES
                        .iter()
                        .position(|(swipe, _, _)| *swipe == request["swipe"])
                        .unwrap();
                    actions[at] = request["action"]
                        .as_str()
                        .unwrap_or(SWIPES[at].2)
                        .to_owned();
                }
                _ => {}
            }
            Ok(serde_json::to_vec(&standing(enabled, &actions)).unwrap())
        }));
        (page, sent)
    }

    fn answering(answer: &'static [u8]) -> TouchpadGestures {
        TouchpadGestures::with_relay(seeddesk_settings_ui::test_support::relay::static_reply(
            answer,
        ))
    }

    #[track_caller]
    fn row(page: &TouchpadGestures, id: &str) -> Row {
        seeddesk_settings_ui::test_support::form_helpers::require_row(&page.view(), id).clone()
    }

    fn find(page: &TouchpadGestures, id: &str) -> Option<Row> {
        seeddesk_settings_ui::test_support::form_helpers::row(&page.view(), id).cloned()
    }

    #[track_caller]
    fn list(page: &TouchpadGestures, swipe: &str) -> (Row, seeddesk_control_ui::DropdownRow) {
        let view = page.view();
        let id = format!("{SWIPE}{swipe}");
        let row = seeddesk_settings_ui::test_support::form_helpers::require_row(&view, &id).clone();
        let dropdown =
            seeddesk_settings_ui::test_support::form_helpers::dropdown(&view, &id).clone();
        (row, dropdown)
    }

    fn press(page: &mut TouchpadGestures, id: &str) {
        seeddesk_settings_ui::test_support::form_helpers::press(page, id);
    }

    /// Choose `action` in `swipe`'s list, exactly as the form reports a
    /// choice: a press on the answer's own identity.
    fn choose(page: &mut TouchpadGestures, swipe: &str, action: &str) {
        let (_, list) = list(page, swipe);
        let answer = list
            .options
            .iter()
            .find(|option| option.id == format!("{CHOOSE}{swipe}:{action}"))
            .unwrap_or_else(|| panic!("{swipe} offers no {action}"))
            .id
            .clone();
        press(page, &answer);
    }

    /// The exact bytes this page sends, which the desktop's own service
    /// handler reads the same way.
    #[test]
    fn the_requests_and_answers_are_the_ones_the_desktop_speaks() {
        let (mut page, sent) = desktop();
        page.refresh();
        // The one box gives every swipe to programs, and takes them back.
        press(&mut page, ON);
        press(&mut page, ON);
        choose(&mut page, "three-left", "");
        choose(&mut page, "three-left", "@window-switcher");
        press(&mut page, &format!("{RESTORE}three-left"));
        assert_eq!(
            *sent.lock().unwrap(),
            [
                r#"{"operation":"query","service":"touchpad_gestures","version":1}"#,
                r#"{"operation":"enable","service":"touchpad_gestures","version":1,"enabled":false}"#,
                r#"{"operation":"enable","service":"touchpad_gestures","version":1,"enabled":true}"#,
                r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"three-left","action":""}"#,
                r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"three-left","action":"@window-switcher"}"#,
                r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"three-left"}"#,
            ]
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
    fn every_swipe_is_listed_in_order_with_what_it_does_now() {
        let (mut page, _) = desktop();
        page.refresh();
        let swipes: Vec<String> = page
            .view()
            .rows
            .into_iter()
            .filter(|row| row.id.starts_with(SWIPE))
            .map(|row| row.label)
            .collect();
        assert_eq!(swipes, SWIPES.map(|(_, name, _)| name.to_owned()).to_vec());
        let (three_left_row, three_left) = list(&page, "three-left");
        assert!(three_left_row.enabled);
        assert_eq!(
            three_left.shown(),
            ("Switch to the next desktop (Desktops)", true)
        );
        assert_eq!(three_left.options.len(), CHOICES.len());
        assert_eq!(
            three_left.options[0].label, "Nothing",
            "nothing has no place"
        );
        assert_eq!(
            list(&page, "three-up").1.shown(),
            ("Walk the window switcher (Window)", true)
        );
        assert!(
            page.view()
                .rows
                .iter()
                .all(|row| !row.id.starts_with(RESTORE)),
            "every swipe does what it does by default"
        );
        assert!(row(&page, "touchpad-gestures-direction")
            .label
            .contains("Super+K"));
        assert!(page.view().notice.is_none());
    }

    #[test]
    fn a_changed_swipe_offers_its_default_back_and_restoring_it_withdraws_the_offer() {
        let (mut page, sent) = desktop();
        page.refresh();
        choose(&mut page, "four-down", "start");
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"four-down","action":"start"}"#
        );
        assert_eq!(
            list(&page, "four-down").1.shown(),
            ("Open Start (Desktop)", true)
        );
        let restore = format!("{RESTORE}four-down");
        let offered = row(&page, &restore);
        assert_eq!(offered.label, "Restore default");
        assert!(offered.enabled);
        let rows = page.view().rows;
        let at = rows.iter().position(|row| row.id == restore).unwrap();
        assert_eq!(
            rows[at - 1].id,
            format!("{SWIPE}four-down"),
            "the offer stands under the list it was changed in"
        );

        press(&mut page, &restore);
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"four-down"}"#
        );
        assert!(find(&page, &restore).is_none());
        assert_eq!(
            list(&page, "four-down").1.shown(),
            ("Minimize the window (Window)", true)
        );
    }

    #[test]
    fn leaving_swipes_to_programs_turns_every_swipe_control_off() {
        let (mut page, sent) = desktop();
        page.refresh();
        choose(&mut page, "three-down", "");
        press(&mut page, ON);
        assert_eq!(row(&page, ON).kind, RowKind::Check(false));
        assert!(row(&page, ON).enabled, "the switch itself stays on hand");
        assert_eq!(row(&page, ON).indent, 0);
        assert_eq!(
            list(&page, "three-left").0.indent,
            1,
            "the swipes stand in under the box"
        );
        for (swipe, _, _) in SWIPES {
            assert!(!list(&page, swipe).0.enabled, "{swipe}");
        }
        assert!(!row(&page, &format!("{RESTORE}three-down")).enabled);

        // A press that reaches the model anyway asks for nothing.
        let before = sent.lock().unwrap().len();
        press(&mut page, &format!("{CHOOSE}three-left:start"));
        press(&mut page, &format!("{RESTORE}three-down"));
        assert_eq!(sent.lock().unwrap().len(), before);

        press(&mut page, ON);
        assert!(list(&page, "three-left").0.enabled);
        assert!(row(&page, &format!("{RESTORE}three-down")).enabled);
    }

    #[test]
    fn an_action_the_list_does_not_offer_is_shown_in_the_desktops_words() {
        let mut page = answering(
            br#"{"result":"touchpad_gestures","version":1,"enabled":true,"swipes":[{"swipe":"three-left","name":"Swipe left with three fingers","action":"gone","action_name":"An action this desktop no longer has","default":false}],"choices":[{"action":"","name":"Nothing","place":""}]}"#,
        );
        page.refresh();
        let (_, three_left) = list(&page, "three-left");
        assert_eq!(three_left.chosen, None);
        assert_eq!(
            three_left.shown(),
            ("An action this desktop no longer has", false)
        );
        assert!(row(&page, &format!("{RESTORE}three-left")).enabled);
    }

    #[test]
    fn a_refusal_is_shown_in_the_desktops_words_and_an_older_desktop_is_named() {
        let mut page =
            answering(br#"{"result":"unavailable","version":1,"reason":"No touchpad here"}"#);
        page.refresh();
        assert_eq!(page.view().notice.as_deref(), Some("No touchpad here"));
        assert!(!row(&page, ON).enabled);
        assert!(page
            .view()
            .rows
            .iter()
            .all(|row| !row.id.starts_with(SWIPE)));
        assert!(row(&page, REFRESH).enabled);

        let mut page = answering(br#"{"error":"unknown service"}"#);
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("Restart SeedDesk")));

        let mut page = answering(
            br#"{"result":"touchpad_gestures","version":2,"enabled":true,"swipes":[],"choices":[]}"#,
        );
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("Restart SeedDesk")));
    }

    #[test]
    fn a_refused_choice_keeps_the_list_and_says_why() {
        let answers = Arc::new(Mutex::new(0));
        let count = answers.clone();
        let mut page = TouchpadGestures::with_relay(Box::new(move |_| {
            let mut count = count.lock().unwrap();
            *count += 1;
            Ok(if *count == 1 {
                serde_json::to_vec(&standing(
                    true,
                    &SWIPES.map(|(_, _, default)| default.to_owned()),
                ))
                .unwrap()
            } else {
                br#"{"result":"unavailable","version":1,"reason":"That action is not available any more. Choose another one."}"#.to_vec()
            })
        }));
        page.refresh();
        choose(&mut page, "three-left", "start");
        assert_eq!(
            page.view().notice.as_deref(),
            Some("That action is not available any more. Choose another one.")
        );
        assert_eq!(
            list(&page, "three-left").1.shown(),
            ("Switch to the next desktop (Desktops)", true),
            "what was shown stays until the desktop says otherwise"
        );
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_offers_nothing_to_change() {
        let mut page = TouchpadGestures::new();
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("could not be reached")));
        assert!(!row(&page, ON).enabled);
        assert!(row(&page, REFRESH).enabled);
    }

    #[test]
    fn an_unconfirmed_change_keeps_what_was_shown_and_says_to_refresh() {
        let first = serde_json::to_vec(&standing(
            true,
            &SWIPES.map(|(_, _, default)| default.to_owned()),
        ))
        .unwrap();
        let mut page = TouchpadGestures::with_relay(
            seeddesk_settings_ui::test_support::relay::first_then_still_working(first, "slow"),
        );
        page.refresh();
        press(&mut page, ON);
        assert_eq!(row(&page, ON).kind, RowKind::Check(true));
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("did not confirm")));
    }

    #[test]
    fn the_page_speaks_german_and_keeps_the_desktops_names_as_given() {
        crate::localization::CATALOG.validate().unwrap();
        let (mut page, _) = desktop();
        page.refresh();
        choose(&mut page, "four-up", "");
        seeddesk_settings_ui::test_support::with_language(Language::German, || {
            let view = page.view();
            assert_eq!(view.title, "Touchpad-Gesten");
            assert_eq!(
                row(&page, ON).label,
                "Wischbewegungen mit drei und vier Fingern für den Desktop verwenden"
            );
            assert_eq!(
                row(&page, &format!("{RESTORE}four-up")).label,
                "Standard wiederherstellen"
            );
            assert!(row(&page, "touchpad-gestures-direction")
                .label
                .starts_with("Wenn Sie nach links wischen"));
            assert_eq!(row(&page, REFRESH).label, "Aktualisieren");
            // The desktop has already put these in the person's language.
            let (three_left_row, three_left) = list(&page, "three-left");
            assert_eq!(three_left_row.label, "Swipe left with three fingers");
            assert_eq!(
                three_left.shown(),
                ("Switch to the next desktop (Desktops)", true)
            );
        });
    }
}
