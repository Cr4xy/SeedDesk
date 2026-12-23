//! Desktop-owned clipboard settings form over the authenticated app-service relay (broker keeps
//! copies; desktop generation owns preferences and always-excluded password managers, never
//! duplicated here).
//! Runs on its own actor, never on the window's thread, so slow desktop replies hold up nothing.

use crate::localization::{message, plural, text as t, Failure, Failures};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::{Action, Model, Row, UnsavedForm, View};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

const SERVICE: &str = "clipboard_history";
const SERVICE_VERSION: u32 = 1;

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
        remember: bool,
        keep: u32,
        never_remember: &'a [String],
    },
    ForgetAll {
        service: &'static str,
        version: u32,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    ClipboardHistory {
        version: u32,
        remember: bool,
        keep: u32,
        maximum: u32,
        never_remember: Vec<String>,
        always_excluded: Vec<String>,
        kept: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub remember: bool,
    pub keep: u32,
    pub maximum: u32,
    pub never_remember: Vec<String>,
    /// The password managers the desktop leaves out whatever the person says.
    pub always_excluded: Vec<String>,
    pub kept: u32,
}

type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    seeddesk_app_services::desktop_service::call_for_answer(body)
}

/// Under test no request reaches the desktop running the tests: changing it
/// would change the clipboard history of whoever ran them.
#[cfg(test)]
fn relay(_: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    Err(NoAnswer::Unreachable(
        "Tests cannot reach the live desktop".into(),
    ))
}

const ON: &str = "clipboard-history-on";
const KEEP: &str = "clipboard-history-keep";
const APPLY: &str = "clipboard-history-apply";
const NEW: &str = "clipboard-history-new";
const ADD: &str = "clipboard-history-add";
/// Each Remove button's id is this followed by the program it removes, so a
/// press removes the program its button named even if the list changed
/// between the press and the answer.
const REMOVE: &str = "clipboard-history-remove:";
const FORGET_ALL: &str = "clipboard-history-forget-all";
const REFRESH: &str = "clipboard-history-refresh";
/// Saves everything typed but not applied yet, as the window closes: the
/// number and the program each have a button of their own.
const SAVE_TYPED: &str = "clipboard-history-save-typed";

pub struct ClipboardHistory {
    relay: Relay,
    preferences: Option<Preferences>,
    /// Buffered until applied so intermediate keystrokes (e.g. "1" on the way to "100") do not
    /// truncate kept history. Nothing while the field holds no number.
    draft_keep: Option<i64>,
    adding: String,
    failures: Failures,
}

impl Default for ClipboardHistory {
    fn default() -> Self {
        Self::with_relay(Box::new(relay))
    }
}

