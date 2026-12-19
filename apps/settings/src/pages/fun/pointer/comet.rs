//! The Comet tail section of the Fun page's Pointer group: whether fast
//! motion leaves a comet's tail behind the pointer, how long it is, and how
//! many sparks it throws ([`PointerComet`]). Each takes effect when chosen.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{under_switch, Change, Section};
use seeddesk_control_ui::{DropdownOption, Row};
use seeddesk_ui::appearance::{CometLength, CometSparks, PointerComet, Preferences};

const ENABLED: &str = "comet";
const LENGTH: &str = "comet-length";
const LENGTH_PREFIX: &str = "comet-length-";
const SPARKS: &str = "comet-sparks";
const SPARKS_PREFIX: &str = "comet-sparks-";

fn length_label(length: CometLength) -> &'static str {
    t(match length {
        CometLength::Short => "Short",
        CometLength::Medium => "Medium",
        CometLength::Long => "Long",
    })
}

fn sparks_label(sparks: CometSparks) -> &'static str {
    t(match sparks {
        CometSparks::None => "No sparks",
        CometSparks::Few => "A few sparks",
        CometSparks::Many => "Lots of sparks",
    })
}

fn comet_change(change: impl FnOnce(&mut PointerComet) + 'static) -> Change {
    Box::new(move |preferences: &mut Preferences| change(&mut preferences.pointer_comet))
}

pub(super) struct Comet;

impl Section for Comet {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let loaded = saved.is_some();
        let comet = saved.map_or(PointerComet::STANDARD, |saved| saved.pointer_comet);
        let lengths = CometLength::ALL
            .iter()
            .map(|length| {
                DropdownOption::new(
                    format!("{LENGTH_PREFIX}{}", length.key()),
                    length_label(*length),
                )
            })
            .collect();
        let sparks = CometSparks::ALL
            .iter()
            .map(|sparks| {
                DropdownOption::new(
                    format!("{SPARKS_PREFIX}{}", sparks.key()),
                    sparks_label(*sparks),
                )
            })
            .collect();
        let rows = vec![
            Row::heading("comet-heading", t("Comet tail")),
            Row::text(
                "comet-about",
                t("Move the mouse fast and a glowing tail streams from the pointer's tip, longer and hotter the faster it goes, throwing sparks. Moving slowly or standing still leaves nothing."),
            ),
            Row::check(ENABLED, t("Let the pointer trail a comet's tail"), comet.enabled, loaded),
            Row::dropdown(
                LENGTH,
                t("Tail length"),
                lengths,
                CometLength::ALL.iter().position(|length| *length == comet.length),
                loaded,
            ),
            Row::dropdown(
                SPARKS,
                t("Sparks"),
                sparks,
                CometSparks::ALL.iter().position(|sparks| *sparks == comet.sparks),
                loaded,
            ),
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
            let on = !saved.pointer_comet.enabled;
            return Some(comet_change(move |comet| comet.enabled = on));
        }
        if let Some(key) = id.strip_prefix(LENGTH_PREFIX) {
            let length = *CometLength::ALL.iter().find(|length| length.key() == key)?;
            return Some(comet_change(move |comet| comet.length = length));
        }
        let key = id.strip_prefix(SPARKS_PREFIX)?;
        let sparks = *CometSparks::ALL.iter().find(|sparks| sparks.key() == key)?;
        Some(comet_change(move |comet| comet.sparks = sparks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::fun::model::test_desktop::*;
    use seeddesk_control_ui::{Model, RowKind};
    use seeddesk_settings_ui::test_support::form_helpers::{dropdown, press, require_row};

    #[test]
    fn the_section_shows_and_saves_the_switch_the_length_and_the_sparks() {
        let (desktop, mut settings) = loaded();
        let view = settings.view();
        let ids: Vec<_> = view
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .skip_while(|id| *id != "comet-heading")
            .take_while(|id| id.starts_with("comet"))
            .collect();
        assert_eq!(
            ids,
            [
                "comet-heading",
                "comet-about",
                "comet",
                "comet-length",
                "comet-sparks"
            ]
        );
        assert_eq!(require_row(&view, "comet").kind, RowKind::Check(false));
        let length = dropdown(&view, "comet-length");
        assert_eq!(length.options[length.chosen.unwrap()].label, "Medium");
        let sparks = dropdown(&view, "comet-sparks");
        assert_eq!(sparks.options[sparks.chosen.unwrap()].label, "A few sparks");

        press(&mut settings, "comet");
        press(&mut settings, "comet-length-long");
        press(&mut settings, "comet-sparks-none");
        press(&mut settings, "comet-sparks-plenty");
        assert_eq!(
            saved(&desktop).pointer_comet,
            PointerComet {
                enabled: true,
                length: CometLength::Long,
                sparks: CometSparks::None,
            }
        );
        assert_eq!(
            desktop.lock().unwrap().applied.len(),
            3,
            "no save for an unknown option"
        );
        let view = settings.view();
        assert_eq!(require_row(&view, "comet").kind, RowKind::Check(true));
        let length = dropdown(&view, "comet-length");
        assert_eq!(length.options[length.chosen.unwrap()].label, "Long");
    }
}
