//! Holds what a theme's reaction and personality recipes draw against the box they decorate and
//! against the budget of a frame.

use super::super::super::theme::reactions::{
    Personality, PersonalityRecipe, Reaction, ReactionRecipe,
};
use super::super::super::theme::sounds::Sound;
use super::super::super::theme::{Color, FaceRole, TextStyle};
use super::super::super::{adopt, current};
use super::super::tests::AdoptedGuard;
use super::super::{
    Align, Area, Corners, Fill, Glow, Icon, Image, Painter, Part, Point, Shaped, Text,
};
use super::recipe::{self, lit, Reach, MAX_CALLS, MAX_EVALUATED, MAX_LAYERS};
use super::{
    draw, personality_inside, personality_over, personality_under, Card, Inks, Line, Placed, Shown,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Every call that paints, with all it was given and the part it painted.
#[derive(Clone, Debug, PartialEq)]
enum Call {
    Fill(Part, Area, Color),
    Shaped(Part, Shaped),
    Gradient(Part, Area, Corners, Fill),
    Glow(Part, Area, Corners, Glow),
    Outline(Part, Area, i32, Color),
    Backdrop(Part, Area, Corners, f32, Color),
    Stroke(Part, Point, Point, f32, Color),
    Polygon(Part, Vec<Point>, Color),
    Text(Part, Area, String, TextStyle, Color, Align, FaceRole),
    Image(Part, Area),
    Icon(Part, Area, Icon, Color),
}

struct Calls {
    unit: i32,
    part: Part,
    made: Vec<Call>,
}

impl Painter for Calls {
    fn part(&mut self, part: Part) {
        self.part = part;
    }
    fn unit(&self) -> i32 {
        self.unit
    }
    fn fill(&mut self, area: Area, color: Color) {
        self.made.push(Call::Fill(self.part, area, color));
    }
    fn shaped(&mut self, shaped: &Shaped) {
        self.made.push(Call::Shaped(self.part, *shaped));
    }
    fn gradient(&mut self, area: Area, corners: Corners, fill: Fill) {
        self.made
            .push(Call::Gradient(self.part, area, corners, fill));
    }
    fn glow(&mut self, area: Area, corners: Corners, glow: Glow) {
        self.made.push(Call::Glow(self.part, area, corners, glow));
    }
    fn outline(&mut self, area: Area, thickness: i32, color: Color) {
        self.made
            .push(Call::Outline(self.part, area, thickness, color));
    }
    fn backdrop(&mut self, area: Area, corners: Corners, blur: f32, tint: Color) {
        self.made
            .push(Call::Backdrop(self.part, area, corners, blur, tint));
    }
    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
        self.made
            .push(Call::Stroke(self.part, from, to, width, color));
    }
    fn polygon(&mut self, points: &[Point], color: Color) {
        self.made
            .push(Call::Polygon(self.part, points.to_vec(), color));
    }
    fn text(&mut self, area: Area, text: &Text<'_>) {
        self.made.push(Call::Text(
            self.part,
            area,
            text.text.to_owned(),
            text.style,
            text.color,
            text.align,
            text.face,
        ));
    }
    fn image(&mut self, area: Area, _: &Image<'_>) {
        self.made.push(Call::Image(self.part, area));
    }
    fn icon(&mut self, area: Area, icon: Icon, color: Color) {
        self.made.push(Call::Icon(self.part, area, icon, color));
    }
}

fn called(unit: i32, draw: impl FnOnce(&mut Calls)) -> Vec<Call> {
    let mut calls = Calls {
        unit,
        part: Part::default(),
        made: Vec::new(),
    };
    draw(&mut calls);
    calls.made
}

const EVENT: Color = Color::rgb(0, 208, 241);
const INKS: Inks = Inks {
    accent: EVENT,
    ink: Color::rgba(244, 251, 255, 240),
};
const UNITS: [i32; 3] = [1, 2, 3];
/// A row of a list, a square, a whole display, a bar's small group, one off the top left and slivers.
const AREAS: [Area; 8] = [
    Area::new(100, 200, 240, 60),
    Area::new(13, 7, 301, 43),
    Area::new(-40, -25, 97, 97),
    Area::new(0, 0, 3840, 2160),
    Area::new(1791, 3, 64, 28),
    Area::new(5, 5, 24, 11),
    Area::new(-300, 900, 3, 400),
    Area::new(40, 40, 1, 1),
];