impl ClipboardHistory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            preferences: None,
            draft_keep: None,
            adding: String::new(),
            failures: Failures::default(),
        }
    }

    fn call(&mut self, request: &Request<'_>) -> bool {
        let changes = !matches!(request, Request::Query { .. });
        match self.answer(request, changes) {
            Ok(preferences) => {
                self.preferences = Some(preferences);
                // Every answer states the whole of what is kept now.
                self.failures.read(Ok(()));
                true
            }
            Err(failure) if changes => {
                self.failures.refuse(failure);
                false
            }
            Err(failure) => {
                self.preferences = None;
                self.failures.read(Err(failure));
                false
            }
        }
    }

    fn answer(&mut self, request: &Request<'_>, changes: bool) -> Result<Preferences, Failure> {
        let body = serde_json::to_vec(request).expect("serialize a clipboard history request");
        let answer = (self.relay)(&body).map_err(|failure| match failure {
            NoAnswer::StillWorking(reason) if changes => {
                eprintln!("settings: clipboard history change unconfirmed: {reason}");
                Failure::owned(
                    "SeedDesk did not confirm this change in time. Press Refresh to see what is in use.",
                    &[],
                )
            }
            NoAnswer::StillWorking(reason) | NoAnswer::Unreachable(reason) => {
                eprintln!("settings: clipboard history request failed: {reason}");
                Failure::owned(
                    "SeedDesk could not be reached to change the clipboard history. Press Refresh to try again.",
                    &[],
                )
            }
        })?;
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::ClipboardHistory {
                version: SERVICE_VERSION,
                remember,
                keep,
                maximum,
                never_remember,
                always_excluded,
                kept,
            }) => Ok(Preferences {
                remember,
                keep,
                maximum: maximum.max(1),
                never_remember,
                always_excluded,
                kept,
            }),
            Ok(Reply::Unavailable {
                version: SERVICE_VERSION,
                reason,
            }) => Err(Failure::External(reason)),
            Ok(Reply::ClipboardHistory { version, .. } | Reply::Unavailable { version, .. }) => {
                eprintln!("settings: clipboard history service answered at version {version}");
                Err(Self::unknown())
            }
            Err(error) => {
                eprintln!("settings: cannot read clipboard history answer: {error}");
                Err(Self::unknown())
            }
        }
    }

    fn unknown() -> Failure {
        Failure::owned(
            "This desktop does not offer a clipboard history yet. Restart SeedDesk to use one.",
            &[],
        )
    }

    fn set(&mut self, change: impl FnOnce(&mut Preferences)) -> bool {
        let Some(mut wanted) = self.preferences.clone() else {
            return false;
        };
        change(&mut wanted);
        self.call(&Request::Set {
            service: SERVICE,
            version: SERVICE_VERSION,
            remember: wanted.remember,
            keep: wanted.keep,
            never_remember: &wanted.never_remember,
        })
    }

    fn shown_keep(&self, preferences: &Preferences) -> i64 {
        self.draft_keep.unwrap_or(i64::from(preferences.keep))
    }

    /// Clamps the kept copy count to what the desktop accepts.
    /// The shared number field clamps typed input itself, so this enforces the same bounds for
    /// values arriving any other way.
    fn described_keep(&self, preferences: &Preferences, fields: &BTreeMap<String, String>) -> u32 {
        let value = fields
            .get(KEEP)
            .and_then(|text| text.trim().parse::<i64>().ok())
            .unwrap_or_else(|| self.shown_keep(preferences));
        u32::try_from(value.clamp(1, i64::from(preferences.maximum)))
            .expect("a value held between two u32 limits")
    }

    /// The number typed, where it is not the one in force.
    fn drafted_keep(&self) -> Option<i64> {
        self.draft_keep.filter(|draft| {
            self.preferences
                .as_ref()
                .is_none_or(|preferences| *draft != i64::from(preferences.keep))
        })
    }

    fn apply_keep(&mut self, preferences: &Preferences, fields: &BTreeMap<String, String>) {
        let keep = self.described_keep(preferences, fields);
        if self.set(|wanted| wanted.keep = keep) {
            self.draft_keep = None;
        }
    }

    fn add_typed(&mut self, fields: &BTreeMap<String, String>) {
        let typed = fields
            .get(NEW)
            .cloned()
            .unwrap_or_else(|| self.adding.clone());
        self.add(&typed);
    }

    fn add(&mut self, typed: &str) {
        let program = typed.trim().to_owned();
        if program.is_empty() {
            return;
        }
        let Some(preferences) = &self.preferences else {
            return;
        };
        let held = |name: &String| name.eq_ignore_ascii_case(&program);
        if preferences.never_remember.iter().any(held) {
            self.failures.refuse(Failure::owned(
                "clipboard-history-already-added",
                &[("program", &program)],
            ));
            return;
        }
        if preferences.always_excluded.iter().any(held) {
            self.failures.refuse(Failure::owned(
                "clipboard-history-already-excluded",
                &[("program", &program)],
            ));
            return;
        }
        if self.set(|wanted| wanted.never_remember.push(program)) {
            self.adding.clear();
        }
    }
}

