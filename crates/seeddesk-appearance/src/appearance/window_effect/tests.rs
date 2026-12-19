use super::*;

const PAPER: [f32; 4] = [0.9, 0.85, 0.8, 1.0];
const SIZE: [f32; 2] = [400.0, 300.0];

fn read(value: serde_json::Value) -> Effect {
    serde_json::from_value(value).expect("a library effect")
}

fn burn() -> Effect {
    read(serde_json::json!({
        "name": "burn",
        "parameters": { "ember": "#ffb347", "scorch": "#3a2414", "edge": 0.12, "grain": 40 }
    }))
}

fn wipe(direction: f32) -> Effect {
    read(serde_json::json!({
        "name": "wipe",
        "parameters": {
            "direction": direction, "edge": "#ffffff", "glow": 0.0, "width": 24, "shade": 0.3
        }
    }))
}

#[track_caller]
fn assert_endpoints(
    context: impl std::fmt::Debug,
    points: impl Iterator<Item = [f32; 2]>,
    eval: impl Fn([f32; 2], f32) -> [f32; 4],
) {
    for point in points {
        assert_eq!(eval(point, 1.0), PAPER, "{context:?} {point:?}");
        assert_eq!(eval(point, 0.0), [0.0; 4], "{context:?} {point:?}");
    }
}

fn endpoint_grid(steps: usize) -> impl Iterator<Item = [f32; 2]> {
    let last = (steps - 1) as f32;
    (0..steps).flat_map(move |y| (0..steps).map(move |x| [x as f32 / last, y as f32 / last]))
}

#[test]
fn every_effect_is_read_back_exactly_as_it_is_written() {
    for effect in [burn(), wipe(0.0), wipe(3.0)] {
        let written = serde_json::to_value(effect).expect("written");
        let read: Effect = serde_json::from_value(written).expect("read back");
        assert_eq!(read, effect);
    }
}

#[test]
fn an_effect_is_refused_unless_every_parameter_is_written_within_its_bounds() {
    let refused = |value: serde_json::Value, says: &str| {
        let error = serde_json::from_value::<Effect>(value)
            .expect_err(says)
            .to_string();
        assert!(error.contains(says), "{error} does not say {says}");
    };
    refused(
        serde_json::json!({ "name": "melt", "parameters": {} }),
        "no window effect SeedDesk has",
    );
    refused(
        serde_json::json!({ "name": "burn", "parameters": { "ember": "#ffffff" } }),
        "does not give scorch: every parameter but spread, flame, smoke, shimmer, ash, brown",
    );
    refused(
        serde_json::json!({ "name": "burn", "parameters": {
            "ember": "#ffffff", "scorch": "#000000", "edge": 0.9, "grain": 40 } }),
        "outside 0.02 to 0.4",
    );
    refused(
        serde_json::json!({ "name": "wipe", "parameters": {
            "direction": 1.5, "edge": "#ffffff", "glow": 0, "width": 4, "shade": 0 } }),
        "whole number",
    );
    refused(
        serde_json::json!({ "name": "wipe", "parameters": {
            "direction": 0, "edge": "#ffffff", "glow": 0, "width": 4, "shade": 0, "speed": 1 } }),
        "no parameter \"speed\"",
    );
}

#[test]
fn a_burn_leaves_the_window_whole_at_the_start_and_takes_all_of_it_at_the_end() {
    let effect = burn();
    assert_endpoints(effect, endpoint_grid(20), |point, progress| {
        effect.apply(point, SIZE, progress, PAPER)
    });
}

#[test]
fn a_burn_climbs_from_the_bottom_behind_a_glowing_rim() {
    let effect = burn();
    let gone = |progress: f32, y: f32| {
        (0..40)
            .filter(|x| effect.apply([*x as f32 / 39.0, y], SIZE, progress, PAPER)[3] == 0.0)
            .count()
    };
    assert!(gone(0.5, 0.95) > gone(0.5, 0.05));
    let glowing = (0..200).any(|step| {
        let shown = effect.apply([0.5, step as f32 / 199.0], SIZE, 0.5, PAPER);
        shown[3] > 0.0 && shown[0] > 0.95 && shown[2] < 0.5
    });
    assert!(glowing, "no ember rim along the front");
}