/// Lines of words as a card sets them, clear of its edges by a dozen logical pixels.
fn lines(area: Area, unit: i32, widths: &[i32]) -> Vec<Line> {
    widths
        .iter()
        .enumerate()
        .map(|(index, width)| Line {
            area: Area::new(
                area.x + 12 * unit,
                area.y + (12 + 20 * index as i32) * unit,
                200 * unit,
                16 * unit,
            ),
            width: *width,
        })
        .collect()
}

fn with_steps(steps: Value) -> Reaction {
    with_recipe(json!({ "steps": steps }))
}

/// A reaction as it is read, whatever validation says of it.
fn with_recipe(recipe: Value) -> Reaction {
    let recipe: ReactionRecipe = serde_json::from_value(recipe).expect("a recipe reads");
    Reaction {
        duration_ms: 1_000,
        pulses: 1,
        colours: Vec::new(),
        recipe: Arc::new(recipe),
    }
}

fn with_personality(recipe: Value) -> Personality {
    let recipe: PersonalityRecipe = serde_json::from_value(recipe).expect("a recipe reads");
    Personality {
        duration_ms: 1_000,
        colours: Vec::new(),
        sound: Sound::Silent,
        recipe: Arc::new(recipe),
    }
}

/// One frame of a recipe, without asking first whether it flashes.
fn drawn(reaction: &Reaction, area: Area) -> Vec<Call> {
    drawn_at(1, reaction, area)
}

fn drawn_at(unit: i32, reaction: &Reaction, area: Area) -> Vec<Call> {
    let recipe = &reaction.recipe;
    called(unit, |painter| {
        let (mut painter, area) = Placed::at(painter, area);
        let shown = Shown {
            area,
            corners: Corners::SQUARE,
            fallback: EVENT,
            word: "APPROVED",
            seed: 7,
        };
        recipe::reaction(&mut painter, recipe, reaction, &shown, 0.4);
    })
}

/// One frame as a surface asks for it.
fn asked(unit: i32, reaction: &Reaction, area: Area, seed: u64) -> Vec<Call> {
    called(unit, |painter| {
        draw(
            painter,
            reaction,
            area,
            Corners::SQUARE,
            400_000,
            EVENT,
            "APPROVED",
            seed,
        );
    })
}

const ROW: Area = AREAS[0];

/// What one call paints or lights.
fn painted(call: &Call) -> Area {
    match call {
        Call::Shaped(_, shaped) => shaped
            .glow
            .as_ref()
            .map_or(shaped.area, |glow| lit(shaped.area, glow, 1)),
        Call::Glow(_, area, _, glow) => lit(*area, glow, 1),
        Call::Fill(_, area, _) | Call::Text(_, area, ..) => *area,
        Call::Stroke(_, from, to, width, _) => {
            super::recipe::around(&[*from, *to], *width).expect("two points")
        }
        Call::Polygon(_, points, _) => super::recipe::around(points, 0.0).expect("points"),
        other => panic!("a recipe never asks for {other:?}"),
    }
}

