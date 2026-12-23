use super::super::super::tests::{assert_err_contains, choosing, mutate_published, shipped_themes};
use super::super::super::{Published, Theme};
use super::super::{Reaction, Reactions};
use super::*;
use serde_json::{json, Value};

/// Paper's file with these reactions in place of its own.
fn paper_with(reactions: Value) -> Result<Theme, String> {
    let paper = shipped_themes()
        .into_iter()
        .find(|theme| theme.name == "paper")
        .expect("Paper ships");
    let mut written = serde_json::to_value(&paper).expect("a theme writes down");
    written["reactions"] = reactions;
    Theme::parse(&written.to_string())
}

fn merged(recipe: Value) -> Result<Theme, String> {
    paper_with(json!({ "mutator": { "merged": { "duration_ms": 900, "recipe": recipe } } }))
}

fn arriving(recipe: Value) -> Result<Theme, String> {
    paper_with(json!({ "notification": { "duration_ms": 900, "recipe": recipe } }))
}

fn step(draw: Value) -> Value {
    json!({ "steps": [{ "draw": [draw] }] })
}

fn wide(width: Value) -> Value {
    step(json!({ "fill": { "area": { "width": width }, "color": "main" } }))
}

fn tinted(color: Value) -> Value {
    step(json!({ "fill": { "color": color } }))
}

#[test]
fn a_reaction_and_a_personality_each_need_their_recipe() {
    let recipe = tinted(json!({ "fade": ["main", { "sub": [0.5, "progress"] }] }));
    let theme = merged(recipe.clone()).expect("a recipe reads");
    let reaction = theme.reactions.mutator.merged.expect("it reacts");
    // Nothing is written that the theme did not write.
    let written = json!({ "duration_ms": 900, "recipe": recipe });
    assert_eq!(
        serde_json::to_value(&reaction).expect("it writes down"),
        written
    );
    let read: Reaction = serde_json::from_value(written.clone()).expect("it reads");
    assert_eq!(read, reaction);

    assert_err_contains(
        paper_with(json!({ "mutator": { "merged": { "duration_ms": 900 } } })),
        &["recipe"],
    );
    assert_err_contains(
        paper_with(json!({ "notification": { "duration_ms": 900 } })),
        &["recipe"],
    );
}

#[test]
fn a_mistake_in_a_recipe_is_named() {
    let dot = json!({ "fill": { "color": "main" } });
    for (recipe, told) in [
        (wide(json!("wdith")), "wdith"),
        (wide(json!({ "fase": {} })), "fase"),
        (wide(json!({ "phase": { "form": 1 } })), "form"),
        (wide(json!(true)), "a number or an operation"),
        (
            wide(json!({ "value": "nowhere" })),
            "\"nowhere\" before naming it",
        ),
        (wide(json!("index")), "outside a repeated step"),
        (wide(json!("caret_left")), "uses the caret"),
        (wide(json!({ "add": [] })), "over nothing"),
        (wide(json!(70000)), "holds the number 70000"),
        (wide(json!(1e39)), "holds the number inf"),
        (
            wide(json!({ "choose": { "when": [], "then": 1, "or": 2 } })),
            "without a condition",
        ),
        (tinted(json!("sky")), "sky"),
        (tinted(json!("ink")), "in a reaction"),
        (tinted(json!({ "literal": "red" })), "is not a colour"),
        (step(json!({ "stamp": {} })), "stamp"),
        (
            step(json!({ "box": {} })),
            "without a fill, an edge or a glow",
        ),
        (
            step(
                json!({ "word": { "text": "Enter your password", "size": 12, "line_height": 16,
                "color": "main" } }),
            ),
            "unknown field `text`",
        ),
        (
            step(json!({ "polygon": { "points": [[0, 0], [1, 1]], "color": "main" } })),
            "fewer than 3 points",
        ),
        (
            step(
                json!({ "box": { "fill": { "radial": { "center": [0.5, 0.5], "radius": 0,
                "colors": ["main", "main"] } } } }),
            ),
            "without a radius",
        ),
        (
            step(
                json!({ "box": { "fill": { "linear": { "from": [0, 0], "to": [99, 0],
                "colors": ["main", "main"] } } } }),
            ),
            "past 8 times its box",
        ),
        (json!({ "steps": [] }), "has no steps"),
        (json!({ "steps": [{ "draw": [] }] }), "drawing nothing"),
        (json!({ "steps": [{ "draw": [dot], "loop": 3 }] }), "loop"),
        (
            json!({ "steps": [{ "draw": [dot], "repeat": 65 }] }),
            "repeats a step 65 times",
        ),
        (
            json!({ "steps": [{ "draw": [dot], "repeat": 0 }] }),
            "repeats a step 0 times",
        ),
        (
            json!({ "values": [{ "name": "A b", "is": 1 }], "steps": [{ "draw": [dot] }] }),
            "lowercase letters",
        ),
        (
            json!({ "values": [{ "name": "a", "is": 1 }, { "name": "a", "is": 2 }],
                "steps": [{ "draw": [dot] }] }),
            "names the value \"a\" twice",
        ),
        // A step's values are its own.
        (
            json!({ "steps": [
                { "values": [{ "name": "a", "is": 1 }], "draw": [dot] },
                { "draw": [{ "fill": { "area": { "left": { "value": "a" } },
                    "color": "main" } }] },
            ]}),
            "\"a\" before naming it",
        ),
    ] {
        assert_err_contains(merged(recipe), &[told]);
    }
    assert_err_contains(
        merged(json!({ "steps": [] })),
        &[
            "cannot react",
            "its Mutator merged reaction has a recipe that",
        ],
    );
}

