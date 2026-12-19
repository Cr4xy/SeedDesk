//! The Throw section of the Fun page's Windows group: whether a window let
//! go of while it is moving fast flies on, and how far it glides
//! ([`WindowFun::throw`]). Every choice takes effect when it is pressed.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{under_switch, Change, Section};
use crate::pages::fun::windows::fun_change;
use seeddesk_control_ui::Row;
use seeddesk_ui::appearance::{Preferences, WindowFun};

const ENABLED: &str = "window-throw";
const GLIDE_GROUP: &str = "window-throw-glide";
const GLIDE_PREFIX: &str = "window-throw-glide-";
/// The glides offered, each a percent of the designed glide.
const GLIDES: [(&str, &str, u32); 3] = [
    ("short", "Short", 50),
    ("medium", "Medium", 100),
    ("far", "Far", 200),
];

fn glide_id(key: &str) -> String {
    format!("{GLIDE_PREFIX}{key}")
}

pub(super) struct Throw;

impl Section for Throw {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let saved = saved.map(|saved| saved.window_fun.bounded());
        let loaded = saved.is_some();
        let fun = saved.unwrap_or(WindowFun::STANDARD);
        let mut rows = vec![
            Row::heading("window-throw-heading", t("Throw")),
            Row::text(
                "window-throw-about",
                t("Let go of a window while you are still moving it fast and it flies on, bounces off the edges of the screen and rolls to a stop, then stays where it stopped. Click it while it flies to catch it. Slow drags, and windows dragged to an edge to snap there, behave as always."),
            ),
            Row::check(ENABLED, t("Let windows be thrown"), fun.throw, loaded),
            Row::heading("window-throw-how-far", t("How far they glide")),
        ];
        for (key, label, percent) in GLIDES {
            rows.push(
                Row::choice(
                    glide_id(key),
                    t(label),
                    loaded && fun.glide == percent,
                    loaded,
                )
                .in_group(GLIDE_GROUP),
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
            let on = !saved.window_fun.throw;
            return Some(fun_change(move |fun| fun.throw = on));
        }
        let percent = GLIDES
            .into_iter()
            .find(|(key, _, _)| glide_id(key) == id)?
            .2;
        Some(fun_change(move |fun| fun.glide = percent))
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
    fn the_section_shows_its_switch_and_glides_with_the_saved_values() {
        let (_, settings) = loaded();
        let view = settings.view();
        let ids: Vec<_> = view
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .skip_while(|id| *id != "window-throw-heading")
            .take_while(|id| id.starts_with("window-throw"))
            .collect();
        assert_eq!(
            ids,
            [
                "window-throw-heading",
                "window-throw-about",
                "window-throw",
                "window-throw-how-far",
                "window-throw-glide-short",
                "window-throw-glide-medium",
                "window-throw-glide-far",
            ]
        );
        assert_eq!(row(&settings, "window-throw").kind, RowKind::Check(false));
        assert_eq!(
            row(&settings, "window-throw-glide-medium").kind,
            RowKind::Choice(true),
            "the designed glide is Medium"
        );
        for row in view
            .rows
            .iter()
            .filter(|row| row.id.starts_with("window-throw"))
        {
            assert_eq!(
                row.group.as_deref() == Some(GLIDE_GROUP),
                row.id.starts_with(GLIDE_PREFIX),
                "only the glides are one radio group: {}",
                row.id
            );
        }
    }

    #[test]
    fn the_switch_and_a_glide_save_on_top_of_the_saved_choices() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, "window-swing");
        press(&mut settings, "window-throw");
        press(&mut settings, "window-throw-glide-far");
        let fun = saved(&desktop).window_fun;
        assert!(fun.throw && fun.swing, "each keeps the other");
        assert_eq!(fun.glide, 200);
        assert_eq!(fun.bounded(), fun);
        for (key, _, _) in GLIDES {
            assert_eq!(
                row(&settings, &glide_id(key)).kind,
                RowKind::Choice(key == "far"),
                "{key}"
            );
        }
        press(&mut settings, "window-throw");
        assert!(!saved(&desktop).window_fun.throw);
        assert_eq!(settings.view().notice, None);
    }
}