#[test]
fn a_wipe_uncovers_the_window_from_its_edge() {
    let from_top = wipe(0.0);
    assert_eq!(from_top.apply([0.5, 0.1], SIZE, 0.5, PAPER), PAPER);
    assert_eq!(from_top.apply([0.5, 0.9], SIZE, 0.5, PAPER), [0.0; 4]);
    let front = from_top.apply([0.5, 0.49], SIZE, 0.5, PAPER);
    assert!(front[0] < PAPER[0] && front[3] == 1.0, "{front:?}");
    let from_right = wipe(3.0);
    assert_eq!(from_right.apply([0.9, 0.5], SIZE, 0.5, PAPER), PAPER);
    assert_eq!(from_right.apply([0.1, 0.5], SIZE, 0.5, PAPER), [0.0; 4]);
    assert_eq!(from_top.apply([0.5, 0.5], SIZE, 1.0, PAPER), PAPER);
}

#[test]
fn each_source_defines_the_function_the_broker_calls_from_the_uniforms_it_declares() {
    for kind in Kind::ALL {
        let source = kind.source();
        assert!(
            source.contains("vec4 seeddesk_window_effect(vec2 point, vec4 colour)"),
            "{source}"
        );
        assert!(source.contains("float seeddesk_mod("));
        for uniform in source
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|word| word.starts_with("window_"))
        {
            assert!(
                [
                    "window_parameters",
                    "window_progress",
                    "window_size",
                    "window_time"
                ]
                .contains(&uniform),
                "{} names {uniform}, which the broker does not declare",
                kind.name()
            );
        }
        // An effect drawing an overlay defines it for the broker to find.
        assert_eq!(
            source.contains("vec4 seeddesk_window_overlay(vec2 point)"),
            matches!(kind, Kind::Burn | Kind::Prism),
            "{}",
            kind.name()
        );
        assert!(source.len() < 64 * 1024);
    }
}

fn fire() -> Effect {
    read(serde_json::json!({
        "name": "burn",
        "parameters": {
            "ember": "#ffa040", "scorch": "#2f1d0f", "edge": 0.12, "grain": 36,
            "spread": 0.85, "flame": 0.8, "smoke": 0.6, "shimmer": 3, "ash": 0.7,
            "brown": 0.6
        }
    }))
    .from_origin([0.95, 0.03])
}

fn moment(progress: f32, seconds: f32) -> Moment {
    Moment {
        size: SIZE,
        progress,
        seconds,
    }
}

/// The burn as it drew before it took fire, kept here to hold the burn
/// without fire to exactly that.
fn burn_before_fire(effect: Effect, point: [f32; 2], progress: f32, colour: [f32; 4]) -> [f32; 4] {
    let v = effect.read();
    let ember = [v[0], v[1], v[2]];
    let scorch = [v[3], v[4], v[5]];
    let (edge, grain) = (v[6], v[7]);
    let pixel = [point[0] * SIZE[0], point[1] * SIZE[1]];
    let n = noise(pixel.map(|p| p / grain)) * 0.65
        + noise(pixel.map(|p| p / (grain * 0.35) + 31.0)) * 0.35;
    let d = (1.0 - point[1].clamp(0.0, 1.0)) * 0.6 + n * 0.4;
    let front = (1.0 - progress) * (1.0 + edge + 0.01) - edge;
    if d < front {
        return [0.0; 4];
    }
    let e = (d - front) / edge;
    if e >= 1.0 {
        return colour;
    }
    let alpha = colour[3];
    let mut shown = [0.0; 4];
    for channel in 0..3 {
        let glow = mix(ember[channel], scorch[channel], smoothstep(0.0, 0.55, e));
        let own = if alpha > 0.0 {
            colour[channel] / alpha
        } else {
            0.0
        };
        shown[channel] = mix(glow, own, smoothstep(0.55, 1.0, e)) * alpha;
    }
    shown[3] = alpha;
    shown
}

#[test]
fn a_burn_written_without_fire_draws_and_writes_exactly_as_before() {
    let effect = burn();
    let written = serde_json::to_value(effect).expect("written");
    assert_eq!(
        written["parameters"]
            .as_object()
            .expect("parameters")
            .keys()
            .collect::<Vec<_>>(),
        ["edge", "ember", "grain", "scorch"],
        "a burn without fire writes only what it was written with"
    );
    assert_eq!(effect.margin(), None, "it draws no overlay");
    for progress in [0.9, 0.6, 0.3, 0.05] {
        for y in 0..60 {
            for x in 0..40 {
                let point = [x as f32 / 39.0, y as f32 / 59.0];
                assert_eq!(
                    effect.apply_at(point, moment(progress, 0.4), PAPER, |_| [0.0; 4]),
                    burn_before_fire(effect, point, progress, PAPER),
                    "{point:?} at {progress}"
                );
            }
        }
    }
    let unlit: Effect = serde_json::from_value(serde_json::json!({
        "name": "burn",
        "parameters": { "ember": "#ffb347", "scorch": "#3a2414", "edge": 0.12, "grain": 40,
            "spread": 0, "flame": 0, "smoke": 0, "shimmer": 0, "ash": 0, "brown": 0 }
    }))
    .expect("a burn with its fire written at nothing");
    assert_eq!(unlit, effect);
}