#[test]
fn a_card_is_drawn_only_from_what_each_part_of_it_has() {
    let fill = |width: Value, color: &str| json!([{ "draw": [{ "fill": { "area": { "width": width }, "color": color } }] }]);
    for (recipe, told) in [
        (json!({}), "has no steps"),
        (
            json!({ "inside": fill(json!("progress"), "ink") }),
            "(in `inside`)",
        ),
        (
            json!({ "values": [{ "name": "far", "is": { "mul": ["progress", 4] } }],
                "inside": fill(json!({ "value": "far" }), "ink") }),
            "moves what stands still",
        ),
        (
            json!({ "over": fill(json!({ "scatter": 1 }), "ink") }),
            "only `under` is",
        ),
        (
            json!({ "over": fill(json!(4), "event") }),
            "use `accent` or `ink`",
        ),
        (
            json!({ "under": fill(json!("letters"), "ink") }),
            "a reaction's word",
        ),
        (
            json!({ "over": fill(json!("caret_left"), "ink") }),
            "without a `reveal`",
        ),
        (
            json!({ "under": fill(json!("caret_left"), "ink"), "reveal": {} }),
            "uses the caret",
        ),
        (
            json!({ "over": [{ "draw": [{ "word": { "size": 9, "line_height": 9,
                "color": "ink" } }] }] }),
            "a reaction's word",
        ),
    ] {
        assert_err_contains(arriving(recipe), &["notification personality", told]);
    }
    arriving(json!({
        "inside": fill(json!(4), "accent"),
        "under": fill(json!({ "scatter": 1 }), "main"),
        "over": fill(json!("caret_height"), "ground"),
        "reveal": { "to": 0.8 },
    }))
    .expect("each part has what it uses");
}