impl Model for ClipboardHistory {
    fn view(&self) -> View {
        let mut rows = vec![
            Row::heading("clipboard-history-heading", t("Clipboard history")),
            Row::text(
                "clipboard-history-scope",
                t("Press Super+V to see what you copied in the Start menu and put an earlier copy back on the clipboard. Copies are kept on this computer, in your account."),
            ),
            Row::text(
                "clipboard-history-never",
                t("Never kept: passwords a password manager marks as secret, text copied from a password field, and anything copied while the screen is locked."),
            ),
        ];
        let loaded = self.preferences.is_some();
        let preferences = self.preferences.clone().unwrap_or(Preferences {
            remember: false,
            keep: 1,
            maximum: 1,
            never_remember: Vec::new(),
            always_excluded: Vec::new(),
            kept: 0,
        });
        rows.push(Row::check(
            ON,
            t("Remember what I copy"),
            loaded && preferences.remember,
            loaded,
        ));
        let under = rows.len();
        rows.push(Row::text(
            "clipboard-history-off-explained",
            t("Remembering is on unless you turn it off. Kept copies stay after you sign out, and turning remembering off keeps them too; Forget all kept copies removes them."),
        ));
        // Reserved while remembering is off rather than removed, so turning
        // it back on moves nothing under the pointer.
        let mut keep = Row::number(
            KEEP,
            t("Copies to keep"),
            self.shown_keep(&preferences),
            (1, i64::from(preferences.maximum)),
            "",
        );
        keep.enabled = loaded && preferences.remember;
        rows.push(keep);
        rows.push(Row::button(
            APPLY,
            t("Keep this many"),
            loaded && preferences.remember && self.drafted_keep().is_some(),
        ));
        rows.push(Row::text(
            "clipboard-history-keep-explained",
            t("Keeping fewer forgets the oldest copies beyond the new number."),
        ));
        rows.push(Row::text(
            "clipboard-history-room",
            t("Kept copies take up at most a hundredth of the disk, and the oldest are forgotten to stay within it. Nothing is kept while the disk is nearly full. Very large copies are kept only while they are on the clipboard."),
        ));
        for row in &mut rows[under..] {
            row.indent = 1;
        }

        rows.push(Row::heading(
            "clipboard-history-excluded-heading",
            t("Never remember copies from"),
        ));
        rows.push(Row::text(
            "clipboard-history-excluded-explained",
            t("Name a program the way it names its windows, for example org.keepassxc.KeePassXC. In the history, Shift+Delete on a copy forgets it and adds its program here."),
        ));
        if loaded && preferences.never_remember.is_empty() {
            rows.push(Row::text(
                "clipboard-history-excluded-none",
                t("You have not added any programs."),
            ));
        }
        for program in &preferences.never_remember {
            rows.push(Row::button(
                format!("{REMOVE}{program}"),
                message("clipboard-history-remove", &[("program", program)]),
                loaded,
            ));
        }
        let mut field = Row::field(NEW, t("Program to leave out"), &self.adding);
        field.enabled = loaded;
        rows.push(field);
        rows.push(Row::button(
            ADD,
            t("Leave this program out"),
            loaded && !self.adding.trim().is_empty(),
        ));
        if !preferences.always_excluded.is_empty() {
            rows.push(Row::text(
                "clipboard-history-always",
                message(
                    "clipboard-history-always-excluded",
                    &[("programs", &preferences.always_excluded.join(", "))],
                ),
            ));
        }

        rows.push(Row::heading(
            "clipboard-history-kept-heading",
            t("Kept copies"),
        ));
        if loaded {
            rows.push(Row::text(
                "clipboard-history-kept",
                plural(
                    "clipboard-history-kept-count",
                    u64::from(preferences.kept),
                    &[("count", &preferences.kept.to_string())],
                ),
            ));
        }
        rows.push(Row::button(
            FORGET_ALL,
            t("Forget all kept copies"),
            loaded && preferences.kept > 0,
        ));
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        View {
            title: t("Clipboard").into(),
            rows,
            notice: self.failures.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        self.failures.acted();
        match action {
            Action::Edit { id, value } => match id.as_str() {
                // Text that says no number drafts none, rather than leaving
                // the number typed before it to be applied.
                KEEP => self.draft_keep = value.trim().parse().ok(),
                NEW => self.adding = value,
                _ => {}
            },
            Action::Activate { id, fields } => {
                if id == REFRESH {
                    self.refresh();
                    return;
                }
                let Some(preferences) = self.preferences.clone() else {
                    return;
                };
                match id.as_str() {
                    ON => {
                        let on = !preferences.remember;
                        self.set(|wanted| wanted.remember = on);
                    }
                    APPLY => self.apply_keep(&preferences, &fields),
                    ADD => self.add_typed(&fields),
                    SAVE_TYPED => {
                        if self.drafted_keep().is_some() {
                            self.apply_keep(&preferences, &fields);
                        }
                        self.add_typed(&fields);
                    }
                    FORGET_ALL => {
                        self.call(&Request::ForgetAll {
                            service: SERVICE,
                            version: SERVICE_VERSION,
                        });
                    }
                    removing => {
                        if let Some(program) = removing.strip_prefix(REMOVE) {
                            let program = program.to_owned();
                            self.set(|wanted| {
                                wanted.never_remember.retain(|held| *held != program)
                            });
                        }
                    }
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
    fn refresh_within(&self) -> Option<Duration> {
        None
    }

    fn unsaved(&self) -> Option<UnsavedForm> {
        (self.drafted_keep().is_some() || !self.adding.trim().is_empty()).then(|| UnsavedForm {
            what: t("the clipboard settings").into(),
            save: SAVE_TYPED.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_control_ui::RowKind;
    use seeddesk_settings_ui::test_support::{
        form_helpers::{self, edit, press_with as press},
        relay,
    };
    use std::sync::{Arc, Mutex};

    fn desktop() -> (ClipboardHistory, Arc<Mutex<Vec<String>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let mut kept = serde_json::json!({
            "result": "clipboard_history",
            "version": 1,
            "remember": true,
            "keep": 100,
            "maximum": 1000,
            "never_remember": [],
            "always_excluded": ["org.keepassxc.KeePassXC", "Bitwarden"],
            "kept": 7,
        });
        let page = ClipboardHistory::with_relay(Box::new(move |body| {
            seen.lock()
                .unwrap()
                .push(String::from_utf8(body.to_vec()).unwrap());
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            match request["operation"].as_str().unwrap() {
                "set" => {
                    for key in ["remember", "keep", "never_remember"] {
                        kept[key] = request[key].clone();
                    }
                }
                "forget_all" => kept["kept"] = 0.into(),
                _ => {}
            }
            Ok(serde_json::to_vec(&kept).unwrap())
        }));
        (page, sent)
    }

    fn answering(answer: &'static [u8]) -> ClipboardHistory {
        ClipboardHistory::with_relay(relay::static_reply(answer))
    }

    #[track_caller]
    fn row(page: &ClipboardHistory, id: &str) -> Row {
        form_helpers::require_row(&page.view(), id).clone()
    }

    #[test]
    fn the_requests_and_answers_are_the_ones_the_desktop_speaks() {
        let (mut page, sent) = desktop();
        page.refresh();
        press(&mut page, ON, &[]);
        press(&mut page, ON, &[]);
        press(&mut page, FORGET_ALL, &[]);
        assert_eq!(
            *sent.lock().unwrap(),
            [
                r#"{"operation":"query","service":"clipboard_history","version":1}"#,
                r#"{"operation":"set","service":"clipboard_history","version":1,"remember":false,"keep":100,"never_remember":[]}"#,
                r#"{"operation":"set","service":"clipboard_history","version":1,"remember":true,"keep":100,"never_remember":[]}"#,
                r#"{"operation":"forget_all","service":"clipboard_history","version":1}"#,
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
        assert_eq!(
            row(&page, "clipboard-history-kept").label,
            "0 copies are kept."
        );
        assert!(!row(&page, FORGET_ALL).enabled, "nothing is left to forget");
    }

    #[test]
    fn a_typed_number_waits_for_its_button_and_is_held_to_the_desktops_limits() {
        let (mut page, sent) = desktop();
        page.refresh();
        assert!(!row(&page, APPLY).enabled);
        for typed in ["5", "50", "5000"] {
            edit(&mut page, KEEP, typed);
        }
        assert_eq!(
            sent.lock().unwrap().len(),
            1,
            "only the opening query was sent"
        );
        assert!(row(&page, APPLY).enabled);
        press(&mut page, APPLY, &[(KEEP, "5000")]);
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"set","service":"clipboard_history","version":1,"remember":true,"keep":1000,"never_remember":[]}"#
        );
        assert!(!row(&page, APPLY).enabled, "nothing is left to apply");
        let RowKind::Number(keep) = row(&page, KEEP).kind else {
            panic!("the count is a number row");
        };
        assert_eq!((keep.value, keep.low, keep.high), (1000, 1, 1000));
        press(&mut page, APPLY, &[(KEEP, "0")]);
        assert!(sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .contains(r#""keep":1,"#));
    }

    #[test]
    fn remembering_off_keeps_the_count_in_place_but_inactive() {
        let (mut page, _) = desktop();
        page.refresh();
        press(&mut page, ON, &[]);
        assert_eq!(row(&page, ON).kind, RowKind::Check(false));
        assert!(!row(&page, KEEP).enabled);
        assert_eq!(row(&page, ON).indent, 0);
        assert_eq!(row(&page, KEEP).indent, 1);
        assert_eq!(row(&page, APPLY).indent, 1);
        assert!(!row(&page, APPLY).enabled);
        let explained = row(&page, "clipboard-history-off-explained").label;
        assert!(
            explained.contains("on unless you turn it off"),
            "{explained}"
        );
        assert!(
            explained.contains("turning remembering off keeps them"),
            "{explained}"
        );
        assert!(
            explained.contains("Forget all kept copies removes them"),
            "{explained}"
        );
    }

    #[test]
    fn programs_are_added_and_removed_by_name() {
        let (mut page, sent) = desktop();
        page.refresh();
        assert_eq!(
            row(&page, "clipboard-history-excluded-none").label,
            "You have not added any programs."
        );
        assert!(!row(&page, ADD).enabled, "nothing typed, nothing to add");
        edit(&mut page, NEW, "  org.example.Vault ");
        assert!(row(&page, ADD).enabled);
        press(&mut page, ADD, &[(NEW, "  org.example.Vault ")]);
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"set","service":"clipboard_history","version":1,"remember":true,"keep":100,"never_remember":["org.example.Vault"]}"#
        );
        assert_eq!(
            row(&page, NEW).kind,
            RowKind::Field(String::new()),
            "the field empties once the program is added"
        );
        let remove = format!("{REMOVE}org.example.Vault");
        assert_eq!(row(&page, &remove).label, "Remove org.example.Vault");

        let before = sent.lock().unwrap().len();
        press(&mut page, ADD, &[(NEW, "ORG.EXAMPLE.VAULT")]);
        press(&mut page, ADD, &[(NEW, "bitwarden")]);
        assert_eq!(
            sent.lock().unwrap().len(),
            before,
            "nothing new was asked for"
        );
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("always left out")));

        press(&mut page, &remove, &[]);
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"set","service":"clipboard_history","version":1,"remember":true,"keep":100,"never_remember":[]}"#
        );
        assert!(page.view().notice.is_none());
        assert!(row(&page, "clipboard-history-always")
            .label
            .contains("org.keepassxc.KeePassXC, Bitwarden"));
    }

    #[test]
    fn a_refusal_is_shown_in_the_desktops_words_and_an_older_desktop_is_named() {
        let mut page =
            answering(br#"{"result":"unavailable","version":1,"reason":"History unavailable"}"#);
        page.refresh();
        assert_eq!(page.view().notice.as_deref(), Some("History unavailable"));
        assert!(!row(&page, ON).enabled);
        assert!(row(&page, REFRESH).enabled);

        let mut page = answering(br#"{"error":"unknown service"}"#);
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("Restart SeedDesk")));

        let mut page = answering(
            br#"{"result":"clipboard_history","version":2,"remember":true,"keep":1,"maximum":9,"never_remember":[],"always_excluded":[],"kept":0}"#,
        );
        page.refresh();
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("Restart SeedDesk")));
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_offers_nothing_to_change() {
        let mut page = ClipboardHistory::new();
        page.refresh();
        let view = page.view();
        assert!(view
            .notice
            .is_some_and(|notice| notice.contains("could not be reached")));
        assert!(!row(&page, ON).enabled);
        assert!(!row(&page, FORGET_ALL).enabled);
        assert!(row(&page, REFRESH).enabled);
    }

    #[test]
    fn an_unconfirmed_change_keeps_what_was_shown_and_says_to_refresh() {
        let mut page = ClipboardHistory::with_relay(relay::first_then_still_working(
            br#"{"result":"clipboard_history","version":1,"remember":true,"keep":100,"maximum":1000,"never_remember":[],"always_excluded":[],"kept":3}"#,
            "slow",
        ));
        page.refresh();
        press(&mut page, ON, &[]);
        assert_eq!(row(&page, ON).kind, RowKind::Check(true));
        assert!(page
            .view()
            .notice
            .is_some_and(|notice| notice.contains("did not confirm")));
    }

    #[test]
    fn a_number_cleared_again_leaves_nothing_to_apply() {
        let (mut page, sent) = desktop();
        page.refresh();
        assert_eq!(page.refresh_within(), None);
        assert!(page.unsaved().is_none());
        edit(&mut page, KEEP, "5");
        assert!(page.unsaved().is_some());
        edit(&mut page, KEEP, "");
        assert!(!row(&page, APPLY).enabled);
        assert!(page.unsaved().is_none());
        press(&mut page, APPLY, &[(KEEP, "")]);
        assert!(
            sent.lock()
                .unwrap()
                .last()
                .unwrap()
                .contains(r#""keep":100,"#),
            "never the number typed before"
        );
        edit(&mut page, KEEP, "100");
        assert!(page.unsaved().is_none(), "that many are kept already");
    }

    #[test]
    fn closing_saves_the_typed_number_and_program_together() {
        let (mut page, sent) = desktop();
        page.refresh();
        edit(&mut page, KEEP, "50");
        edit(&mut page, NEW, "org.example.Vault");
        let unsaved = page.unsaved().expect("both are only typed");
        let fields = [(KEEP, "50"), (NEW, "org.example.Vault")];
        press(&mut page, &unsaved.save, &fields);
        assert_eq!(
            sent.lock().unwrap().last().unwrap(),
            r#"{"operation":"set","service":"clipboard_history","version":1,"remember":true,"keep":50,"never_remember":["org.example.Vault"]}"#
        );
        assert!(page.unsaved().is_none());

        let count = sent.lock().unwrap().len();
        edit(&mut page, NEW, "Bitwarden");
        let unsaved = page.unsaved().expect("a program is typed");
        press(
            &mut page,
            &unsaved.save,
            &[(KEEP, "50"), (NEW, "Bitwarden")],
        );
        assert_eq!(sent.lock().unwrap().len(), count);
        assert!(page.unsaved().is_some(), "a refused name is still there");
        assert!(page.view().notice.is_some(), "and why is said");
    }

    #[test]
    fn a_refused_program_is_explained_until_the_person_acts_again() {
        let (mut page, _) = desktop();
        page.refresh();
        press(&mut page, ADD, &[(NEW, "bitwarden")]);
        let said = page.view().notice.expect("the refusal");
        page.refresh();
        assert_eq!(
            page.view().notice,
            Some(said),
            "a reading takes nothing away"
        );
        edit(&mut page, NEW, "bitwarde");
        assert!(page.view().notice.is_none());
        press(&mut page, ADD, &[(NEW, "bitwarden")]);
        assert!(page.view().notice.is_some());
        press(&mut page, REFRESH, &[]);
        assert!(page.view().notice.is_none());
    }
}
