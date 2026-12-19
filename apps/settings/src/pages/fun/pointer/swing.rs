//! Switches, feels, and every amount apply as soon as typed/stepped because intermediate values
//! are valid swings; out-of-range numbers wait as typed until the row settles them into limits.

use std::collections::BTreeMap;

use crate::localization::text as t;
use crate::pages::fun::model::{under_switch, Change, Edited, Section};
use seeddesk_control_ui::Row;
use seeddesk_ui::appearance::{PointerSwing, Preferences, SwingPreset};

const ENABLED: &str = "swing";
const EDGE_BOUNCE: &str = "swing-edge-bounce";
const FEEL_GROUP: &str = "swing-feel";
const FEEL_PREFIX: &str = "swing-feel-";

struct Amount {
    id: &'static str,
    label: &'static str,
    range: (u32, u32),
    unit: &'static str,
    value: fn(&mut PointerSwing) -> &mut u32,
}

/// Its label is named by a key of its own: "Links" alone is already the
/// Default Applications page's web links.
const LINKS: Amount = Amount {
    id: "swing-links",
    label: "swing-links-label",
    range: PointerSwing::LINKS,
    unit: "",
    value: |swing| &mut swing.links,
};
const FEEL: [Amount; 4] = [
    Amount {
        id: "swing-weight",
        label: "Weight",
        range: PointerSwing::WEIGHT,
        unit: "%",
        value: |swing| &mut swing.weight,
    },
    Amount {
        id: "swing-return-force",
        label: "Return force",
        range: PointerSwing::STRENGTH,
        unit: "%",
        value: |swing| &mut swing.return_force,
    },
    Amount {
        id: "swing-air",
        label: "Air resistance",
        range: PointerSwing::STRENGTH,
        unit: "%",
        value: |swing| &mut swing.air,
    },
    Amount {
        id: "swing-gravity",
        label: "Gravity",
        range: PointerSwing::STRENGTH,
        unit: "%",
        value: |swing| &mut swing.gravity,
    },
];
const TAIL: [Amount; 3] = [
    Amount {
        id: "swing-tail-weight",
        label: "Segment weight",
        range: PointerSwing::TAIL_WEIGHT,
        unit: "%",
        value: |swing| &mut swing.tail_weight,
    },
    Amount {
        id: "swing-tail-stiffness",
        label: "Segment stiffness",
        range: PointerSwing::STRENGTH,
        unit: "%",
        value: |swing| &mut swing.tail_stiffness,
    },
    Amount {
        id: "swing-joint-friction",
        label: "Joint friction",
        range: PointerSwing::STRENGTH,
        unit: "%",
        value: |swing| &mut swing.joint_friction,
    },
];
const SPEED: Amount = Amount {
    id: "swing-speed",
    label: "Speed",
    range: PointerSwing::SPEED,
    unit: "%",
    value: |swing| &mut swing.speed,
};
const SIZE: Amount = Amount {
    id: "swing-size",
    label: "Size in the physics",
    range: PointerSwing::SIZE,
    unit: "%",
    value: |swing| &mut swing.size,
};
const EXTRAS: [Amount; 2] = [
    Amount {
        id: "swing-click-nod",
        label: "Nod when clicking",
        range: PointerSwing::STRENGTH,
        unit: "%",
        value: |swing| &mut swing.click_nod,
    },
    Amount {
        id: "swing-scroll-spin",
        label: "Spin when scrolling",
        range: PointerSwing::STRENGTH,
        unit: "%",
        value: |swing| &mut swing.scroll_spin,
    },
];

/// Every amount, in the order the page shows them.
fn amounts() -> impl Iterator<Item = &'static Amount> {
    std::iter::once(&LINKS)
        .chain(&TAIL)
        .chain(&FEEL)
        .chain([&SPEED, &SIZE])
        .chain(&EXTRAS)
}

fn preset_label(preset: SwingPreset) -> &'static str {
    t(match preset {
        SwingPreset::Balanced => "Balanced",
        SwingPreset::Feather => "Feather",
        SwingPreset::Rubber => "Rubber",
        SwingPreset::Steel => "Steel",
        SwingPreset::Lead => "Lead",
        SwingPreset::Clock => "Pendulum clock",
        SwingPreset::Jelly => "Jelly",
        SwingPreset::Propeller => "Propeller",
    })
}

fn feel_id(preset: SwingPreset) -> String {
    format!("{FEEL_PREFIX}{}", preset.key())
}

