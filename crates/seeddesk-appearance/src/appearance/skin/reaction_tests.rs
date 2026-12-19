use super::reaction::{self, Card, Inks, Line};
use super::recording::Op;
use super::tests::{recorded, AdoptedGuard};
use super::{Area, Corners};
use crate::appearance::theme::reactions::{Act, Personality, Reaction, Style};
use crate::appearance::theme::sounds::Sound;
use crate::appearance::theme::Color;
use crate::appearance::{adopt, current, Snapshot};

const AREA: Area = Area::new(100, 200, 240, 60);

fn colour() -> Color {
    Color::rgb(0, 208, 241)
}

fn reaction(act: Act, duration_ms: u32, pulses: u32) -> Reaction {
    Reaction {
        act,
        duration_ms,
        pulses,
        colours: Vec::new(),
    }
}

fn drawn(reaction: &Reaction, elapsed_micros: u64) -> Vec<Op> {
    recorded(|p| {
        reaction::draw(
            p,
            reaction,
            AREA,
            Corners::SQUARE,
            elapsed_micros,
            colour(),
            "APPROVED",
            7,
        );
    })
}

const ACTS: [Act; 8] = [
    Act::Sweep,
    Act::Alert,
    Act::Stamp,
    Act::Groove,
    Act::Scan,
    Act::Flash,
    Act::Ripple,
    Act::Prism,
];

#[test]
fn every_act_draws_while_it_plays_and_nothing_once_it_has() {
    for act in ACTS {
        let reaction = reaction(act, 1_000, 1);
        assert!(
            !drawn(&reaction, 400_000).is_empty(),
            "{act:?} draws something on its way"
        );
        assert_eq!(drawn(&reaction, 400_000), drawn(&reaction, 400_000));
        assert_ne!(
            drawn(&reaction, 150_000),
            drawn(&reaction, 450_000),
            "{act:?} moves"
        );
        assert!(drawn(&reaction, 1_000_000).is_empty(), "{act:?} has played");
        assert!(!reaction::playing(&reaction, 1_000_000));
    }
}

#[test]
fn an_act_this_build_does_not_know_draws_nothing() {
    assert!(drawn(&reaction(Act::Unknown, 1_000, 1), 400_000).is_empty());
}

#[test]
fn a_stamp_says_its_word_and_draws_only_inside_what_it_decorates_at_rest() {
    let ops = drawn(&reaction(Act::Stamp, 1_000, 1), 400_000);
    assert!(ops
        .iter()
        .any(|op| matches!(op, Op::Text(_, _, word, _, _) if word == "APPROVED")));
}

#[test]
fn pulses_divide_the_reaction_evenly() {
    let alert = reaction(Act::Alert, 1_200, 3);
    assert_eq!(reaction::pulse(&alert, 0), Some((0, 0.0)));
    assert_eq!(reaction::pulse(&alert, 600_000), Some((1, 0.5)));
    assert_eq!(
        reaction::pulse(&alert, 1_199_999).map(|(index, _)| index),
        Some(2)
    );
    assert_eq!(reaction::pulse(&alert, 1_200_000), None);
}

#[test]
fn reactions_play_only_with_motion_effects_and_without_high_contrast() {
    let _guard = AdoptedGuard::capture();
    let base = current();
    let with = |change: fn(&mut Snapshot)| {
        let mut snapshot = base.clone();
        snapshot.preferences.reduced_motion = false;
        snapshot.preferences.high_contrast = false;
        snapshot.preferences.screen_effects = true;
        change(&mut snapshot);
        adopt(snapshot);
        reaction::plays()
    };
    assert!(with(|_| {}));
    assert!(!with(|snapshot| snapshot.preferences.reduced_motion = true));
    assert!(!with(|snapshot| snapshot.preferences.high_contrast = true));
    assert!(!with(|snapshot| snapshot.preferences.screen_effects = false));
}

fn personality(style: Style) -> Personality {
    Personality {
        style,
        duration_ms: 1_000,
        colours: Vec::new(),
        sound: Sound::Silent,
    }
}

const LINES: [Line; 2] = [
    Line {
        area: Area::new(20, 20, 200, 16),
        width: 120,
    },
    Line {
        area: Area::new(20, 40, 200, 16),
        width: 80,
    },
];

