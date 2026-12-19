fn wake(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    let response = answered_event(state, DesktopEvent::Wake { elapsed_micros });
    let (state, _) = expect_updated(response);
    state
}

fn tick(state: DesktopState) -> DesktopState {
    assert_eq!(
        state.wake_after_micros,
        Some(FLOAT_FRAME_MICROS),
        "the desktop must be asking to be woken before it can be"
    );
    wake(state, FLOAT_FRAME_MICROS)
}

/// The mark's coverage runs on one output, composed fresh so that the
/// unchanged-scene shorthand can never leave the comparison empty-handed.
fn mark_runs(state: &DesktopState, output: Rect) -> Vec<SolidSceneElement> {
    compose_scene(state, None, SceneDetail::FULL)
        .elements
        .into_iter()
        .filter(|element| is_sprout_run(element.rgba) && element.rectangle.intersects(output))
        .collect()
}

fn mark_height(state: &DesktopState, output: Rect) -> i32 {
    let runs = mark_runs(state, output);
    assert!(!runs.is_empty(), "the Menu button always wears its mark");
    units(output.bottom()) - runs.iter().map(|run| run.rectangle.y).min().unwrap()
}

fn hovering_the_menu_button() -> DesktopState {
    let button = menu_button_rect(shell(output()));
    let mut state = click_focus_state();
    state.pointer = pt(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0);
    refresh_scene(&mut state);
    state
}

/// The float is what the desktop is woken for, so a desktop with nothing
/// floating must ask for nothing: an idle Menu button costs the broker's
/// event loop no round trip at all.
#[test]
fn only_a_floating_mark_asks_the_broker_for_the_time() {
    let mut resting = click_focus_state();
    refresh_scene(&mut resting);
    assert_eq!(
        resting.wake_after_micros, None,
        "a desktop with the pointer nowhere near its Menu button asks for nothing"
    );
    let hovering = hovering_the_menu_button();
    assert_eq!(hovering.wake_after_micros, Some(FLOAT_FRAME_MICROS));
    assert!(
        (MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS).contains(&FLOAT_FRAME_MICROS),
        "the rate the mark floats at must be one the broker will honour"
    );
}

/// The float opens out of nothing, so the very frame that begins it draws
/// the mark exactly where a bar nobody is pointing at draws it. Anything
/// else would make the mark jump the moment the pointer arrived.
#[test]
fn a_float_begins_where_the_mark_rests() {
    let mut resting = click_focus_state();
    refresh_scene(&mut resting);
    assert_eq!(
        mark_runs(&hovering_the_menu_button(), output()),
        mark_runs(&resting, output()),
        "the mark must not move on the frame the pointer arrives"
    );
}

#[test]
fn the_mark_lifts_off_the_bar_and_breathes_over_it() {
    let mut resting = click_focus_state();
    refresh_scene(&mut resting);
    let rest = mark_height(&resting, output());
    let mut state = hovering_the_menu_button();
    let mut lifted = rest;
    let mut lowest = i32::MAX;
    // Two full breaths, which is long enough for the rise to finish and
    // for the mark to pass through both ends of its travel.
    let steps = 2 * FLOAT_PERIOD_MICROS / FLOAT_FRAME_MICROS;
    for step in 0..steps {
        state = tick(state);
        let height = mark_height(&state, output());
        lifted = lifted.max(height);
        if step * FLOAT_FRAME_MICROS >= FLOAT_RISE_MICROS {
            lowest = lowest.min(height);
        }
        for run in mark_runs(&state, output()) {
            assert!(
                run.rectangle.fits(menu_button_rect(shell(output()))),
                "a floating mark may never leave the button it names: {:?}",
                run.rectangle
            );
        }
    }
    assert!(
        lifted >= rest + units(2),
        "the mark must ride visibly clear of the bar, but rose {} units above {rest}",
        lifted - rest
    );
    assert!(
        lowest > rest,
        "a mark that is up must stay up while it breathes, but sank to {lowest} from {rest}"
    );
    assert!(
        lifted - lowest >= SCENE_UNITS_PER_PIXEL,
        "the breath must be visible, but spanned only {} units",
        lifted - lowest
    );
}