#[test]
fn a_fire_leaves_the_window_whole_at_the_start_and_takes_all_of_it_at_the_end() {
    let effect = fire();
    for seconds in [0.0, 0.3] {
        assert_endpoints((effect, seconds), endpoint_grid(30), |point, progress| {
            effect.apply_at(point, moment(progress, seconds), PAPER, |_| PAPER)
        });
    }
    for y in -20..30 {
        for x in 0..30 {
            let point = [x as f32 / 29.0, y as f32 / 29.0];
            assert_eq!(
                effect.overlay(point, moment(1.0, 0.0)),
                [0.0; 4],
                "{point:?}"
            );
        }
    }
}

#[test]
fn a_fire_spreads_from_its_origin_toasting_the_paper_ahead_of_a_white_hot_rim() {
    let effect = fire();
    let gone = |progress: f32, around: [f32; 2]| {
        (0..100)
            .filter(|index| {
                let point = [
                    around[0] + (index % 10) as f32 * 0.01 - 0.05,
                    around[1] + (index / 10) as f32 * 0.01,
                ];
                effect.apply_at(point, moment(progress, 0.0), PAPER, |_| PAPER)[3] == 0.0
            })
            .count()
    };
    assert!(gone(0.55, [0.9, 0.02]) > gone(0.55, [0.1, 0.85]));
    let mut toasted = false;
    let mut white_hot = false;
    for step in 0..400 {
        let point = [0.5, step as f32 / 399.0];
        let shown = effect.apply_at(point, moment(0.5, 0.0), PAPER, |_| PAPER);
        if shown[3] == 1.0 && shown[0] < PAPER[0] && shown[2] < PAPER[2] * 0.8 {
            toasted = true;
        }
        // Hotter than the ember colour itself (#ffa040): nearer white.
        if shown[3] == 1.0 && shown[0] > 0.97 && shown[1] > 0.7 && shown[2] > 0.3 {
            white_hot = true;
        }
    }
    assert!(toasted, "the paper browns ahead of the rim");
    assert!(white_hot, "the rim burns white-hot");
}

#[test]
fn a_fire_draws_flames_and_smoke_past_the_window_s_top_within_its_margin() {
    let effect = fire();
    let [left, top, right, bottom] = effect.margin().expect("a fire draws an overlay");
    assert!(top > 100.0 && top <= 256.0 && left > 0.0 && right > 0.0 && bottom == 0.0);
    let size = moment(0.6, 0.2).size;
    let mut above = 0;
    let mut beyond = 0;
    for y in -300..300 {
        for x in -60..460 {
            let point = [x as f32 / size[0], y as f32 / size[1]];
            let shown = effect.overlay(point, moment(0.6, 0.2));
            assert!(shown[3] <= 1.0 && shown[0] <= shown[3] + 1e-6, "{shown:?}");
            if shown[3] > 0.05 {
                if y < 0 {
                    above += 1;
                }
                if (y as f32) < -top || (x as f32) < -left || x as f32 > size[0] + right {
                    beyond += 1;
                }
            }
        }
    }
    assert!(
        above > 200,
        "flames and smoke reach past the top edge: {above}"
    );
    assert_eq!(beyond, 0, "nothing is drawn past the margin");
}

#[test]
fn a_fire_flickers_with_its_clock_and_wavers_the_paper_ahead_of_it() {
    let effect = fire();
    let differing = (0..2_000)
        .filter(|index| {
            let point = [(index % 50) as f32 / 49.0, (index / 50) as f32 / 40.0 - 0.3];
            effect.overlay(point, moment(0.5, 0.0)) != effect.overlay(point, moment(0.5, 0.25))
        })
        .count();
    assert!(differing > 50, "the flames move with time: {differing}");
    const ELSEWHERE: [f32; 4] = [0.1, 0.2, 0.3, 1.0];
    let shimmering = (0..400).any(|step| {
        let point = [0.3, step as f32 / 399.0];
        effect.apply_at(point, moment(0.5, 0.1), PAPER, |_| ELSEWHERE) == ELSEWHERE
    });
    assert!(shimmering, "no heat shimmer ahead of the front");
}

