//! The Typing sparks section of the Fun page's Keyboard group: whether each
//! key typed into a field throws sparks from the text cursor, and whether a
//! streak of typing is counted beside it ([`TypingSparks`]).
//!
//! Each switch takes effect when it is pressed.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{under_switch, Change, Section};
use seeddesk_control_ui::Row;
use seeddesk_ui::appearance::{Preferences, TypingSparks};

const ENABLED: &str = "typing-sparks";
const COMBO: &str = "typing-sparks-combo";

fn sparks_change(change: impl FnOnce(&mut TypingSparks) + 'static) -> Change {
    Box::new(move |preferences: &mut Preferences| change(&mut preferences.typing_sparks))
}

/// The Typing sparks section. It holds nothing of its own: both switches
/// save at once.
pub(super) struct Sparks;

impl Section for Sparks {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let loaded = saved.is_some();
        let sparks = saved.map_or(TypingSparks::STANDARD, |saved| saved.typing_sparks);
        let rows = vec![
            Row::heading("typing-sparks-heading", t("Typing sparks")),
            Row::text(
                "typing-sparks-about",
                t("Every key that moves the text cursor as you type throws a few sparks from it. The faster you type, the more sparks fly, and the hotter they glow."),
            ),
            Row::check(ENABLED, t("Throw sparks while typing"), sparks.enabled, loaded),
            Row::check(
                COMBO,
                t("Count typing streaks"),
                sparks.combo,
                loaded && sparks.enabled,
            ),
            Row::text(
                "typing-sparks-combo-explained",
                t("A counter beside the text cursor counts the keys of a streak and fades away when you pause."),
            )
            .indented(),
        ];
        under_switch(rows, ENABLED)
    }

    fn press(
        &mut self,
        id: &str,
        _fields: &BTreeMap<String, String>,
        saved: &Preferences,
    ) -> Option<Change> {
        let saved = saved.typing_sparks;
        match id {
            ENABLED => {
                let on = !saved.enabled;
                Some(sparks_change(move |sparks| sparks.enabled = on))
            }
            COMBO if saved.enabled => {
                let on = !saved.combo;
                Some(sparks_change(move |sparks| sparks.combo = on))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::fun::model::test_desktop::*;
    use crate::pages::fun::model::Settings;
    use seeddesk_control_ui::Model;
    use seeddesk_control_ui::RowKind;
    use seeddesk_settings_ui::test_support::form_helpers::{self, press};

    #[track_caller]
    fn row(settings: &Settings, id: &str) -> Row {
        form_helpers::require_row(&settings.view(), id).clone()
    }

    #[test]
    fn the_section_shows_both_switches_off_and_the_counter_waits_for_the_sparks() {
        let (_, settings) = loaded();
        let ids: Vec<_> = settings
            .view()
            .rows
            .iter()
            .map(|row| row.id.clone())
            .skip_while(|id| id != "typing-sparks-heading")
            .take_while(|id| id.starts_with("typing-sparks"))
            .collect();
        assert_eq!(
            ids,
            [
                "typing-sparks-heading",
                "typing-sparks-about",
                "typing-sparks",
                "typing-sparks-combo",
                "typing-sparks-combo-explained",
            ]
        );
        assert_eq!(row(&settings, ENABLED).kind, RowKind::Check(false));
        assert!(row(&settings, ENABLED).enabled);
        assert_eq!(row(&settings, COMBO).kind, RowKind::Check(false));
        assert!(!row(&settings, COMBO).enabled, "no counter without sparks");
    }

    #[test]
    fn the_switches_turn_the_sparks_and_the_counter_on_and_off() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, COMBO);
        assert!(
            desktop.lock().unwrap().applied.is_empty(),
            "the counter is not saved on its own"
        );
        press(&mut settings, ENABLED);
        assert!(saved(&desktop).typing_sparks.enabled);
        assert!(row(&settings, COMBO).enabled);
        press(&mut settings, COMBO);
        assert_eq!(
            saved(&desktop).typing_sparks,
            TypingSparks {
                enabled: true,
                combo: true
            }
        );
        assert_eq!(row(&settings, COMBO).kind, RowKind::Check(true));
        press(&mut settings, ENABLED);
        assert!(!saved(&desktop).typing_sparks.enabled);
        assert!(
            saved(&desktop).typing_sparks.combo,
            "the counter's choice is kept"
        );
        assert!(!row(&settings, COMBO).enabled);
        assert_eq!(desktop.lock().unwrap().applied.len(), 3);
    }
}