/// A 2 px breath over 1.5 s would only hit 3 whole-pixel positions and stutter; sub-pixel positions
/// avoid stepping, verified by distinct forms exceeding whole-pixel places.
#[test]
fn the_mark_drifts_between_whole_pixels_rather_than_stepping_across_them() {
    let mut state = hovering_the_menu_button();
    let mut places = BTreeSet::new();
    let mut forms = BTreeSet::new();
    for _ in 0..FLOAT_PERIOD_MICROS / FLOAT_FRAME_MICROS {
        state = tick(state);
        places.insert(mark_height(&state, output()));
        forms.insert(scene_identity(&mark_runs(&state, output())));
    }
    assert!(
        forms.len() > places.len(),
        "the mark took {} forms over {} whole-pixel places, so it is stepping \
         between pixels rather than drifting through them",
        forms.len(),
        places.len()
    );
}

/// Taking the pointer away settles the mark rather than dropping it: it
/// eases back down from wherever it had drifted to, and only then does the
/// desktop stop asking to be woken.
#[test]
fn the_mark_settles_back_onto_the_bar_and_stops_costing_anything() {
    let mut resting = click_focus_state();
    refresh_scene(&mut resting);
    let mut state = hovering_the_menu_button();
    for _ in 0..FLOAT_RISE_MICROS / FLOAT_FRAME_MICROS {
        state = tick(state);
    }
    assert!(mark_height(&state, output()) > mark_height(&resting, output()));
    state = motion_to(state, 400.0, 300.0);
    let mut steps = 0;
    while state.wake_after_micros.is_some() {
        state = tick(state);
        steps += 1;
        assert!(
            steps < 1_000,
            "a mark nobody is pointing at must stop asking to be woken"
        );
    }
    assert!(
        steps >= 2,
        "the mark must ease back down rather than snapping onto the bar"
    );
    assert_eq!(
        mark_runs(&state, output()),
        mark_runs(&resting, output()),
        "a settled mark must sit exactly where a mark that never floated sits"
    );
}

#[test]
fn only_the_button_under_the_pointer_floats() {
    let mut state = click_focus_state();
    state.outputs = vec![output(), Rect { x: 800, ..output() }];
    rehome_displays(&mut state);
    let mut resting = state.clone();
    refresh_scene(&mut resting);
    let far = menu_button_rect(shell(state.outputs[1]));
    state.pointer = pt(f64::from(far.x) + 2.0, f64::from(far.y) + 2.0);
    refresh_scene(&mut state);
    for _ in 0..FLOAT_RISE_MICROS / FLOAT_FRAME_MICROS {
        state = tick(state);
    }
    assert!(
        mark_height(&state, state.outputs[1]) > mark_height(&resting, resting.outputs[1]),
        "the mark of the button the pointer rests on must be floating"
    );
    assert_eq!(
        mark_runs(&state, state.outputs[0]),
        mark_runs(&resting, resting.outputs[0]),
        "the other screen's mark must not have moved"
    );
}

/// Nothing the curtain covers is worth animating, and nothing behind it
/// can be pointed at, so locking the desktop ends the float outright
/// instead of easing it out where nobody can see it.
#[test]
fn a_curtained_desktop_stops_floating_at_once() {
    let mut state = hovering_the_menu_button();
    for _ in 0..FLOAT_RISE_MICROS / FLOAT_FRAME_MICROS {
        state = tick(state);
    }
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default())
    });
    refresh_scene(&mut state);
    assert_eq!(
        state.wake_after_micros, None,
        "a curtained desktop must ask for no wake-up at all"
    );
    assert_eq!(owned_generation_state(&state).float, None);
}

#[test]
fn a_floating_mark_composes_a_scene_the_broker_accepts() {
    let before = hovering_the_menu_button();
    let mut state = before.clone();
    for _ in 0..FLOAT_PERIOD_MICROS / FLOAT_FRAME_MICROS {
        state = tick(state);
        let mut composed = state.clone();
        refresh_scene(&mut composed);
        validate_migration(&before, &composed)
            .expect("every frame of the float must be one the broker accepts");
    }
}

/// A wake-up the loop delivered very late carries the whole gap, and
/// integrating all of it would teleport the mark instead of moving it.
#[test]
fn one_late_wake_up_cannot_jump_the_float_further_than_a_step() {
    let stepped = |elapsed_micros| {
        let state = wake(hovering_the_menu_button(), elapsed_micros);
        owned_generation_state(&state)
            .float
            .expect("the float is running")
            .micros
    };
    assert_eq!(stepped(FLOAT_FRAME_MICROS), FLOAT_FRAME_MICROS);
    assert_eq!(stepped(u64::MAX), FLOAT_MAX_STEP_MICROS);
}