#[test]
fn a_recipe_past_a_limit_is_refused() {
    let many = |one: Value, count: usize| Value::Array(vec![one; count]);
    let dot = json!({ "fill": { "color": "main" } });
    let plain = json!({ "draw": [dot] });
    let values = |count: usize| -> Value {
        (0..count)
            .map(|index| json!({ "name": format!("v{index}"), "is": 1 }))
            .collect()
    };
    let deep = |depth: usize| (0..depth).fold(json!(1), |inner, _| json!({ "abs": inner }));
    // Seven numbers in each of eight sums, and the sums, in every one of eight drawings.
    let heavy = json!({ "add": many(json!({ "add": many(json!(1), 7) }), 8) });
    let heavy = json!({ "fill": { "area": { "width": heavy }, "color": "main" } });
    for (recipe, told) in [
        (
            json!({ "steps": many(plain.clone(), MAX_STEPS + 1) }),
            "at most 32",
        ),
        (
            json!({ "steps": [{ "draw": many(dot.clone(), MAX_STEP_DRAWS + 1) }] }),
            "at most 8",
        ),
        (
            json!({ "steps": [{ "draw": [dot],
                "when": many(json!({ "less": [0, 1] }), MAX_CONDITIONS + 1) }] }),
            "at most 4",
        ),
        (
            json!({ "values": values(MAX_VALUES + 1), "steps": [plain] }),
            "at most 32",
        ),
        (
            json!({ "steps": [{ "values": values(MAX_STEP_VALUES + 1), "draw": [dot] }] }),
            "at most 16",
        ),
        (
            wide(json!({ "add": many(json!(1), MAX_PARTS + 1) })),
            "at most 8",
        ),
        (
            tinted(json!({ "pick": { "of": many(json!("main"), MAX_PARTS + 1), "by": 0 } })),
            "at most 8",
        ),
        (
            step(
                json!({ "polygon": { "points": many(json!([0, 0]), MAX_POINTS + 1),
                "color": "main" } }),
            ),
            "at most 32",
        ),
        (wide(deep(MAX_DEPTH)), "more than 16 levels of arithmetic"),
        (
            json!({ "steps": many(json!({ "draw": many(heavy, 8) }), 2) }),
            "more than 1024 numbers and colours",
        ),
    ] {
        assert_err_contains(merged(recipe), &[told]);
    }
    merged(wide(deep(MAX_DEPTH - 1))).expect("as deep as it may be");
    // The parts of a personality share one limit.
    assert_err_contains(
        arriving(json!({ "inside": many(json!({ "draw": [{ "fill": {
            "area": { "height": 2 }, "color": "ink" } }] }), 20),
            "over": many(plain, 20) })),
        &["more than 32 steps"],
    );
}

/// Lit and dark `times` over, the whole box at once.
fn strobe(times: u32) -> Value {
    json!({ "fade": ["main", { "max": [
        { "sin": { "mul": ["progress", { "mul": [2, "pi"] }, times] } }, 0] }] })
}

fn lasting(duration_ms: u32, pulses: u32, recipe: &Value) -> Result<Theme, String> {
    paper_with(json!({ "mutator": { "gate_failed": {
        "duration_ms": duration_ms, "pulses": pulses, "recipe": recipe } } }))
}

#[test]
fn nothing_written_flashes_more_than_three_times_a_second() {
    let told = "gate_failed reaction has a recipe that flashes more than three times a second";
    lasting(1_000, 1, &tinted(strobe(3))).expect("three flashes in a second");
    lasting(2_000, 1, &tinted(strobe(5))).expect("five in two");
    assert_err_contains(lasting(1_000, 1, &tinted(strobe(5))), &[told]);
    assert_err_contains(lasting(2_000, 1, &tinted(strobe(9))), &[told]);
    // Keeping time with the moments looked at hides nothing.
    for times in [60, 125, 250, 1_000] {
        assert_err_contains(lasting(1_000, 1, &tinted(strobe(times))), &[told]);
    }
    // Nor do pulses of their own hide what flashes within each.
    lasting(1_020, 3, &tinted(strobe(1))).expect("one flash a pulse");
    assert_err_contains(lasting(1_020, 3, &tinted(strobe(2))), &[told]);

    // Dark on light counts as light on dark does.
    let dark = json!({ "steps": [{
        "when": [{ "less": [{ "mod": [{ "floor": { "mul": ["progress", 16] } }, 2] }, 1] }],
        "draw": [{ "fill": { "color": { "literal": "#000000" } } }],
    }]});
    assert_err_contains(lasting(1_000, 1, &dark), &[told]);

    // Many steps each flashing once flash together.
    let staggered = json!({ "steps": [{
        "repeat": 8,
        "values": [{ "name": "at", "is": { "sub": [{ "mul": ["progress", 8] }, "index"] } }],
        "when": [{ "at_most": [0, { "value": "at" }] }, { "less": [{ "value": "at" }, 0.5] }],
        "draw": [{ "fill": { "color": "main" } }],
    }]});
    assert_err_contains(lasting(1_000, 1, &staggered), &[told]);

    // Stripes crossing the box flash everywhere they pass.
    let stripes = json!({ "steps": [{
        "repeat": 12,
        "draw": [{ "fill": {
            "area": {
                "left": { "mul": ["width", { "sub": [
                    { "mul": ["progress", 2] }, { "div": ["index", 6] }] }] },
                "width": { "div": ["width", 12] },
                "clip": true,
            },
            "color": "main",
        }}],
    }]});
    assert_err_contains(lasting(1_000, 1, &stripes), &[told]);

    // A caret blinking in a corner is too small to harm anybody.
    let small = json!({ "steps": [{ "draw": [{ "fill": {
        "area": { "width": 8, "height": 16 }, "color": strobe(8) } }] }] });
    lasting(1_000, 1, &small).expect("a small light");

    assert_err_contains(
        arriving(json!({ "over": [{ "draw": [{ "fill": { "color": strobe(9) } }] }] })),
        &["its notification personality has a recipe that flashes"],
    );
}