#[test]
fn only_burn_and_prism_take_an_origin() {
    let moved = burn().from_origin([0.25, 0.5]);
    assert_eq!(moved.values[14..16], [0.25, 0.5]);
    let prism_moved = prism_effect().from_origin([0.85, 0.1]);
    assert_eq!(prism_moved.values[14..16], [0.85, 0.1]);
    assert_eq!(wipe(0.0).from_origin([0.25, 0.5]), wipe(0.0));
    let refused = serde_json::from_value::<Effect>(serde_json::json!({
        "name": "burn",
        "parameters": { "ember": "#ffffff", "scorch": "#000000", "edge": 0.1, "grain": 40,
            "shimmer": 7 }
    }))
    .expect_err("too much shimmer")
    .to_string();
    assert!(refused.contains("outside 0 to 6"), "{refused}");
}

fn prism_effect() -> Effect {
    read(serde_json::json!({
        "name": "prism",
        "parameters": {
            "sapphire": "#3f7cff",
            "ruby": "#e84878",
            "gold": "#ffd566",
            "shard": 40,
            "dispersion": 10,
            "lead": 2.4,
            "glint": 0.9,
            "spread": 0.85
        }
    }))
    .from_origin([0.92, 0.05])
}

#[test]
fn prism_leaves_window_whole_at_1_gone_at_0_and_draws_shards_and_overlay() {
    let effect = prism_effect();
    let written = serde_json::to_value(effect).expect("written");
    let read_back: Effect = serde_json::from_value(written).expect("read back");
    assert_eq!(read_back.kind, Kind::Prism);
    for seconds in [0.0, 0.3] {
        assert_endpoints((effect, seconds), endpoint_grid(20), |point, progress| {
            effect.apply_at(point, moment(progress, seconds), PAPER, |_| PAPER)
        });
    }
    assert_eq!(Kind::Prism.slots(), 14);
    let [left, top, right, bottom] = effect.margin().expect("prism with glint draws overlay");
    assert!(left > 0.0 && top > 20.0 && right > 0.0 && bottom > 0.0);
    const ELSEWHERE: [f32; 4] = [0.1, 0.8, 0.2, 1.0];
    let mut dispersed = false;
    let mut dark_came = false;
    for step in 0..400 {
        let point = [0.5, step as f32 / 399.0];
        let shown = effect.apply_at(point, moment(0.55, 0.15), PAPER, |_| ELSEWHERE);
        if shown[3] > 0.5 && shown[1] > shown[0] {
            dispersed = true;
        }
        if shown[3] > 0.8 && shown[0] < 0.2 && shown[1] < 0.2 && shown[2] < 0.2 {
            dark_came = true;
        }
    }
    assert!(dispersed, "prism refracts through chromatic dispersion");
    assert!(dark_came, "prism draws dark leaded cames between shards");
    let size = moment(0.5, 0.2).size;
    let mut outside_lit = 0;
    let mut beyond_margin = 0;
    for y in -60..360 {
        for x in -40..440 {
            let point = [x as f32 / size[0], y as f32 / size[1]];
            assert_eq!(effect.overlay(point, moment(1.0, 0.2)), [0.0; 4]);
            assert_eq!(effect.overlay(point, moment(0.0, 0.2)), [0.0; 4]);
            let shown = effect.overlay(point, moment(0.5, 0.2));
            assert!(shown[3] <= 1.0 && shown[0] <= shown[3] + 1e-6);
            if shown[3] > 0.02 {
                if x < 0 || y < 0 || x as f32 > size[0] || y as f32 > size[1] {
                    outside_lit += 1;
                }
                if (x as f32) < -left
                    || (y as f32) < -top
                    || (x as f32) > size[0] + right
                    || (y as f32) > size[1] + bottom
                {
                    beyond_margin += 1;
                }
            }
        }
    }
    assert!(
        outside_lit > 20,
        "diamond shards reach past window edges: {outside_lit}"
    );
    assert_eq!(beyond_margin, 0, "nothing drawn past margin");
}

fn arriving() -> Vec<Effect> {
    vec![
        read(serde_json::json!({ "name": "hologram", "parameters": {
            "tint": "#5ee6ff", "bands": 6, "strength": 0.8, "edge": 24 } })),
        read(serde_json::json!({ "name": "slices", "parameters": {
            "height": 8, "spread": 0.6, "glow": "#9af4ff", "fringe": 20 } })),
        read(serde_json::json!({ "name": "glitch", "parameters": {
            "width": 32, "height": 12, "tint": "#ff3df0", "jitter": 0.7 } })),
        read(serde_json::json!({ "name": "materialise", "parameters": {
            "glow": "#c8fbff", "grain": 4, "edge": 0.3 } })),
    ]
}

fn fold() -> Effect {
    read(serde_json::json!({ "name": "fold", "parameters": {
        "across": 3, "down": 2, "shade": 0.4, "crease": "#7a6a55" } }))
}

