use super::reaction;
use super::tests::AdoptedGuard;
use crate::appearance::theme::reactions::{Reaction, ReactionRecipe};
use crate::appearance::{adopt, current, Snapshot};
use std::sync::Arc;

fn reaction(duration_ms: u32, pulses: u32) -> Reaction {
    Reaction {
        duration_ms,
        pulses,
        colours: Vec::new(),
        recipe: Arc::new(ReactionRecipe {
            values: Vec::new(),
            steps: Vec::new(),
        }),
    }
}

#[test]
fn a_reaction_plays_for_its_duration_and_not_after() {
    let reaction = reaction(1_000, 1);
    assert!(reaction::playing(&reaction, 0));
    assert!(reaction::playing(&reaction, 999_999));
    assert!(!reaction::playing(&reaction, 1_000_000));
}

#[test]
fn pulses_divide_the_reaction_evenly() {
    let alert = reaction(1_200, 3);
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