#[test]
fn a_published_recipe_this_build_cannot_read_is_left_out_alone() {
    let published = Published::of(&choosing("paper").preferences);
    let recipe = tinted(json!({ "fade": ["main", "progress"] }));
    let read = mutate_published(&published, |document| {
        let reactions = &mut document["theme"]["reactions"];
        reactions["mutator"]["merged"] = json!({ "duration_ms": 900, "recipe": recipe });
        reactions["mutator"]["question"] =
            json!({ "duration_ms": 900, "recipe": wide(json!("newer")) });
        reactions["mutator"]["flaky"] = json!({ "duration_ms": 900, "recipe": tinted(strobe(20)) });
        reactions["desktop"]["volume"] =
            json!({ "duration_ms": 900, "recipe": { "steps": vec![json!({ "draw": [] }); 99] } });
        reactions["notification"] =
            json!({ "duration_ms": 900, "recipe": { "inside": [], "beside": [] } });
    })
    .expect("the theme still reads");
    let (reactions, paper) = (read.theme.reactions, published.theme.reactions);
    assert_eq!(
        reactions.mutator.merged.map(|one| one.duration_ms),
        Some(900)
    );
    assert_eq!(reactions.mutator.question, None);
    assert_eq!(reactions.mutator.flaky, None);
    assert_eq!(reactions.desktop.volume, None);
    assert_eq!(reactions.notification, None);
    assert_eq!(reactions.mutator.gate_passed, paper.mutator.gate_passed);
    assert_eq!(reactions.desktop.screenshot, paper.desktop.screenshot);
}

#[test]
fn reading_survives_whatever_a_published_theme_holds() {
    let deep = (0..120).fold(json!(1), |inner, _| json!({ "abs": inner }));
    for recipe in [
        json!(null),
        json!(7),
        json!([]),
        json!({ "steps": {} }),
        wide(deep),
        wide(json!({ "progress": 3 })),
    ] {
        let read = Reactions::readable(&json!({
            "mutator": { "merged": { "duration_ms": 900, "recipe": recipe } },
            "notification": { "duration_ms": 900, "recipe": { "reveal": {} } },
        }));
        assert_eq!(read.mutator.merged, None, "{recipe}");
        assert!(read.notification.is_some());
    }
}

#[test]
fn a_reveal_only_ever_goes_on() {
    for (reveal, told) in [
        (json!({ "from": 0.5, "to": 0.5 }), "does not run on"),
        (json!({ "from": 0.8, "to": 0.2 }), "does not run on"),
        (json!({ "from": -0.1 }), "does not run on"),
        (json!({ "to": 1.5 }), "does not run on"),
        (json!({ "ease": "ease_out_back" }), "cover words again"),
        (json!({ "shown": "progress" }), "unknown field `shown`"),
        (json!({ "to": { "sin": "progress" } }), "invalid type"),
    ] {
        assert_err_contains(arriving(json!({ "reveal": reveal })), &[told]);
    }
    for reveal in [
        json!({}),
        json!({ "from": 0.2, "to": 0.9, "ease": "smooth" }),
    ] {
        arriving(json!({ "reveal": reveal })).expect("it runs on");
    }
}