#[derive(Default)]
pub(super) struct Swing {
    /// What the amount rows say while the person is still typing beyond
    /// their limits: the typed text's number, not yet held to them.
    drafts: BTreeMap<&'static str, i64>,
}

fn swing_change(change: impl FnOnce(&mut PointerSwing) + 'static) -> Change {
    Box::new(move |preferences: &mut Preferences| {
        let mut swing = preferences.pointer_swing.bounded();
        change(&mut swing);
        preferences.pointer_swing = swing;
    })
}

impl Swing {
    fn shown(&self, amount: &Amount, saved: PointerSwing) -> i64 {
        let mut saved = saved;
        self.drafts
            .get(amount.id)
            .copied()
            .unwrap_or_else(|| i64::from(*(amount.value)(&mut saved)))
    }

    fn number(&self, amount: &Amount, saved: Option<PointerSwing>) -> Row {
        let mut row = Row::number(
            amount.id,
            t(amount.label),
            self.shown(amount, saved.unwrap_or(PointerSwing::STANDARD)),
            (i64::from(amount.range.0), i64::from(amount.range.1)),
            amount.unit,
        );
        row.enabled = saved.is_some();
        row
    }
}

impl Section for Swing {
    fn rows(&self, saved: Option<&Preferences>) -> Vec<Row> {
        let saved = saved.map(|saved| saved.pointer_swing.bounded());
        let loaded = saved.is_some();
        let swing = saved.unwrap_or(PointerSwing::STANDARD);
        let mut rows = vec![
            Row::heading("swing-heading", t("Swing")),
            Row::text(
                "swing-about",
                t("The pointer can swing as you move the mouse. It swings around the spot it points at, and that spot itself never moves, so clicks land exactly where they always did."),
            ),
            Row::check(ENABLED, t("Let the pointer swing"), swing.enabled, loaded),
            self.number(&LINKS, saved),
            Row::text(
                "swing-links-explained",
                t("With 1 link the pointer swings as one piece. From 2 on it grows a tail, and every further link makes the tail one segment longer."),
            ),
            Row::heading("swing-tail-heading", t("Tail")),
        ];
        for amount in &TAIL {
            rows.push(self.number(amount, saved));
        }
        rows.push(Row::text(
            "swing-tail-explained",
            t("These shape the tail from 2 links on. Segment weight is a share of the pointer's weight, and segment stiffness a share of the return force. With little stiffness and some friction in the joints, the tail hangs and swings like a real chain; without friction its segments tumble freely like a multiple pendulum."),
        ));
        rows.push(Row::heading("swing-feel-heading", t("Feel")));
        let preset = saved.and_then(|swing| swing.preset());
        for choice in SwingPreset::ALL {
            rows.push(
                Row::choice(
                    feel_id(choice),
                    preset_label(choice),
                    preset == Some(choice),
                    loaded,
                )
                .in_group(FEEL_GROUP),
            );
        }
        rows.push(Row::text(
            "swing-feel-explained",
            t("A feel sets the four amounts below. Change them to make a feel of your own."),
        ));
        for amount in &FEEL {
            rows.push(self.number(amount, saved));
        }
        rows.push(Row::text(
            "swing-forces-explained",
            t("Return force is how strongly the pointer wants back to its usual slant; at 0 it swings freely. With no return force, gravity makes it hang straight down."),
        ));
        rows.push(Row::heading("swing-extras-heading", t("Extras")));
        rows.push(self.number(&SPEED, saved));
        rows.push(Row::text(
            "swing-speed-explained",
            t("At 100% the pointer swings in real time. At 50% everything about the swing happens half as fast, at 200% twice as fast. The mouse itself keeps its pace."),
        ));
        rows.push(self.number(&SIZE, saved));
        rows.push(Row::text(
            "swing-size-explained",
            t("Size in the physics makes the pointer swing as if it were that much larger, while it stays its usual size on screen. At 400% gravity swings it half as fast, and the same move of the mouse turns it much less, as if it were massive. The return force and air resistance do not depend on size."),
        ));
        for amount in &EXTRAS {
            rows.push(self.number(amount, saved));
        }
        rows.push(Row::check(
            EDGE_BOUNCE,
            t("Bounce off screen edges"),
            swing.edge_bounce,
            loaded,
        ));
        under_switch(rows, ENABLED)
    }

