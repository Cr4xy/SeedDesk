//! Saves Fun appearance preferences via optimistic revision checks on [`saved_appearance`] (read
//! newest, apply section delta, save over exact read revision). Shows [`groups`] in order as group
//! headings over one-level-deeper [`Section`] effect headings.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::localization::{text as t, Failures};
use crate::pages::saved_appearance::{self, Relay};
use seeddesk_control_ui::{Action, Model, Row, View};
use seeddesk_ui::appearance::{Preferences, Snapshot};

const REFRESH: &str = "refresh";

pub(super) type Change = Box<dyn FnOnce(&mut Preferences)>;

pub(super) enum Edited {
    /// Nothing yet: the row shows what was typed until it settles into a
    /// number the section saves.
    Drafted,
    /// The change to save at once, as a press would save it; the section is
    /// told it was saved through [`Section::saved`] with the row's id.
    Save(Change),
}

pub(super) fn under_switch(mut rows: Vec<Row>, switch: &str) -> Vec<Row> {
    if let Some(at) = rows.iter().position(|row| row.id == switch) {
        for row in &mut rows[at + 1..] {
            row.indent = row.indent.saturating_add(1);
        }
    }
    rows
}

pub(super) trait Section: Send {
    /// The rows it shows, heading first, while the saved choices are
    /// `saved`; `None` until they have been read, when its controls must be
    /// off so that an assumed default is never written.
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row>;

    /// The person typed or stepped `value` into the row `id`: what that asks
    /// for, or `None` when the row is not this section's.
    fn edit(&mut self, _id: &str, _value: &str) -> Option<Edited> {
        None
    }

    /// The person pressed the row `id`, with the form's settled `fields`:
    /// the change to save on top of the newest saved choices, or `None` when
    /// the row is not this section's or the press changes nothing.
    fn press(
        &mut self,
        id: &str,
        fields: &BTreeMap<String, String>,
        saved: &Preferences,
    ) -> Option<Change>;

    fn saved(&mut self, _id: &str) {}
}

pub(super) struct Group {
    pub id: &'static str,
    /// The heading's words, untranslated.
    pub title: &'static str,
    pub sections: Vec<Box<dyn Section>>,
    /// What holds for every effect of the group, said once after them: its
    /// row's id and its words, untranslated.
    pub closing: Option<(&'static str, &'static str)>,
}

fn groups() -> Vec<Group> {
    vec![
        super::pointer::group(),
        super::windows::group(),
        super::keyboard::group(),
    ]
}

pub struct Settings {
    pub(super) relay: Relay,
    pub(super) appearance: Option<Snapshot>,
    groups: Vec<Group>,
    pub(super) failures: Failures,
}

impl Settings {
    pub fn new() -> Self {
        Self {
            relay: saved_appearance::desktop(),
            appearance: None,
            groups: groups(),
            failures: Failures::default(),
        }
    }

    fn change(&mut self, change: Change) -> bool {
        match saved_appearance::change(&mut self.relay, &mut self.appearance, change) {
            Ok(()) => self.appearance.is_some(),
            Err(reason) => {
                self.failures.refuse(reason);
                false
            }
        }
    }

    fn edit(&mut self, id: &str, value: &str) {
        let mut groups = std::mem::take(&mut self.groups);
        let edited = groups
            .iter_mut()
            .flat_map(|group| group.sections.iter_mut())
            .find_map(|section| Some((section.edit(id, value)?, section)));
        // Disabled, unread controls never turn an assumed default into a
        // write; the form keeps such rows off until the choices are read.
        if edited.is_some() {
            self.failures.acted();
        }
        if let Some((Edited::Save(change), section)) = edited {
            if self.appearance.is_some() && self.change(change) {
                section.saved(id);
            }
        }
        self.groups = groups;
    }
}