/// On and off, changing `times` in a play.
fn every_other(times: u32) -> Value {
    json!({ "less": [{ "mod": [{ "floor": { "mul": ["progress", times] } }, 2] }, 1] })
}

const FLASHES: &str = "flashes more than three times a second";

#[test]
fn light_behind_a_box_one_can_see_through_flashes_as_the_box_would() {
    let glow = json!({ "blur": 0, "color": strobe(8) });
    for draw in [
        json!({ "glow": { "glow": glow } }),
        json!({ "box": { "glow": glow } }),
        json!({ "box": { "fill": { "solid": { "literal": "#00000000" } }, "glow": glow } }),
        json!({ "box": { "fill": { "solid": { "literal": "#00000080" } }, "glow": glow } }),
        json!({ "box": { "edge": { "width": 1, "color": { "literal": "#000000" } },
            "glow": glow } }),
    ] {
        assert_err_contains(lasting(1_000, 1, &step(draw)), &[FLASHES]);
    }
}

#[test]
fn nothing_flashes_unseen_beside_its_box() {
    for area in [
        json!({ "left": { "add": ["width", 18] }, "top": -50, "width": 100, "height": 160 }),
        json!({ "left": -120, "top": -50, "width": 100, "height": 160 }),
        json!({ "left": 0, "top": -58, "height": 40 }),
        json!({ "left": 0, "top": { "add": ["height", 18] }, "height": 40 }),
    ] {
        let recipe = step(json!({ "fill": { "area": area, "color": strobe(8) } }));
        assert_err_contains(lasting(1_000, 1, &recipe), &[FLASHES]);
    }
    // Nor under a card: at its sides, beside them, or where the card lies.
    for area in [
        json!({ "left": -20, "width": 60, "top": -48, "height": 192 }),
        json!({ "left": { "sub": ["width", 40] }, "width": 60, "top": -48, "height": 192 }),
        json!({ "left": { "add": ["width", 10] }, "width": 80 }),
        json!({}),
    ] {
        let recipe = json!({ "under": [{ "draw": [
            { "fill": { "area": area, "color": strobe(8) } }] }] });
        assert_err_contains(arriving(recipe), &[FLASHES]);
    }
}

#[test]
fn shapes_are_looked_at_where_they_are_drawn() {
    // Two gradients, each the other turned about, are as bright as each other as a whole.
    let half = |colors: Value, when: Value| {
        json!({ "when": [when], "draw": [{ "box": { "fill": { "linear": {
            "from": [0, 0], "to": [1, 0], "colors": colors } } } }] })
    };
    let (clear, lit) = (json!({ "literal": "#00000000" }), json!("main"));
    let turning = json!({ "steps": [
        half(json!([clear, lit]), every_other(20)),
        half(json!([lit, clear]), json!({ "at_most": [1, { "mod": [{ "floor": {
            "mul": ["progress", 20] } }, 2] }] })),
    ]});
    assert_err_contains(lasting(1_000, 1, &turning), &[FLASHES]);
    let round = step(
        json!({ "box": { "fill": { "radial": { "center": [0.5, 0.5], "radius": 1.0,
        "colors": [strobe(8), clear] } } } }),
    );
    assert_err_contains(lasting(1_000, 1, &round), &[FLASHES]);

    // The two halves of a bow tie run round opposite ways.
    let tie = step(json!({ "polygon": {
        "points": [[0, 0], ["width", "height"], ["width", 0], [0, "height"]],
        "color": strobe(8) } }));
    assert_err_contains(lasting(1_000, 1, &tie), &[FLASHES]);

    let slash = step(json!({ "line": { "from": [0, { "div": ["height", 2] }],
        "to": ["width", { "div": ["height", 2] }], "width": 32, "color": strobe(8) } }));
    assert_err_contains(lasting(1_000, 1, &slash), &[FLASHES]);
}

#[test]
fn a_short_play_is_looked_at_closely() {
    for duration_ms in [1, 16, 40, 48, 100] {
        let recipe = tinted(strobe(6));
        assert_err_contains(lasting(duration_ms, 1, &recipe), &[FLASHES]);
        lasting(duration_ms, 1, &tinted(strobe(1))).expect("one flash");
    }
}

