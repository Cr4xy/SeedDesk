//! Every Mutator control must query its skin using the active theme's Mutator roles (never
//! Original's) so theme recipes and role recolors reach the window.
use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::ui::skins::asked::{recording, Asked};
use seeddesk_ui::appearance::skin::{Family, Kind};
use seeddesk_ui::appearance::theme::{self, Color as ThemeColor, ThemeName};
use seeddesk_ui::appearance::{self, Snapshot};
use std::collections::BTreeSet;

struct Restore(Snapshot);
impl Drop for Restore {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

fn adopt(name: &str) {
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(name).expect("a shipped theme's name");
    appearance::adopt(snapshot);
}

fn frame_asks(window: &mut HeadlessMutator) -> Vec<Asked> {
    window.mutator.frames.invalidate();
    recording(|| window.draw()).1
}

fn opaque(color: ThemeColor) -> [u8; 4] {
    color.with_alpha(u8::MAX).to_rgba()
}

fn faces(asked: &[Asked], kind: Kind) -> BTreeSet<[u8; 4]> {
    asked
        .iter()
        .filter(|asked| asked.kind == kind)
        .filter_map(|asked| asked.look.face(asked.state).map(opaque))
        .collect()
}

fn marks(asked: &[Asked], kind: Kind) -> BTreeSet<[u8; 4]> {
    asked
        .iter()
        .filter(|asked| asked.kind == kind)
        .map(|asked| opaque(asked.look.mark))
        .collect()
}

#[test]
fn every_control_asks_its_skin_in_the_theme_the_window_draws_with() {
    seeddesk_test_seal::seal_test!();
    let _restore = Restore(appearance::current());
    let mut window = chat_row_gallery::gallery();
    window.resize(1200, 1000);
    let index = window.store_started_chat(
        "0000000000000000000000000000fffd",
        "A conversation in a theme",
    );
    window.mutator.select_chat(index);
    let chat = &mut window.mutator.chats[index].chat;
    chat.messages = [
        (Speaker::User, "Give my desktop a calmer look."),
        (Speaker::Agent, "I'll draw every surface in it."),
        (Speaker::System, "The comparison finished."),
        (Speaker::Failure, "The preview could not start."),
        (Speaker::Instruction, "Resolve the conflicts."),
    ]
    .into_iter()
    .map(|(speaker, text)| ChatMessage {
        speaker,
        text: text.into(),
        item_id: None,
        model: None,
        at_unix_ms: Some(1_700_000_000_000),
    })
    .collect();
    chat.invalidate_layout();

    let mut bubbles_by_theme = Vec::new();
    for name in ["original", "paper"] {
        adopt(name);
        let theme = theme::current();
        let palette = &theme.palette.mutator;

        let asked = frame_asks(&mut window);
        assert!(!asked.is_empty(), "{name}: the window asks its skins");
        assert!(
            asked
                .iter()
                .all(|asked| asked.look.family == Family::Mutator),
            "{name}: every look is the Mutator's"
        );
        let bubbles = faces(&asked, Kind::ChatBubble);
        for (what, role) in [
            ("the person's", palette.transcript.user_bubble),
            ("an answer's", palette.transcript.answer_bubble),
            ("the window's", palette.transcript.system_bubble),
            ("a failure's", palette.transcript.failure_bubble),
            ("an instruction's", palette.transcript.instruction_bubble),
        ] {
            assert!(
                bubbles.contains(&opaque(role)),
                "{name}: {what} bubble is drawn in its role: {bubbles:?}"
            );
        }
        let instruction = asked
            .iter()
            .find(|asked| {
                asked.kind == Kind::ChatBubble
                    && asked.look.rest.map(opaque)
                        == Some(opaque(palette.transcript.instruction_bubble))
            })
            .expect("the instruction's bubble");
        assert_eq!(
            instruction.look.edge.map(|edge| opaque(edge.color)),
            Some(opaque(palette.transcript.instruction_accent)),
            "{name}: an instruction is outlined in its accent"
        );
        bubbles_by_theme.push(bubbles);
        assert!(
            faces(&asked, Kind::TitleBar).contains(&opaque(palette.header.fill)),
            "{name}: the title bar"
        );
        assert_eq!(
            marks(&asked, Kind::TitleButton),
            BTreeSet::from([opaque(palette.header.window_control_glyph)]),
            "{name}: the window's own controls carry the glyph role"
        );
        // A frame is planned and then painted, so each control is asked
        // for once in each pass.
        assert_eq!(
            asked
                .iter()
                .filter(|asked| asked.kind == Kind::TitleButton)
                .map(|asked| (asked.area.x, asked.area.y))
                .collect::<BTreeSet<_>>()
                .len(),
            3,
            "{name}: minimise, maximise and close"
        );
        let wells = faces(&asked, Kind::Field);
        assert!(
            wells.contains(&opaque(palette.transcript.message_field))
                || wells.contains(&opaque(palette.transcript.message_field_focused)),
            "{name}: the message field: {wells:?}"
        );
        let buttons = faces(&asked, Kind::Button);
        assert!(
            buttons.contains(&opaque(palette.header.point))
                && buttons.contains(&opaque(palette.header.takeover)),
            "{name}: the title bar's buttons: {buttons:?}"
        );

        window.mutator.select_settings();
        let asked = frame_asks(&mut window);
        assert!(
            faces(&asked, Kind::Tab).contains(&opaque(palette.settings.tab_selected)),
            "{name}: Settings' page tabs"
        );
        assert!(
            asked.iter().any(|asked| asked.kind == Kind::CheckBox),
            "{name}: Settings' check box"
        );
        window.mutator.select_chat(index);

        window.mutator.open_chat_settings_menu();
        let asked = frame_asks(&mut window);
        assert_eq!(
            marks(&asked, Kind::Switch),
            BTreeSet::from([opaque(palette.overlays.coordinator_switch_knob)]),
            "{name}: the coordinator switch's knob"
        );
        window.mutator.close_chat_settings_menu();
    }
    assert_ne!(
        bubbles_by_theme[0], bubbles_by_theme[1],
        "Paper's bubbles are not Original's, so the looks follow the theme"
    );
}