#[test]
fn nothing_is_drawn_far_from_what_it_decorates() {
    let far = json!({
        "left": -9000, "top": -5000, "width": 60000, "height": 60000,
    });
    let glow = json!({
        "blur": 60000, "spread": 60000, "offset": [-60000, 60000], "color": "main",
    });
    for (draw, outlined) in [
        (json!({ "fill": { "area": far, "color": "main" } }), false),
        (
            json!({ "box": { "area": far, "fill": { "solid": "main" }, "glow": glow } }),
            false,
        ),
        (
            json!({ "box": { "area": far, "edge": { "width": 60000, "color": "main" },
                "glow": glow } }),
            true,
        ),
        (json!({ "glow": { "area": far, "glow": glow } }), false),
        (
            json!({ "word": { "area": far, "size": 60000, "line_height": 60000,
                "color": "main" } }),
            false,
        ),
        (
            json!({ "line": { "from": [0, 0], "to": ["width", 0], "width": 60000,
                "color": "main" } }),
            false,
        ),
    ] {
        let reaction = with_steps(json!([{ "draw": [draw] }]));
        for area in [
            ROW,
            AREAS[2],
            AREAS[5],
            AREAS[7],
            Area::new(0, 1060, 1920, 20),
        ] {
            let calls = drawn(&reaction, area);
            let [call] = calls.as_slice() else {
                panic!("{draw} drew {calls:?}");
            };
            // As far as the box's own side, between 48 and 128 pixels, an outline as far as the
            // circle round the box, and either with the width of its glow beside it.
            let beyond = |side: i32| {
                let long = area.width.max(area.height);
                let ring = if outlined { (long - side) / 2 + 48 } else { 0 };
                side.clamp(48, 128).max(ring) + 64
            };
            let (x, y) = (beyond(area.width), beyond(area.height));
            let painted = painted(call);
            assert!(
                painted.x >= area.x - x
                    && painted.right() <= area.right() + x
                    && painted.y >= area.y - y
                    && painted.bottom() <= area.bottom() + y,
                "{call:?} round {area:?}"
            );
            if let Call::Text(_, _, word, style, ..) = call {
                assert_eq!(word, "APPROVED");
                assert!(style.size <= 96.0 && style.line_height <= 192);
            }
        }
    }
    // A line or a polygon reaching out of bounds is left out whole.
    let reaction = with_steps(json!([{ "draw": [
        { "line": { "from": [0, 0], "to": ["width", 9000], "width": 1, "color": "main" } },
        { "polygon": { "points": [[0, 0], ["width", 0], [0, 9000]],
            "color": "main" } },
    ]}]));
    assert!(drawn(&reaction, ROW).is_empty());
}

#[test]
fn a_frame_stops_at_its_budgets() {
    // Two thousand small boxes are cut off at so many calls.
    let dot = json!({ "box": {
        "area": { "width": 1, "height": 1 }, "fill": { "solid": "main" } } });
    let step = json!({ "repeat": 64, "draw": [dot, dot, dot, dot] });
    let calls = drawn(&with_steps(json!([step, step, step, step])), ROW);
    assert_eq!(calls.len(), MAX_CALLS as usize / 2);

    // Whole layers are cut off at so many pixels.
    let whole = json!({ "fill": { "area": {
        "left": -4000, "top": -4000, "width": 9000, "height": 9000 }, "color": "main" } });
    let calls = drawn(&with_steps(json!([{ "repeat": 64, "draw": [whole] }])), ROW);
    assert_eq!(calls.len(), MAX_LAYERS as usize);

    // Arithmetic is cut off too, and what follows it is not drawn.
    let mut sum = json!({ "sin": "progress" });
    for _ in 0..3 {
        sum = json!({ "add": [sum, sum, sum, sum, sum, sum] });
    }
    let busy = json!({ "repeat": 64, "values": [{ "name": "sum", "is": sum }],
        "draw": [{ "fill": { "area": { "width": { "value": "sum" } }, "color": "main" } }] });
    let calm = json!({ "draw": [{ "fill": { "color": "main" } }] });
    let calls = drawn(&with_steps(json!([busy, calm])), ROW);
    assert!(!calls.is_empty() && calls.len() < 16, "{}", calls.len());

    // A count of any size is held to the most a step repeats.
    let tiny = json!({ "fill": { "area": { "width": 1, "height": 1 }, "color": "main" } });
    let calls = drawn(
        &with_steps(json!([{ "repeat": { "mul": [60000, 60000, 60000] }, "draw": [tiny] }])),
        ROW,
    );
    assert_eq!(calls.len(), 64);
}