    fn edit(&mut self, id: &str, value: &str) -> Option<Edited> {
        let amount = amounts().find(|amount| amount.id == id)?;
        let Ok(value) = value.trim().parse::<i64>() else {
            return Some(Edited::Drafted);
        };
        self.drafts.insert(amount.id, value);
        // A number the amount can be is saved at once; one beyond its limits
        // waits as typed until the row settles it into them.
        let (low, high) = amount.range;
        let field = amount.value;
        match u32::try_from(value) {
            Ok(value) if (low..=high).contains(&value) => {
                Some(Edited::Save(swing_change(move |swing| {
                    *field(swing) = value
                })))
            }
            _ => Some(Edited::Drafted),
        }
    }

    fn press(
        &mut self,
        id: &str,
        _fields: &BTreeMap<String, String>,
        saved: &Preferences,
    ) -> Option<Change> {
        let saved = saved.pointer_swing.bounded();
        match id {
            ENABLED => {
                let on = !saved.enabled;
                Some(swing_change(move |swing| swing.enabled = on))
            }
            EDGE_BOUNCE => {
                let on = !saved.edge_bounce;
                Some(swing_change(move |swing| swing.edge_bounce = on))
            }
            other => {
                let preset = SwingPreset::ALL
                    .into_iter()
                    .find(|preset| feel_id(*preset) == other)?;
                Some(swing_change(move |swing| *swing = swing.with_feel(preset)))
            }
        }
    }

    fn saved(&mut self, id: &str) {
        if let Some(amount) = amounts().find(|amount| amount.id == id) {
            self.drafts.remove(amount.id);
        } else if id.starts_with(FEEL_PREFIX) {
            // What was typed into the amounts a feel sets gives way to the
            // feel; the others stay as typed.
            for amount in &FEEL {
                self.drafts.remove(amount.id);
            }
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
    use seeddesk_settings_ui::test_support::form_helpers::{self, edit, press};
    use seeddesk_ui::appearance::service::{Operation, Request};
    use std::sync::{Arc, Mutex};

    fn swing(desktop: &Arc<Mutex<Desktop>>) -> PointerSwing {
        saved(desktop).pointer_swing
    }

    #[track_caller]
    fn row(settings: &Settings, id: &str) -> Row {
        form_helpers::require_row(&settings.view(), id).clone()
    }

    #[track_caller]
    fn number(settings: &Settings, id: &str) -> i64 {
        match row(settings, id).kind {
            RowKind::Number(number) => number.value,
            other => panic!("{id} is {other:?}, not a number"),
        }
    }

    #[test]
    fn the_section_shows_every_choice_in_order_with_the_saved_values() {
        let (_, settings) = loaded();
        let view = settings.view();
        let ids: Vec<_> = view
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .skip_while(|id| *id != "swing-heading")
            .take_while(|id| id.starts_with("swing"))
            .collect();
        assert_eq!(
            ids,
            [
                "swing-heading",
                "swing-about",
                "swing",
                "swing-links",
                "swing-links-explained",
                "swing-tail-heading",
                "swing-tail-weight",
                "swing-tail-stiffness",
                "swing-joint-friction",
                "swing-tail-explained",
                "swing-feel-heading",
                "swing-feel-balanced",
                "swing-feel-feather",
                "swing-feel-rubber",
                "swing-feel-steel",
                "swing-feel-lead",
                "swing-feel-clock",
                "swing-feel-jelly",
                "swing-feel-propeller",
                "swing-feel-explained",
                "swing-weight",
                "swing-return-force",
                "swing-air",
                "swing-gravity",
                "swing-forces-explained",
                "swing-extras-heading",
                "swing-speed",
                "swing-speed-explained",
                "swing-size",
                "swing-size-explained",
                "swing-click-nod",
                "swing-scroll-spin",
                "swing-edge-bounce",
            ]
        );
        assert_eq!(row(&settings, "swing").kind, RowKind::Check(false));
        assert_eq!(
            row(&settings, "swing-edge-bounce").kind,
            RowKind::Check(true)
        );
        assert_eq!(
            row(&settings, "swing-feel-balanced").kind,
            RowKind::Choice(true),
            "the standard feel is Balanced"
        );
        assert_eq!(row(&settings, "swing-feel-clock").label, "Pendulum clock");
        let standard = PointerSwing::STANDARD;
        for (id, value, (low, high), unit) in [
            ("swing-links", standard.links, PointerSwing::LINKS, ""),
            ("swing-weight", standard.weight, PointerSwing::WEIGHT, "%"),
            (
                "swing-gravity",
                standard.gravity,
                PointerSwing::STRENGTH,
                "%",
            ),
            (
                "swing-scroll-spin",
                standard.scroll_spin,
                PointerSwing::STRENGTH,
                "%",
            ),
            ("swing-speed", standard.speed, PointerSwing::SPEED, "%"),
            ("swing-size", standard.size, PointerSwing::SIZE, "%"),
            (
                "swing-tail-weight",
                standard.tail_weight,
                PointerSwing::TAIL_WEIGHT,
                "%",
            ),
            (
                "swing-joint-friction",
                standard.joint_friction,
                PointerSwing::STRENGTH,
                "%",
            ),
        ] {
            let RowKind::Number(number) = row(&settings, id).kind else {
                panic!("{id} is a number row");
            };
            assert_eq!(
                (number.value, number.low, number.high, number.unit),
                (i64::from(value), i64::from(low), i64::from(high), unit),
                "{id}"
            );
        }
    }

    #[test]
    fn the_switches_turn_swinging_and_edge_bounce_on_and_off() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, "swing");
        assert!(swing(&desktop).enabled);
        assert_eq!(row(&settings, "swing").kind, RowKind::Check(true));
        press(&mut settings, "swing-edge-bounce");
        assert!(!swing(&desktop).edge_bounce);
        assert_eq!(
            row(&settings, "swing-edge-bounce").kind,
            RowKind::Check(false)
        );
        press(&mut settings, "swing");
        assert!(!swing(&desktop).enabled);
        assert_eq!(desktop.lock().unwrap().applied.len(), 3);
        assert_eq!(settings.view().notice, None);
    }