#[test]
fn every_new_effect_takes_the_window_away_at_0_and_leaves_it_whole_at_1() {
    for effect in arriving() {
        let mut part_way = false;
        let centres = (0..24)
            .flat_map(|y| (0..24).map(move |x| [(x as f32 + 0.5) / 24.0, (y as f32 + 0.5) / 24.0]));
        assert_endpoints(effect, centres.clone(), |point, progress| {
            effect.apply(point, SIZE, progress, PAPER)
        });
        for point in centres {
            let middle = effect.apply(point, SIZE, 0.5, PAPER);
            part_way |= middle != PAPER && middle != [0.0; 4];
        }
        assert!(part_way, "{effect:?} draws something of its own on the way");
    }
}

#[test]
fn a_fold_shades_its_panels_and_draws_its_creases_until_the_sheet_lies_flat() {
    let effect = fold();
    let size = [600.0, 400.0];
    assert_eq!(effect.apply([0.3, 0.3], size, 1.0, PAPER), PAPER);
    let left = effect.apply([1.0 / 6.0, 0.25], size, 0.0, PAPER);
    let middle = effect.apply([0.5, 0.25], size, 0.0, PAPER);
    assert!(left[0] < PAPER[0] && middle[0] < PAPER[0]);
    let crease = effect.apply([1.0 / 3.0, 0.25], size, 0.0, PAPER);
    assert!((crease[0] - 0.4784).abs() < 0.1, "{crease:?}");
    assert_eq!(left[3], PAPER[3]);
}

#[test]
fn the_new_effects_take_at_most_a_morph_s_slots_and_burn_and_wipe_more() {
    for effect in arriving().into_iter().chain([fold()]) {
        assert!(effect.kind.slots() <= MORPH_SLOTS, "{effect:?}");
    }
    assert_eq!((Kind::Burn.slots(), Kind::Wipe.slots()), (14, 7));
}

#[test]
fn a_morph_s_progress_says_whether_it_holds_and_how_far_its_pose_stands() {
    for holding in [true, false] {
        for shown in [0.0, 0.25, 0.5, 1.0] {
            let progress = morph_progress(holding, shown);
            let (decoded_holding, decoded) = morph_decoded(progress);
            assert_eq!(decoded_holding, holding, "{holding} {shown}");
            assert!(
                (decoded - shown).abs() < 1e-5,
                "{holding} {shown} {decoded}"
            );
            // The broker carries it in thousandths.
            let carried = (progress * 1_000.0).round() / 1_000.0;
            assert_eq!(morph_decoded(carried).0, holding);
        }
    }
}

#[test]
fn a_morph_crops_to_where_the_window_stood_while_it_holds_and_widens_as_it_travels() {
    let reach = [0.5, 0.6];
    let stagger = [0.0, 0.5];
    let holding = morph_progress(true, 0.5);
    let eval = |point, progress| morph_apply(None, stagger, reach, point, SIZE, progress, PAPER);
    assert_eq!(eval([0.4, 0.5], holding), PAPER);
    assert_eq!(eval([0.7, 0.5], holding), [0.0; 4]);
    let half = morph_progress(false, 0.5);
    assert_eq!(eval([0.74, 0.1], half), PAPER);
    assert_eq!(eval([0.76, 0.1], half), [0.0; 4]);
    assert_eq!(eval([0.1, 0.65], half), [0.0; 4]);
    let arrived = morph_progress(false, 1.0);
    assert_eq!(eval([0.99, 0.99], arrived), PAPER);
    assert_eq!(eval([1.01, 0.5], arrived), [0.0; 4]);
    let effect = fold();
    assert_eq!(
        morph_apply(
            Some(effect),
            stagger,
            [1.0, 1.0],
            [0.5, 0.25],
            SIZE,
            holding,
            PAPER
        ),
        effect.apply([0.5, 0.25], SIZE, 0.5, PAPER)
    );
    assert!(morph_source(Some(effect), stagger).contains("seeddesk_window_shown"));
    assert!(morph_source(None, stagger).contains("seeddesk_window_uncropped"));
}

#[test]
fn a_cropped_effect_draws_nothing_outside_its_frame() {
    assert_eq!(cropped([0.5, 0.5], PAPER), PAPER);
    assert_eq!(cropped([1.2, 0.5], PAPER), [0.0; 4]);
    assert_eq!(cropped([0.5, -0.1], PAPER), [0.0; 4]);
    assert!(burn()
        .cropped_source()
        .contains("seeddesk_window_uncropped"));
    assert!(crop_source().contains("seeddesk_window_effect"));
}
