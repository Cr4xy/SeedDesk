//! The Falling asleep section of the Fun page's Pointer group: whether the
//! pointer falls asleep when it is left alone, and after how long
//! ([`PointerSleep`]).
//!
//! Both take effect when they are chosen.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{under_switch, Change, Section};
use seeddesk_control_ui::{DropdownOption, Row};
use seeddesk_ui::appearance::{PointerSleep, Preferences};

const ENABLED: &str = "sleep";
const AFTER: &str = "sleep-after";
const AFTER_PREFIX: &str = "sleep-after-";

const CHOICES: [(u32, &str); 8] = [
    (1, "1 minute"),
    (2, "2 minutes"),
    (3, "3 minutes"),
    (5, "5 minutes"),
    (10, "10 minutes"),
    (15, "15 minutes"),
    (30, "30 minutes"),
    (60, "60 minutes"),
];

#[derive(Default)]
pub(super) struct Sleep;

fn sleep_change(change: impl FnOnce(&mut PointerSleep) + 'static) -> Change {
    Box::new(move |preferences: &mut Preferences| {
        let mut sleep = preferences.pointer_sleep.bounded();
        change(&mut sleep);
        preferences.pointer_sleep = sleep;
    })
}

impl Section for Sleep {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let loaded = saved.is_some();
        let sleep = saved.map_or(PointerSleep::STANDARD, |saved| {
            saved.pointer_sleep.bounded()
        });
        let options = CHOICES
            .iter()
            .map(|(minutes, label)| {
                DropdownOption::new(format!("{AFTER_PREFIX}{minutes}"), t(label))
            })
            .collect();
        // A time written into the profile by hand that the list does not
        // offer chooses none of its options.
        let chosen = CHOICES
            .iter()
            .position(|(minutes, _)| *minutes == sleep.after_minutes);
        let rows = vec![
            Row::heading("sleep-heading", t("Falling asleep")),
            Row::text(
                "sleep-about",
                t("Left alone for a while, the pointer slowly falls asleep and little Zzz rise from it. Moving the mouse or pressing a button wakes it at once. As it dozes off it sags until it hangs limply from its tip, and it stands up again when it wakes. It always points exactly where it did."),
            ),
            Row::check(ENABLED, t("Let the pointer fall asleep"), sleep.enabled, loaded),
            Row::dropdown(AFTER, t("Falls asleep after"), options, chosen, loaded),
        ];
        under_switch(rows, ENABLED)
    }

    fn press(
        &mut self,
        id: &str,
        _fields: &BTreeMap<String, String>,
        saved: &Preferences,
    ) -> Option<Change> {
        if id == ENABLED {
            let on = !saved.pointer_sleep.enabled;
            return Some(sleep_change(move |sleep| sleep.enabled = on));
        }
        let minutes = id.strip_prefix(AFTER_PREFIX)?.parse::<u32>().ok()?;
        CHOICES
            .iter()
            .any(|(offered, _)| *offered == minutes)
            .then(|| sleep_change(move |sleep| sleep.after_minutes = minutes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::fun::model::test_desktop::*;
    use seeddesk_control_ui::{Model, RowKind};
    use seeddesk_settings_ui::test_support::form_helpers::{dropdown, press, require_row};

    #[test]
    fn the_section_shows_the_switch_and_the_idle_times_with_the_saved_choice() {
        let (_, settings) = loaded();
        let view = settings.view();
        let ids: Vec<_> = view
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .skip_while(|id| *id != "sleep-heading")
            .take_while(|id| id.starts_with("sleep"))
            .collect();
        assert_eq!(
            ids,
            ["sleep-heading", "sleep-about", "sleep", "sleep-after"]
        );
        assert_eq!(require_row(&view, "sleep").kind, RowKind::Check(false));
        let after = dropdown(&view, "sleep-after");
        assert_eq!(after.options.len(), CHOICES.len());
        assert_eq!(after.options[after.chosen.unwrap()].label, "3 minutes");
    }

    #[test]
    fn the_switch_and_an_idle_time_are_saved_and_nothing_else_changes() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, "sleep");
        assert!(saved(&desktop).pointer_sleep.enabled);
        press(&mut settings, "sleep-after-10");
        assert_eq!(saved(&desktop).pointer_sleep.after_minutes, 10);
        let view = settings.view();
        let after = dropdown(&view, "sleep-after");
        assert_eq!(after.options[after.chosen.unwrap()].label, "10 minutes");
        press(&mut settings, "sleep-after-7");
        assert_eq!(saved(&desktop).pointer_sleep.after_minutes, 10);
        press(&mut settings, "sleep");
        assert!(!saved(&desktop).pointer_sleep.enabled);
        assert_eq!(desktop.lock().unwrap().applied.len(), 3);
        assert_eq!(saved(&desktop).pointer_swing, Default::default());
    }
}