impl Model for Settings {
    fn view(&self) -> View {
        let saved = self.appearance.as_ref().map(|saved| &saved.preferences);
        let mut rows = vec![Row::text(
            "fun-about",
            t("Playful extras, just for fun. Each one is off until you turn it on, and they can all be combined."),
        )];
        for group in &self.groups {
            rows.push(Row::group_heading(group.id, t(group.title)));
            for section in &group.sections {
                rows.extend(section.rows(saved));
            }
            if let Some((id, words)) = group.closing {
                rows.push(Row::text(id, t(words)));
            }
        }
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        View {
            title: t("Fun").into(),
            rows,
            notice: self.failures.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        let (id, fields) = match action {
            Action::Edit { id, value } => {
                self.edit(&id, &value);
                return;
            }
            Action::Activate { id, fields } => (id, fields),
        };
        self.failures.acted();
        if id == REFRESH {
            self.refresh();
            return;
        }
        // Disabled, unread controls never turn an assumed default into a write.
        let Some(saved) = self
            .appearance
            .as_ref()
            .map(|saved| saved.preferences.clone())
        else {
            return;
        };
        let mut groups = std::mem::take(&mut self.groups);
        if let Some((section, change)) = groups
            .iter_mut()
            .flat_map(|group| group.sections.iter_mut())
            .find_map(|section| {
                let change = section.press(&id, &fields, &saved)?;
                Some((section, change))
            })
        {
            if self.change(change) {
                section.saved(&id);
            }
        }
        self.groups = groups;
    }

    fn refresh(&mut self) {
        let read = saved_appearance::read(&mut self.relay, &mut self.appearance);
        self.failures.read(read);
    }

    /// Read as the page opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
pub(super) mod test_desktop {
    use super::*;
    use seeddesk_ui::appearance::service::{Operation, Reply, Request};
    use std::sync::{Arc, Mutex};

    /// A saved snapshot, the revisions each save named, and a refusal of a
    /// save over any other revision than the one saved now.
    #[derive(Default)]
    pub struct Desktop {
        pub saved: Snapshot,
        pub applied: Vec<u64>,
    }

    pub fn settings_on(desktop: Arc<Mutex<Desktop>>) -> Settings {
        let mut settings = Settings::new();
        settings.relay = Box::new(move |body| {
            let mut desktop = desktop.lock().unwrap();
            let request: Request = serde_json::from_slice(body).unwrap();
            let reply = match request.operation {
                Operation::Query => Reply::Current {
                    snapshot: desktop.saved.clone(),
                    outputs: Vec::new(),
                    warnings: Vec::new(),
                },
                Operation::Apply {
                    expected,
                    preferences,
                } if expected == desktop.saved.revision => {
                    desktop.applied.push(expected);
                    desktop.saved.revision += 1;
                    desktop.saved.preferences = preferences;
                    Reply::Pending { job: 1 }
                }
                Operation::Apply { .. } => Reply::Unavailable {
                    reason: "changed elsewhere".into(),
                },
                Operation::Poll { .. } => Reply::Saved {
                    snapshot: desktop.saved.clone(),
                },
                Operation::Import { .. } => unreachable!("the page imports nothing"),
            };
            Ok(serde_json::to_vec(&reply).unwrap())
        });
        settings
    }

    pub fn loaded() -> (Arc<Mutex<Desktop>>, Settings) {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        settings.refresh();
        (desktop, settings)
    }

    pub fn saved(desktop: &Arc<Mutex<Desktop>>) -> Preferences {
        desktop.lock().unwrap().saved.preferences.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::test_desktop::*;
    use super::*;
    use seeddesk_settings_ui::test_support::form_helpers::{edit, press, press_with};
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_page_opens_with_its_words_then_every_group_then_refresh() {
        let (_, settings) = loaded();
        let view = settings.view();
        assert_eq!(view.title, "Fun");
        assert_eq!(view.notice, None);
        let ids: Vec<_> = view.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids[..3], ["fun-about", "pointer-heading", "swing-heading"]);
        assert_eq!(
            ids[ids.len() - 2..],
            ["keyboard-coverage", "refresh"],
            "the keyboard last"
        );
        assert!(
            ids.iter().position(|id| *id == "pointer-coverage")
                < ids.iter().position(|id| *id == "keyboard-heading")
        );
        assert!(
            ids.iter().position(|id| *id == "pointer-coverage")
                < ids.iter().position(|id| *id == "windows-heading")
                && ids.iter().position(|id| *id == "windows-coverage")
                    < ids.iter().position(|id| *id == "keyboard-heading"),
            "the windows between the pointer and the keyboard"
        );
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "every row has an id of its own");
    }

    #[test]
    fn each_group_is_a_group_heading_over_its_effects_headings() {
        use seeddesk_control_ui::RowKind;
        let (_, settings) = loaded();
        let view = settings.view();
        let kind = |id: &str| {
            view.rows
                .iter()
                .find(|row| row.id == id)
                .unwrap_or_else(|| panic!("no row {id}"))
                .kind
                .clone()
        };
        let groups: Vec<_> = view
            .rows
            .iter()
            .filter(|row| row.kind == RowKind::GroupHeading)
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(
            groups,
            ["pointer-heading", "windows-heading", "keyboard-heading"]
        );
        for effect in [
            "swing-heading",
            "sleep-heading",
            "companion-heading",
            "dizzy-heading",
            "comet-heading",
            "window-swing-heading",
            "window-throw-heading",
            "typing-sparks-heading",
        ] {
            assert_eq!(kind(effect), RowKind::Heading, "{effect}");
        }
    }

    #[test]
    fn each_effect_is_a_check_box_with_its_own_settings_standing_in_under_it() {
        use seeddesk_control_ui::RowKind;
        let (_, settings) = loaded();
        let view = settings.view();
        let switches = [
            "swing",
            "sleep",
            "companion",
            "dizzy",
            "comet",
            "window-swing",
            "window-throw",
            "typing-sparks",
        ];
        for switch in switches {
            let at = view
                .rows
                .iter()
                .position(|row| row.id == switch)
                .unwrap_or_else(|| panic!("no switch {switch}"));
            let row = &view.rows[at];
            assert!(
                matches!(row.kind, RowKind::Check(_)) && row.group.is_none(),
                "{switch} is on or off, so it is a check box"
            );
            assert_eq!(row.indent, 0);
            for under in view.rows[at + 1..]
                .iter()
                .take_while(|row| !row.kind.is_heading() || row.indent > 0)
                .take_while(|row| !row.id.ends_with("-coverage"))
            {
                assert!(under.indent >= 1, "{} stands in under {switch}", under.id);
            }
        }
        for dependent in [
            "swing-links",
            "swing-edge-bounce",
            "sleep-after",
            "companion-size-large",
            "comet-length",
            "window-swing-strength-wild",
            "window-throw-glide-far",
            "typing-sparks-combo",
        ] {
            let row = view.rows.iter().find(|row| row.id == dependent).unwrap();
            assert_eq!(row.indent, 1, "{dependent} stands one step in");
        }
        let explained = view
            .rows
            .iter()
            .find(|row| row.id == "typing-sparks-combo-explained")
            .unwrap();
        assert_eq!(explained.indent, 2, "what a streak is stands under its box");
    }

    #[test]
    fn in_the_window_each_effect_is_a_check_box_with_its_settings_standing_in() {
        let (_, settings) = loaded();
        let mut window = crate::test_support::open_page_window(
            900,
            1400,
            crate::page::PageId::Fun,
            Box::new(crate::form::FormPage::new(
                seeddesk_app_drawing::text::Text::new().unwrap(),
                "Fun",
                Box::new(settings),
                Box::new(|| {}),
            )),
            true,
        );
        let page = crate::shell::layout::page(&window.app().shell);
        let mut seen = std::collections::BTreeMap::new();
        for _ in 0..30 {
            let inventory =
                crate::shell::inspect::inventory(&mut window.app_mut().shell, 512).unwrap();
            for node in inventory["nodes"].as_array().unwrap() {
                if let (Some(id), Some(x), Some(role)) = (
                    node["control_id"].as_str(),
                    node["region"]["spans"][0]["rectangle"]["x"].as_i64(),
                    node["role"].as_str(),
                ) {
                    seen.insert(id.to_owned(), (x, role.to_owned()));
                }
            }
            window.hover(page).wheel(5, false);
        }
        let at = |id: &str| {
            seen.get(id)
                .unwrap_or_else(|| panic!("{id} was shown: {seen:?}"))
                .clone()
        };
        for (switch, governed) in [
            ("swing", "swing-edge-bounce"),
            ("sleep", "sleep-after"),
            ("companion", "companion-size-large"),
            ("comet", "comet-length"),
            ("window-swing", "window-swing-strength-wild"),
            ("window-throw", "window-throw-glide-far"),
            ("typing-sparks", "typing-sparks-combo"),
        ] {
            assert_eq!(at(switch).1, "checkbox", "{switch}");
            assert_eq!(at(switch).0, at("swing").0, "{switch} lines up");
            assert!(
                at(governed).0 > at(switch).0,
                "{governed} stands in under {switch}"
            );
        }
        // A screen reader hears the outline: each group one level above the
        // effects in it, and an effect's own parts at the effect's level.
        for group in ["pointer-heading", "windows-heading", "keyboard-heading"] {
            assert_eq!(at(group).1, "heading-2", "{group}");
        }
        for effect in [
            "swing-heading",
            "swing-feel-heading",
            "window-throw-heading",
            "typing-sparks-heading",
        ] {
            assert_eq!(at(effect).1, "heading-3", "{effect}");
        }
        assert_eq!(at("dizzy").1, "checkbox");
        assert_eq!(at("typing-sparks-combo").1, "checkbox");
        assert_eq!(at("window-swing-strength-wild").1, "radio_button");
    }

    #[test]
    fn every_control_waits_for_the_saved_choices_and_an_unread_page_writes_nothing() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        let view = settings.view();
        for row in &view.rows {
            if row.kind.control() {
                assert_eq!(row.enabled, row.id == "refresh", "{}", row.id);
            }
        }
        for row in &view.rows {
            if row.kind.control() && row.id != "refresh" {
                edit(&mut settings, &row.id, "3");
                press_with(&mut settings, &row.id, &[(row.id.as_str(), "3")]);
            }
        }
        assert!(desktop.lock().unwrap().applied.is_empty());

        let mut unreachable = Settings::new();
        unreachable.refresh();
        let view = unreachable.view();
        assert!(view.notice.is_some());
        assert!(view
            .rows
            .iter()
            .filter(|row| row.kind.control() && row.id != "refresh")
            .all(|row| !row.enabled));
    }