#[test]
fn a_number_that_is_none_leaves_out_what_is_made_from_it_alone() {
    let huge = json!({ "mul": [65536, 65536, 65536, 65536, 65536, 65536, 65536, 65536] });
    let infinite = json!({ "mul": [huge, huge] });
    for none in [
        json!({ "div": [1, 0] }),
        json!({ "div": [0, 0] }),
        json!({ "mod": [1, 0] }),
        json!({ "phase": { "from": 1, "to": 1 } }),
        infinite.clone(),
        json!({ "sub": [infinite, infinite] }),
        json!({ "min": [1, { "div": [0, 0] }] }),
        json!({ "sin": infinite }),
        json!({ "value": "broken" }),
    ] {
        let reaction = with_recipe(json!({
            "values": [{ "name": "broken", "is": { "div": ["progress", 0] } }],
            "steps": [
                { "when": [{ "at_most": [none, 1] }], "draw": [{ "fill": { "color": "main" } }] },
                { "repeat": none, "draw": [{ "fill": { "color": "main" } }] },
                { "draw": [
                    { "fill": { "area": { "left": none }, "color": "main" } },
                    { "fill": { "color": { "fade": ["main", none] } } },
                    { "box": { "corners": { "round": { "size": none } },
                        "fill": { "solid": "main" } } },
                    { "box": { "fill": { "solid": "main" },
                        "glow": { "blur": none, "color": "main" } } },
                    { "line": { "from": [none, 0], "to": ["width", 0], "width": 1,
                        "color": "main" } },
                    { "polygon": { "points": [[0, 0], ["width", none], [0, "height"]],
                        "color": "main" } },
                    { "word": { "size": none, "line_height": 12, "color": "main" } },
                    { "fill": { "color": "event" } },
                ]},
            ],
        }));
        assert_eq!(
            drawn(&reaction, ROW),
            [Call::Fill(Part::State, ROW, EVENT)],
            "{none}"
        );
    }
}

fn card(lines: &[Line]) -> Card<'_> {
    Card {
        area: ROW,
        corners: Corners::SQUARE,
        ground: Color::rgb(11, 24, 40),
        lines,
        arrival_micros: 200_000,
    }
}

#[test]
fn a_recipe_plays_only_with_motion_effects_and_without_high_contrast() {
    let _guard = AdoptedGuard::capture();
    let base = current();
    let reaction = with_steps(json!([{ "draw": [{ "fill": { "color": "main" } }] }]));
    // Words revealed as it plays, and a mark that stands still on the card beside them.
    let typed = with_personality(json!({
        "reveal": {},
        "inside": [{ "draw": [{ "fill": { "area": { "height": 4 }, "color": "accent" } }] }],
    }));
    let lines = lines(ROW, 1, &[120]);
    let card = card(&lines);
    for (reduced_motion, high_contrast, screen_effects) in [
        (false, false, true),
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        let mut snapshot = base.clone();
        snapshot.preferences.reduced_motion = reduced_motion;
        snapshot.preferences.high_contrast = high_contrast;
        snapshot.preferences.screen_effects = screen_effects;
        adopt(snapshot);
        let plays = super::plays();
        assert_eq!(!asked(1, &reaction, ROW, 7).is_empty(), plays);
        let playing = called(1, |painter| {
            personality_under(painter, &typed, &card, INKS, 400_000, 3);
            personality_over(painter, &typed, &card, INKS, 400_000);
        });
        assert_eq!(!playing.is_empty(), plays);
        // Words are never held back where nothing plays to uncover them.
        let inside = called(1, |painter| {
            personality_inside(painter, &typed, &card, INKS, true);
        });
        let hides = |call: &Call| matches!(call, Call::Fill(_, _, color) if *color == card.ground);
        assert_eq!(inside.iter().any(hides), plays);
        assert_eq!(inside.iter().any(|call| !hides(call)), !high_contrast);
    }
}

#[test]
fn nothing_a_card_keeps_lies_on_its_words() {
    let lines = lines(ROW, 1, &[120, 80]);
    let card = card(&lines);
    let kept = |draw: Value| {
        let personality = with_personality(json!({ "inside": [{ "draw": [draw] }] }));
        called(1, |painter| {
            personality_inside(painter, &personality, &card, INKS, false);
        })
        .len()
    };
    let strip = json!({ "height": 12 });
    assert_eq!(kept(json!({ "fill": { "color": "ground" } })), 0);
    assert_eq!(
        kept(json!({ "fill": { "area": strip, "color": "ground" } })),
        1
    );
    // Nor does the light round what stands clear of them.
    let glowing = |blur: u32| {
        json!({ "box": { "area": strip, "fill": { "solid": "accent" },
        "glow": { "blur": blur, "color": "accent" } } })
    };
    assert_eq!(kept(glowing(0)), 1);
    assert_eq!(kept(glowing(8)), 0);
    assert_eq!(
        kept(
            json!({ "line": { "from": [0, 0], "to": ["width", "height"], "width": 1,
            "color": "ink" } })
        ),
        0
    );
}