    #[test]
    fn a_feel_writes_its_four_amounts_and_keeps_the_rest() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, "swing");
        edit(&mut settings, "swing-links", "4");
        for preset in SwingPreset::ALL {
            press(&mut settings, &feel_id(preset));
            let saved = swing(&desktop);
            assert_eq!(
                saved,
                PointerSwing {
                    enabled: true,
                    links: 4,
                    ..PointerSwing::STANDARD
                }
                .with_feel(preset)
            );
            for other in SwingPreset::ALL {
                assert_eq!(
                    row(&settings, &feel_id(other)).kind,
                    RowKind::Choice(other == preset),
                    "{preset:?} chosen, {other:?} shown"
                );
            }
            let feel = preset.feel();
            assert_eq!(number(&settings, "swing-weight"), i64::from(feel.weight));
            assert_eq!(
                number(&settings, "swing-return-force"),
                i64::from(feel.return_force)
            );
            assert_eq!(number(&settings, "swing-air"), i64::from(feel.air));
            assert_eq!(number(&settings, "swing-gravity"), i64::from(feel.gravity));
        }
        let view = settings.view();
        // The other sections of the page have radio groups of their own.
        for row in view.rows.iter().filter(|row| row.id.starts_with("swing")) {
            assert_eq!(
                row.group.is_some(),
                row.id.starts_with(FEEL_PREFIX) && matches!(row.kind, RowKind::Choice(_)),
                "only the feels are one radio group among the swing rows: {}",
                row.id
            );
        }
    }

    /// Every amount takes effect the moment it is typed or stepped, with no
    /// press: a number that waited for a button further down the page looked
    /// as if it did nothing. One beyond the amount's limits waits as typed
    /// until the row settles it into them, which the form does as the row is
    /// left or Enter is pressed.
    #[test]
    fn every_amount_takes_effect_as_it_is_typed_and_waits_beyond_its_limits() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, "swing");
        edit(&mut settings, "swing-speed", "1");
        assert_eq!(swing(&desktop).speed, 1, "the slowest swing, at once");
        assert_eq!(number(&settings, "swing-speed"), 1);
        for (id, typed) in [
            ("swing-size", "400"),
            ("swing-weight", "15"),
            ("swing-gravity", "50"),
            ("swing-tail-weight", "30"),
            ("swing-scroll-spin", "250"),
        ] {
            edit(&mut settings, id, typed);
            assert_eq!(number(&settings, id), typed.parse::<i64>().unwrap(), "{id}");
        }
        let saved = swing(&desktop);
        assert_eq!(
            (saved.size, saved.weight, saved.gravity, saved.tail_weight),
            (400, 15, 50, 30)
        );
        assert_eq!(saved.scroll_spin, 250);
        assert_eq!(desktop.lock().unwrap().applied.len(), 7, "one save each");
        assert_eq!(saved.preset(), None, "amounts of its own are no feel's");
        assert!(SwingPreset::ALL
            .into_iter()
            .all(|preset| row(&settings, &feel_id(preset)).kind == RowKind::Choice(false)));

        // Beyond the limits, or no number at all, saves nothing yet.
        edit(&mut settings, "swing-weight", "0");
        edit(&mut settings, "swing-speed", "1500");
        edit(&mut settings, "swing-gravity", "-5");
        edit(&mut settings, "swing-click-nod", "nonsense");
        assert_eq!(desktop.lock().unwrap().applied.len(), 7);
        assert_eq!(number(&settings, "swing-weight"), 0, "shown as typed");
        assert_eq!(number(&settings, "swing-speed"), 1500);
        // A refresh keeps what is typed.
        settings.refresh();
        assert_eq!(number(&settings, "swing-weight"), 0);

        // Settled into their limits, they are saved.
        edit(
            &mut settings,
            "swing-weight",
            &PointerSwing::WEIGHT.0.to_string(),
        );
        edit(
            &mut settings,
            "swing-speed",
            &PointerSwing::SPEED.1.to_string(),
        );
        let saved = swing(&desktop);
        assert_eq!(saved.weight, PointerSwing::WEIGHT.0);
        assert_eq!(saved.speed, PointerSwing::SPEED.1);
        assert_eq!(
            number(&settings, "swing-speed"),
            i64::from(PointerSwing::SPEED.1)
        );
        assert_eq!(settings.view().notice, None);
    }

    #[test]
    fn a_feel_replaces_what_was_typed_into_its_amounts_only() {
        let (desktop, mut settings) = loaded();
        edit(&mut settings, "swing-weight", "0");
        edit(&mut settings, "swing-click-nod", "40");
        press(&mut settings, "swing-feel-lead");
        assert_eq!(swing(&desktop).weight, SwingPreset::Lead.feel().weight);
        assert_eq!(
            number(&settings, "swing-weight"),
            i64::from(SwingPreset::Lead.feel().weight),
            "the feel's weight replaces the one beyond the limits"
        );
        assert_eq!(number(&settings, "swing-click-nod"), 40);
        assert_eq!(swing(&desktop).click_nod, 40, "kept, as it was saved");
    }

    #[test]
    fn a_save_refused_because_of_a_change_elsewhere_says_so_and_keeps_what_was_typed() {
        let (desktop, mut settings) = loaded();
        // Desktop answers the read with one revision and refuses the save as a concurrent change.
        let refusing = desktop.clone();
        let mut inner = std::mem::replace(&mut settings.relay, Box::new(|_| Err(String::new())));
        settings.relay = Box::new(move |body| {
            let request: Request = serde_json::from_slice(body).unwrap();
            if matches!(request.operation, Operation::Apply { .. }) {
                refusing.lock().unwrap().saved.revision += 1;
            }
            inner(body)
        });
        edit(&mut settings, "swing-weight", "200");
        assert!(settings.view().notice.is_some());
        assert_eq!(number(&settings, "swing-weight"), 200);
        assert_eq!(swing(&desktop).weight, PointerSwing::STANDARD.weight);
        edit(&mut settings, "swing-links", "3");
        assert!(settings.view().notice.is_some());
        assert_eq!(number(&settings, "swing-links"), 3);
        assert_eq!(swing(&desktop).links, 1);
    }

    /// Valid link counts save immediately; out-of-range counts wait as typed until settled.
    #[test]
    fn the_number_of_links_takes_effect_as_it_is_typed_or_stepped() {
        let (desktop, mut settings) = loaded();
        press(&mut settings, "swing");
        for links in [2, 3, 4, 8, 1] {
            edit(&mut settings, "swing-links", &links.to_string());
            assert_eq!(swing(&desktop).links, links);
            assert_eq!(number(&settings, "swing-links"), i64::from(links));
        }
        assert_eq!(desktop.lock().unwrap().applied.len(), 6, "one save each");

        edit(&mut settings, "swing-links", "99");
        assert_eq!(number(&settings, "swing-links"), 99, "shown as typed");
        assert_eq!(swing(&desktop).links, 1, "but not saved");
        edit(&mut settings, "swing-links", "8");
        assert_eq!(swing(&desktop).links, 8);
        assert_eq!(settings.view().notice, None);
    }

    #[test]
    fn links_typed_before_the_choices_are_read_save_nothing() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        assert!(!row(&settings, "swing-links").enabled);
        edit(&mut settings, "swing-links", "4");
        assert!(desktop.lock().unwrap().applied.is_empty());
    }
}