#[test]
fn a_recipe_cannot_hide_its_flashes_by_where_it_is_drawn() {
    let gated = |gate: Value| {
        json!({ "steps": [{ "when": [gate, every_other(20)],
            "draw": [{ "fill": { "color": "main" } }] }] })
    };
    for gate in [
        json!({ "less": [1, "unit"] }),
        json!({ "less": ["unit", 2] }),
        json!({ "less": ["letters", 1] }),
        json!({ "less": [0, "letters"] }),
        json!({ "less": [1000, "width"] }),
    ] {
        assert_err_contains(lasting(1_000, 1, &gated(gate)), &[FLASHES]);
    }
    // Where the box stands is nothing a recipe can read.
    for place in ["left", "top", "right", "bottom"] {
        let gate = json!({ "less": [0, place] });
        assert_err_contains(lasting(1_000, 1, &gated(gate)), &[place]);
    }
}

#[test]
fn a_saturated_red_flashes_however_dark_it_is() {
    // Always covered, so that the change is from one colour to the other alone.
    let between = |color: &str| {
        json!({ "steps": [
            { "draw": [{ "fill": { "color": { "literal": "#000000" } } }] },
            { "when": [every_other(16)],
                "draw": [{ "fill": { "color": { "literal": color } } }] },
        ]})
    };
    assert_err_contains(lasting(1_000, 1, &between("#a00000")), &[FLASHES]);
    for color in ["#0000a0", "#303030"] {
        lasting(1_000, 1, &between(color)).expect("too dark a change to harm");
    }
}

#[test]
fn a_recipe_costing_too_much_to_look_at_is_refused() {
    let sum = json!({ "add": vec![json!({ "sin": "progress" }); 8] });
    let sums = json!({ "add": vec![sum; 8] });
    let busy = json!({ "steps": [{ "repeat": 64,
        "values": [{ "name": "sum", "is": sums }],
        "draw": [{ "fill": { "area": { "width": { "value": "sum" } }, "color": "main" } }] }] });
    assert_err_contains(lasting(2_000, 1, &busy), &["draws too much"]);
    let dots = json!({ "steps": [{ "repeat": 64, "draw": [
        { "fill": { "area": { "width": 1, "height": 1 }, "color": "main" } },
        { "fill": { "area": { "width": 1, "height": 1 }, "color": "main" } },
    ]}]});
    assert_err_contains(lasting(2_000, 1, &dots), &["draws too much"]);
}

#[test]
fn neither_side_of_a_card_hides_what_flashes_on_the_other() {
    let white = json!({ "literal": "#ffffff" });
    let fill = |color: &Value| json!([{ "draw": [{ "fill": { "color": color } }] }]);
    let blinking = |when: Value| {
        json!([{ "when": [when],
        "draw": [{ "fill": { "color": white } }] }])
    };
    let lit = every_other(40);
    let dark = json!({ "at_most": [1, { "mod": [{ "floor": { "mul": ["progress", 40] } }, 2] }] });
    let told = ["notification personality has a recipe that", FLASHES];
    // Steady light on one side, the same light going on and off on the other.
    for (under, over) in [
        (fill(&white), blinking(lit.clone())),
        (blinking(lit.clone()), fill(&white)),
        // Each lit while the other is dark.
        (blinking(lit.clone()), blinking(dark)),
    ] {
        assert_err_contains(arriving(json!({ "under": under, "over": over })), &told);
    }
    // Two flashes on either side are four beside the card.
    let twice = |shift: f64| {
        let at = json!({ "mod": [{ "add": ["progress", shift] }, 0.5] });
        json!([{ "when": [{ "less": [at, 0.1] }], "draw": [{ "fill": {
            "area": { "left": { "add": ["width", 4] }, "top": -40, "width": 110, "height": 170 },
            "color": white } }] }])
    };
    arriving(json!({ "under": twice(0.0) })).expect("two flashes");
    arriving(json!({ "over": twice(0.25) })).expect("two flashes");
    assert_err_contains(
        arriving(json!({ "under": twice(0.0), "over": twice(0.25) })),
        &told,
    );
    // What is steady on both sides, or comes and goes once, is nobody's harm.
    arriving(json!({ "under": fill(&strobe(1)), "over": fill(&white) })).expect("one flash");
}