#[test]
fn a_reveal_hides_only_the_words_still_to_come_at_every_unit() {
    for unit in UNITS {
        let row = Area::new(100, 200, 240 * unit, 60 * unit);
        let lines = lines(row, unit, &[120 * unit, 80 * unit]);
        let card = Card {
            area: row,
            ..card(&lines)
        };
        let hidden = |reveal: Value, at: u64| -> i32 {
            let personality = with_personality(json!({
                "values": [{ "name": "near", "is": { "mul": [6, "unit"] } }],
                "reveal": reveal,
                "over": [{ "draw": [{ "fill": { "area": {
                    "left": "caret_left", "top": "caret_top",
                    "width": { "value": "near" }, "height": "caret_height",
                }, "color": "accent" } }] }],
            }));
            let calls = called(unit, |painter| {
                personality_over(painter, &personality, &card, INKS, 200_000 + at);
            });
            let (caret, covers) = calls.split_last().expect("a caret at least");
            let hidden = covers
                .iter()
                .map(|call| match call {
                    Call::Fill(Part::Ground, area, color) if *color == card.ground => area.width,
                    other => panic!("{other:?}"),
                })
                .sum::<i32>();
            // The caret stands where the first hidden word begins, on the card wherever it is.
            let Call::Fill(Part::State, caret, _) = caret else {
                panic!("{caret:?}");
            };
            assert_eq!((caret.width, caret.height), (6 * unit, 16 * unit));
            match covers.first() {
                Some(Call::Fill(_, cover, _)) => assert_eq!((caret.x, caret.y), (cover.x, cover.y)),
                _ => assert_eq!(
                    (caret.x, caret.y),
                    (lines[1].area.x + 80 * unit, lines[1].area.y)
                ),
            }
            hidden
        };
        assert_eq!(hidden(json!({}), 0), 200 * unit);
        assert_eq!(hidden(json!({}), 500_000), 100 * unit);
        assert_eq!(hidden(json!({ "from": 0.5 }), 500_000), 200 * unit);
        assert_eq!(hidden(json!({ "to": 0.5 }), 500_000), 0);
        assert_eq!(hidden(json!({ "ease": "ease_out" }), 500_000), 25 * unit);
        // No word is ever covered again.
        for ease in ["linear", "smooth", "ease_in", "ease_out"] {
            let mut before = i32::MAX;
            for at in (0..1_000_000).step_by(9_973) {
                let now = hidden(json!({ "from": 0.1, "to": 0.7, "ease": ease }), at);
                assert!(now <= before, "{ease} hides {now} after {before}");
                before = now;
            }
            assert_eq!(before, 0);
        }
    }
}

#[test]
fn a_reaction_without_a_word_sets_none() {
    let reaction = with_steps(json!([{ "draw": [
        { "word": { "size": 12, "line_height": 16, "color": "main" } }] }]));
    let calls = called(1, |painter| {
        draw(painter, &reaction, ROW, Corners::SQUARE, 0, EVENT, "", 7);
    });
    assert!(calls.is_empty(), "{calls:?}");
}

#[test]
fn a_reach_holds_for_any_box() {
    for place in [
        Area::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX),
        Area::new(i32::MAX, i32::MAX, i32::MAX, 1),
        Area::new(0, 0, 1, 1),
    ] {
        for unit in [0, 1, 3] {
            let reach = Reach::of(place, unit);
            assert!(!reach.filled.is_empty() && !reach.outlined.is_empty());
        }
    }
}

#[test]
fn a_recipe_is_drawn_the_same_wherever_its_box_stands() {
    for (which, reaction) in every_mark().into_iter().enumerate() {
        let standing = drawn(&reaction, Area::new(0, 0, 240, 60));
        assert!(!standing.is_empty(), "{which} draws nothing");
        for (x, y) in [(1, 1), (-40, -25), (7_681, 4_321)] {
            let elsewhere = drawn(&reaction, Area::new(x, y, 240, 60));
            assert_eq!(standing.len(), elsewhere.len());
            for (one, other) in standing.iter().zip(&elsewhere) {
                let (one, other) = (painted(one), painted(other));
                assert_eq!((one.x + x, one.y + y), (other.x, other.y), "{which}");
            }
        }
    }
}