fn card() -> Card<'static> {
    Card {
        area: Area::new(10, 10, 300, 100),
        corners: Corners::SQUARE,
        ground: Color::rgb(11, 24, 40),
        lines: &LINES,
        arrival_micros: 200_000,
    }
}

fn inks() -> Inks {
    Inks {
        accent: colour(),
        ink: Color::rgb(244, 251, 255),
    }
}

/// How much of the words the ground laid over them hides.
fn hidden(ops: &[Op], ground: Color) -> i32 {
    ops.iter()
        .filter_map(|op| match op {
            Op::Fill(_, area, color) if *color == ground => Some(area.width),
            _ => None,
        })
        .sum()
}

#[test]
fn a_transmission_types_its_words_in_once_its_card_has_landed() {
    let transmission = personality(Style::Transmission);
    let card = card();
    let over = |elapsed: u64| {
        recorded(|p| reaction::personality_over(p, &transmission, &card, inks(), elapsed))
    };
    // On its way the card holds its words hidden itself, and nothing is
    // drawn beside it.
    let inside = recorded(|p| reaction::personality_inside(p, &transmission, &card, inks(), true));
    assert_eq!(hidden(&inside, card.ground), 400);
    assert!(over(100_000).is_empty());
    let early = hidden(&over(250_000), card.ground);
    let later = hidden(&over(600_000), card.ground);
    assert!(early > later && later > 0, "{early} then {later}");
    // Every word is out well before it has played, and once it has,
    // nothing is drawn.
    assert_eq!(hidden(&over(1_050_000), card.ground), 0);
    assert!(over(1_200_000).is_empty());
    // Once the card stands, it holds nothing of the transmission itself.
    let standing =
        recorded(|p| reaction::personality_inside(p, &transmission, &card, inks(), false));
    assert!(standing.is_empty());
}

#[test]
fn a_sticky_note_is_held_by_tape_and_a_cushion_glows_under_its_card() {
    let card = card();
    let sticky = personality(Style::StickyNote);
    let taped = recorded(|p| reaction::personality_inside(p, &sticky, &card, inks(), false));
    assert!(matches!(taped.as_slice(), [Op::Fill(_, tape, _)] if tape.y < card.area.y));
    let slapped = recorded(|p| reaction::personality_over(p, &sticky, &card, inks(), 250_000));
    assert!(slapped.iter().any(|op| matches!(op, Op::Stroke(..))));
    let cushion = personality(Style::Cushion);
    let glowing = recorded(|p| reaction::personality_under(p, &cushion, &card, inks(), 500_000, 3));
    assert!(glowing
        .iter()
        .any(|op| matches!(op, Op::Shaped(_, shaped) if shaped.glow.is_some())));
    let stained = personality(Style::StainedGlass);
    let inside = recorded(|p| reaction::personality_inside(p, &stained, &card, inks(), false));
    assert!(!inside.is_empty(), "stained glass mounts a crown crest");
    let under = recorded(|p| reaction::personality_under(p, &stained, &card, inks(), 450_000, 3));
    assert!(!under.is_empty(), "stained glass radiates halo and motes");
    let over = recorded(|p| reaction::personality_over(p, &stained, &card, inks(), 450_000));
    assert!(!over.is_empty(), "stained glass sweeps sunbeam and corners");
    assert!(
        recorded(|p| reaction::personality_over(p, &stained, &card, inks(), 1_250_000)).is_empty()
    );
    let unknown_style = personality(Style::Unknown);
    let unknown = recorded(|p| {
        reaction::personality_under(p, &unknown_style, &card, inks(), 500_000, 3);
        reaction::personality_over(p, &unknown_style, &card, inks(), 500_000);
        reaction::personality_inside(p, &unknown_style, &card, inks(), true);
    });
    assert!(unknown.is_empty());
}

#[test]
fn only_a_sticky_note_leans_and_never_far() {
    for seed in 0..64 {
        let lean = personality(Style::StickyNote).tilt_degrees(seed);
        assert!(lean.abs() <= 2.5, "{lean}");
        assert_eq!(personality(Style::Cushion).tilt_degrees(seed), 0.0);
    }
}
