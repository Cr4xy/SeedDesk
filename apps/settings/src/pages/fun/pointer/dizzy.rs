//! The Dizzy section of the Fun page's Pointer group: whether a hard shake
//! makes the pointer dizzy ([`PointerDizzy`]). It takes effect when it is
//! pressed.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{Change, Section};
use seeddesk_control_ui::Row;
use seeddesk_ui::appearance::Preferences;

const ENABLED: &str = "dizzy";

pub(super) struct Dizzy;

impl Section for Dizzy {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let on = saved.is_some_and(|saved| saved.pointer_dizzy.enabled);
        vec![
            Row::heading("dizzy-heading", t("Dizzy")),
            Row::text(
                "dizzy-about",
                t("Shake the mouse hard and the pointer grows so you can find it. With this on, it gets dizzy too: as it shrinks back, little stars circle its tip for a moment."),
            ),
            Row::check(ENABLED, t("Let the pointer get dizzy"), on, saved.is_some()),
        ]
    }

    fn press(
        &mut self,
        id: &str,
        _fields: &BTreeMap<String, String>,
        saved: &Preferences,
    ) -> Option<Change> {
        (id == ENABLED).then(|| {
            let on = !saved.pointer_dizzy.enabled;
            Box::new(move |preferences: &mut Preferences| {
                preferences.pointer_dizzy.enabled = on;
            }) as Change
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::pages::fun::model::test_desktop::*;
    use seeddesk_control_ui::{Model, RowKind};
    use seeddesk_settings_ui::test_support::form_helpers::{press, require_row};

    #[test]
    fn the_switch_shows_and_saves_whether_the_pointer_gets_dizzy() {
        let (desktop, mut settings) = loaded();
        let view = settings.view();
        let ids: Vec<_> = view
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .skip_while(|id| *id != "dizzy-heading")
            .take_while(|id| id.starts_with("dizzy"))
            .collect();
        assert_eq!(ids, ["dizzy-heading", "dizzy-about", "dizzy"]);
        assert_eq!(require_row(&view, "dizzy").kind, RowKind::Check(false));
        press(&mut settings, "dizzy");
        assert!(saved(&desktop).pointer_dizzy.enabled);
        assert_eq!(
            require_row(&settings.view(), "dizzy").kind,
            RowKind::Check(true)
        );
        press(&mut settings, "dizzy");
        assert!(!saved(&desktop).pointer_dizzy.enabled);
    }
}