/// One reaction for every kind of mark a recipe draws, each sized by the box it decorates.
fn every_mark() -> Vec<Reaction> {
    [
        json!({ "fill": { "area": { "left": 4, "top": 2, "width": { "sub": ["width", 8] },
            "height": 6 }, "color": "main" } }),
        json!({ "box": { "area": { "width": 20, "height": 10 }, "fill": { "solid": "main" },
            "edge": { "width": 1, "color": "main" }, "glow": { "blur": 6, "color": "main" } } }),
        json!({ "glow": { "glow": { "blur": 4, "spread": 2, "color": "main" } } }),
        json!({ "line": { "from": [0, 0], "to": ["width", "height"], "width": 2,
            "color": "main" } }),
        json!({ "polygon": { "points": [[0, 0], ["width", 0], [0, "height"]],
            "color": "main" } }),
        json!({ "word": { "size": 12, "line_height": 16, "color": "main" } }),
    ]
    .into_iter()
    .map(|draw| with_steps(json!([{ "draw": [draw] }])))
    .collect()
}

/// Lit and dark twenty times, but only where `gate` holds.
fn strobing_where(gate: Value) -> Reaction {
    with_steps(json!([{
        "when": [gate, { "less": [{ "mod": [{ "mul": ["progress", 20] }, 1] }, 0.5] }],
        "draw": [{ "fill": { "color": "main" } }],
    }]))
}

#[test]
fn what_flashes_only_away_from_where_it_was_looked_at_is_never_drawn() {
    // The second half of a cycle is dark, the first is lit: 400 ms in is the start of one.
    let always = strobing_where(json!({ "less": [0, 1] }));
    assert!(!drawn(&always, ROW).is_empty());
    assert!(asked(1, &always, ROW, 7).is_empty());

    // On boxes of another size than a theme is read on.
    let wide = strobing_where(json!({ "less": [300, "width"] }));
    assert!(!drawn(&wide, Area::new(0, 0, 320, 60)).is_empty());
    assert!(asked(1, &wide, Area::new(0, 0, 320, 60), 7).is_empty());

    // At a unit nobody looked at.
    let fine = strobing_where(json!({ "less": [2, "unit"] }));
    assert!(!drawn_at(3, &fine, ROW).is_empty());
    assert!(asked(3, &fine, Area::new(0, 0, 720, 180), 7).is_empty());

    // For some lots only: whichever is drawn, it is never one that flashes.
    let lucky = with_recipe(json!({ "steps": [
        { "draw": [{ "fill": { "area": { "width": 1, "height": 1 }, "color": "event" } }] },
        {
            "when": [
                { "less": [{ "scatter": 5 }, 0.5] },
                { "less": [{ "mod": [{ "mul": ["progress", 20] }, 1] }, 0.5] },
            ],
            "draw": [{ "fill": { "color": "main" } }],
        },
    ]}));
    let mut drew = [0, 0];
    for seed in 0..32 {
        let calls = asked(1, &lucky, ROW, seed);
        assert!(calls.len() < 2, "a lit half is drawn for {seed}");
        drew[calls.len()] += 1;
    }
    assert!(drew[0] > 0 && drew[1] > 0, "{drew:?}");
}

#[test]
fn a_card_s_recipe_is_looked_at_on_the_card_it_is_drawn_on() {
    let lit = json!({ "less": [{ "mod": [{ "mul": ["progress", 20] }, 1] }, 0.5] });
    let wide = json!([{ "when": [{ "less": [400, "width"] }, lit],
        "draw": [{ "fill": { "color": "accent" } }] }]);
    for part in ["under", "over"] {
        let personality = with_personality(json!({ (part): wide }));
        let drawn = |width: i32| {
            let card = Card {
                area: Area::new(5, 5, width, 100),
                ..card(&[])
            };
            called(1, |painter| {
                personality_under(painter, &personality, &card, INKS, 601_000, 3);
                personality_over(painter, &personality, &card, INKS, 601_000);
            })
        };
        assert!(drawn(420).is_empty(), "{part}");
    }
}

