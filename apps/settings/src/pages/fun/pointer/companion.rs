//! The Companion section of the Fun page's Pointer group: whether the
//! Keimling, a little seed creature, keeps the pointer company, and how
//! large it is ([`PointerCompanion`]). Each choice takes effect when it is
//! pressed.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{under_switch, Change, Section};
use seeddesk_control_ui::Row;
use seeddesk_ui::appearance::{CompanionSize, PointerCompanion, Preferences};

const ENABLED: &str = "companion";
const SIZE_GROUP: &str = "companion-size";
const SIZE_PREFIX: &str = "companion-size-";

fn size_label(size: CompanionSize) -> &'static str {
    t(match size {
        CompanionSize::Normal => "Normal size",
        CompanionSize::Large => "One and a half times as large",
    })
}

fn size_id(size: CompanionSize) -> String {
    format!("{SIZE_PREFIX}{}", size.key())
}

fn companion_change(change: impl FnOnce(&mut PointerCompanion) + 'static) -> Change {
    Box::new(move |preferences: &mut Preferences| {
        change(&mut preferences.pointer_companion);
    })
}

#[derive(Default)]
pub(super) struct Companion;

impl Section for Companion {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let loaded = saved.is_some();
        let companion = saved.map_or(PointerCompanion::STANDARD, |saved| saved.pointer_companion);
        let mut rows = vec![
            Row::heading("companion-heading", t("Companion")),
            Row::text(
                "companion-about",
                t("The Sproutling, a little seed, keeps the pointer company. It runs after the pointer, sits on it when it rests and falls asleep with it. It never gets in the way of a click and never shows in screenshots, recordings or shared screens."),
            ),
            Row::check(ENABLED, t("Show the Sproutling"), companion.enabled, loaded),
        ];
        for size in CompanionSize::ALL {
            rows.push(
                Row::choice(
                    size_id(size),
                    size_label(size),
                    companion.size == size,
                    loaded,
                )
                .in_group(SIZE_GROUP),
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
            let on = !saved.pointer_companion.enabled;
            return Some(companion_change(move |companion| companion.enabled = on));
        }
        let size = CompanionSize::ALL
            .into_iter()
            .find(|size| size_id(*size) == id)?;
        Some(companion_change(move |companion| companion.size = size))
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
    fn the_companion_is_off_by_default_and_its_choices_save_when_pressed() {
        let (desktop, mut settings) = loaded();
        let ids: Vec<_> = settings
            .view()
            .rows
            .iter()
            .map(|row| row.id.clone())
            .skip_while(|id| id != "companion-heading")
            .take_while(|id| id.starts_with("companion"))
            .collect();
        assert_eq!(
            ids,
            [
                "companion-heading",
                "companion-about",
                "companion",
                "companion-size-normal",
                "companion-size-large",
            ]
        );
        assert_eq!(row(&settings, "companion").kind, RowKind::Check(false));
        assert_eq!(
            row(&settings, "companion-size-normal").kind,
            RowKind::Choice(true)
        );
        press(&mut settings, "companion");
        assert!(saved(&desktop).pointer_companion.enabled);
        press(&mut settings, "companion-size-large");
        assert_eq!(saved(&desktop).pointer_companion.size, CompanionSize::Large);
        assert_eq!(
            row(&settings, "companion-size-large").kind,
            RowKind::Choice(true)
        );
        press(&mut settings, "companion");
        assert_eq!(
            saved(&desktop).pointer_companion,
            PointerCompanion {
                enabled: false,
                size: CompanionSize::Large,
            },
            "turning it off keeps its size"
        );
    }
}