    #[test]
    fn a_change_builds_on_what_was_saved_elsewhere_and_names_the_revision_it_read() {
        let (desktop, mut settings) = loaded();
        // Someone else saved an appearance change after the page last looked:
        // the page builds on it rather than undoing it.
        desktop.lock().unwrap().saved.revision = 7;
        desktop.lock().unwrap().saved.preferences.high_contrast = true;
        press(&mut settings, "swing");
        press(&mut settings, "swing");
        let desktop = desktop.lock().unwrap();
        assert_eq!(
            desktop.applied,
            [7, 8],
            "each save names the revision it read"
        );
        assert!(desktop.saved.preferences.high_contrast);
        assert_eq!(settings.view().notice, None);
    }

    #[test]
    fn a_refused_save_is_said_until_the_person_acts_again() {
        let (_, mut settings) = loaded();
        assert_eq!(settings.refresh_within(), None);
        let working = std::mem::replace(
            &mut settings.relay,
            Box::new(|body| {
                let request: seeddesk_ui::appearance::service::Request =
                    serde_json::from_slice(body).unwrap();
                use seeddesk_ui::appearance::service::{Operation, Reply};
                let reply = match request.operation {
                    Operation::Query => Reply::Current {
                        snapshot: Snapshot::default(),
                        outputs: Vec::new(),
                        warnings: Vec::new(),
                    },
                    _ => Reply::Unavailable {
                        reason: "The disk is full.".into(),
                    },
                };
                Ok(serde_json::to_vec(&reply).unwrap())
            }),
        );
        let said = |settings: &Settings| settings.view().notice;
        press(&mut settings, "swing");
        assert_eq!(said(&settings).as_deref(), Some("The disk is full."));
        settings.refresh();
        assert_eq!(
            said(&settings).as_deref(),
            Some("The disk is full."),
            "the page reading itself anew takes nothing away"
        );
        press(&mut settings, REFRESH);
        assert_eq!(said(&settings), None);

        press(&mut settings, "swing");
        assert!(said(&settings).is_some());
        settings.relay = working;
        press(&mut settings, "swing");
        assert_eq!(said(&settings), None, "a save that worked answers it");
    }
}

#[cfg(test)]
#[path = "localization_tests.rs"]
mod localization_tests;