#[test]
fn an_empty_repetition_costs_something() {
    let idle = json!({ "repeat": 64, "when": [{ "less": [1, 0] }],
        "draw": [{ "fill": { "color": "main" } }] });
    let reaction = with_steps(Value::Array(vec![idle; 32]));
    let recipe = &reaction.recipe;
    let shown = Shown {
        area: ROW,
        corners: Corners::SQUARE,
        fallback: EVENT,
        word: "",
        seed: 0,
    };
    called(1, |painter| {
        let evaluated = recipe::reaction(painter, recipe, &reaction, &shown, 0.5);
        assert_eq!(evaluated, MAX_EVALUATED);
    });
}

#[test]
fn boxes_at_the_end_of_every_coordinate_are_drawn_without_overflowing() {
    for area in [
        Area::new(i32::MAX, i32::MAX, i32::MAX, i32::MAX),
        Area::new(i32::MIN, i32::MIN, i32::MAX, 1),
        Area::new(0, 0, 0, 40),
        Area::new(0, 0, -5, -5),
    ] {
        for reaction in every_mark() {
            let _ = asked(2, &reaction, area, 7);
        }
        let lines = [Line {
            area,
            width: i32::MAX,
        }; 3];
        let card = Card {
            area,
            ..card(&lines)
        };
        let marks = every_mark().into_iter().map(|reaction| {
            serde_json::to_value(&reaction.recipe.steps).expect("steps are written down")
        });
        for steps in marks {
            let personality = with_personality(json!({
                "reveal": {}, "inside": steps, "under": steps, "over": steps,
            }));
            let calls = called(2, |painter| {
                personality_inside(painter, &personality, &card, INKS, true);
                personality_under(painter, &personality, &card, INKS, 400_000, 3);
                personality_over(painter, &personality, &card, INKS, 400_000);
            });
            assert!(!area.is_empty() || calls.is_empty());
        }
    }
}

#[test]
fn a_card_between_two_layers_hides_neither_s_flashes_as_they_are_drawn() {
    let white = json!({ "literal": "#ffffff" });
    let steady = json!([{ "draw": [{ "fill": { "color": white } }] }]);
    let blinking = |from: f64| {
        let at = json!({ "mod": [{ "add": [{ "mul": ["progress", 20] }, from] }, 1] });
        json!([{ "when": [{ "less": [at, 0.5] }], "draw": [{ "fill": { "color": white } }] }])
    };
    // Lit and dark moments, so that what is drawn at all is seen whichever half plays.
    let sides = |recipe: Value, seed: u64| {
        let personality = with_personality(recipe);
        let card = card(&[]);
        [610_000, 635_000].map(|at| {
            let under = called(1, |painter| {
                personality_under(painter, &personality, &card, INKS, at, seed);
            });
            let over = called(1, |painter| {
                personality_over(painter, &personality, &card, INKS, at);
            });
            [under.len(), over.len()]
        })
    };
    // Each alone, what flashes is withheld and what is steady plays.
    assert_eq!(sides(json!({ "over": blinking(0.0) }), 3), [[0, 0]; 2]);
    assert_eq!(sides(json!({ "under": steady }), 3), [[1, 0]; 2]);
    // Steady light under a card makes up for nothing over it.
    let [first, second] = sides(json!({ "under": steady, "over": blinking(0.0) }), 3);
    assert_eq!([first[1], second[1]], [0, 0]);
    let [first, second] = sides(json!({ "under": blinking(0.0), "over": steady }), 3);
    assert_eq!([first[0], second[0]], [0, 0]);
    // Nor do two in turn make up for each other.
    let turns = json!({ "under": blinking(0.0), "over": blinking(0.5) });
    assert_eq!(sides(turns, 3), [[0, 0]; 2]);

    // What plays over a card is judged whatever lot falls to what plays under it.
    let by_lot = |least: f64| {
        json!({
            "under": [{ "when": [{ "less": [least, { "scatter": 0 }] }],
                "draw": [{ "fill": { "color": white } }] }],
            "over": blinking(0.0),
        })
    };
    for seed in 0..8 {
        for least in [-1.0, 0.0, 0.5] {
            let drawn = sides(by_lot(least), seed);
            assert!(drawn.iter().all(|[_, over]| *over == 0), "{seed} {least}");
        }
    }
}
