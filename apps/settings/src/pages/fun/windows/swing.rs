//! The Swing section of the Fun page's Windows group: whether a dragged
//! window hangs from the spot it is held by and swings, and how far
//! ([`WindowFun::swing`]). Every choice takes effect when it is pressed.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{under_switch, Change, Section};
use crate::pages::fun::windows::fun_change;
use seeddesk_control_ui::Row;
use seeddesk_ui::appearance::{Preferences, WindowFun};

const ENABLED: &str = "window-swing";
const STRENGTH_GROUP: &str = "window-swing-strength";
const STRENGTH_PREFIX: &str = "window-swing-strength-";
/// The strengths offered, each a percent of the designed swing.
const STRENGTHS: [(&str, &str, u32); 3] = [
    ("gentle", "Gentle", 50),
    ("lively", "Lively", 100),
    ("wild", "Wild", 220),
];

fn strength_id(key: &str) -> String {
    format!("{STRENGTH_PREFIX}{key}")
}

pub(super) struct Swing;

impl Section for Swing {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let saved = saved.map(|saved| saved.window_fun.bounded());
        let loaded = saved.is_some();
        let fun = saved.unwrap_or(WindowFun::STANDARD);
        let mut rows = vec![
            Row::heading("window-swing-heading", t("Hang and swing")),
            Row::text(
                "window-swing-about",
                t("A window you drag hangs from the spot you hold it by and swings: move it fast and it tilts, stop and it swings out and settles upright. Clicks and typing still find it exactly where it is; only its picture swings."),
            ),
            Row::check(ENABLED, t("Let dragged windows swing"), fun.swing, loaded),
            Row::heading("window-swing-how-far", t("How far they swing")),
        ];
        for (key, label, percent) in STRENGTHS {
            rows.push(
                Row::choice(
                    strength_id(key),
                    t(label),
                    loaded && fun.swing_strength == percent,
                    loaded,
                )
                .in_group(STRENGTH_GROUP),
            );
        }
        under_switch(rows, ENABLED)
    }

    fn press(
        &mut self,
        id: &str,
        _fields: &BTreeMap<String, String>,
        saved: &Preferences,
    ) -> Option<Change> {
        if id == ENABLED {
            let on = !saved.window_fun.swing;
            return Some(fun_change(move |fun| fun.swing = on));
        }
        let percent = STRENGTHS
            .into_iter()
            .find(|(key, _, _)| strength_id(key) == id)?
            .2;
        Some(fun_change(move |fun| fun.swing_strength = percent))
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
    fn the_section_shows_its_switch_and_strengths_with_the_saved_values() {
        let (_, settings) = loaded();
        let view = settings.view();
        let ids: Vec<_> = view
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .skip_while(|id| *id != "window-swing-heading")
            .take_while(|id| id.starts_with("window-swing"))
            .collect();
        assert_eq!(
            ids,
            [
                "window-swing-heading",
                "window-swing-about",
                "window-swing",
                "window-swing-how-far",
                "window-swing-strength-gentle",
                "window-swing-strength-lively",
                "window-swing-strength-wild",
            ]
        );
        assert_eq!(row(&settings, "window-swing").kind, RowKind::Check(false));
        assert_eq!(
            row(&settings, "window-swing-strength-lively").kind,
            RowKind::Choice(true),
            "the designed swing is Lively"
        );
        for row in view
            .rows
            .iter()
            .filter(|row| row.id.starts_with("window-swing"))
        {
            assert_eq!(
                row.group.as_deref() == Some(STRENGTH_GROUP),
                row.id.starts_with(STRENGTH_PREFIX),
                "only the strengths are one radio group: {}",
                row.id
            );
        }
    }

    #[test]
    fn the_switch_and_a_strength_save_on_top_of_the_saved_choices() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, "window-swing");
        assert!(saved(&desktop).window_fun.swing);
        assert_eq!(row(&settings, "window-swing").kind, RowKind::Check(true));
        press(&mut settings, "window-swing-strength-wild");
        let fun = saved(&desktop).window_fun;
        assert!(fun.swing, "a strength keeps the switch");
        assert_eq!(fun.swing_strength, 220);
        assert_eq!(
            fun.bounded(),
            fun,
            "every strength offered lies in the range a profile is held to"
        );
        for (key, _, _) in STRENGTHS {
            assert_eq!(
                row(&settings, &strength_id(key)).kind,
                RowKind::Choice(key == "wild"),
                "{key}"
            );
        }
        press(&mut settings, "window-swing");
        assert!(!saved(&desktop).window_fun.swing);
        assert_eq!(saved(&desktop).window_fun.swing_strength, 220);
        assert_eq!(desktop.lock().unwrap().applied.len(), 3);
        assert_eq!(settings.view().notice, None);
    }
}
