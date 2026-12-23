//! Self-contained legacy built-in reaction act and notification style recipes
//! for upgrading legacy `reactions.*.act` and `reactions.notification.style`
//! fields to declarative `recipe` JSON without importing legacy `Theme` types.

use serde_json::{json, Value};

/// Declarative reaction recipe JSON reproducing legacy built-in `act`, or
/// `None` for an unknown act name.
pub(crate) fn built_in_reaction_recipe(act: &str) -> Option<Value> {
    Some(match act {
        "sweep" => sweep(),
        "alert" => alert(),
        "stamp" => stamp(),
        "groove" => groove(),
        "scan" => scan(),
        "flash" => flash(),
        "ripple" => ripple(),
        "prism" => prism(),
        _ => return None,
    })
}

/// Declarative notification personality recipe JSON reproducing legacy
/// built-in `style`, or `None` for an unknown style name.
pub(crate) fn built_in_notification_recipe(style: &str) -> Option<Value> {
    Some(match style {
        "transmission" => transmission(),
        "sticky_note" => sticky_note(),
        "cushion" => cushion(),
        "stained_glass" => stained_glass(),
        _ => return None,
    })
}

macro_rules! op {
    ($name:ident: $($of:expr),+) => { json!({ (stringify!($name)): [$($of),+] }) };
}

fn value(name: &str) -> Value {
    json!({ "value": name })
}

fn named(name: &str, is: impl Into<Value>) -> Value {
    json!({ "name": name, "is": is.into() })
}

/// This share of the way through, from the start.
fn by(to: f64, ease: &str) -> Value {
    json!({ "phase": { "to": to, "ease": ease } })
}

fn phase(of: impl Into<Value>, to: impl Into<Value>, ease: &str) -> Value {
    json!({ "phase": { "of": of.into(), "to": to.into(), "ease": ease } })
}

fn envelope(rise: f64, fall: f64) -> Value {
    json!({ "envelope": { "rise": rise, "fall": fall } })
}

fn scatter(shift: u32) -> Value {
    json!({ "scatter": op!(add: "index", shift) })
}

/// `from` plus up to `by` more, drawn by lot.
fn lot(from: f64, by: f64, shift: u32) -> Value {
    op!(add: from, op!(mul: by, scatter(shift)))
}

/// A half wave: up from nothing and back.
fn swell() -> Value {
    op!(max: json!({ "sin": op!(mul: "pi", "progress") }), 0)
}

fn pick(of: Value) -> Value {
    json!({ "pick": { "of": of, "by": "index" } })
}

fn choose(when: Value, then: impl Into<Value>, or: impl Into<Value>) -> Value {
    json!({ "choose": { "when": [when], "then": then.into(), "or": or.into() } })
}

fn fade(color: impl Into<Value>, share: impl Into<Value>) -> Value {
    json!({ "fade": [color.into(), share.into()] })
}

fn colour(at: u32, or: impl Into<Value>) -> Value {
    json!({ "colour": { "at": at, "or": or.into() } })
}

fn solid(color: Value) -> Value {
    json!({ "solid": color })
}

fn glow(blur: f64, color: Value) -> Value {
    json!({ "blur": blur, "color": color })
}

/// From one side to the other.
fn across(from: Value, to: Value) -> Value {
    json!({ "linear": { "from": [0.0, 0.5], "to": [1.0, 0.5], "colors": [from, to] } })
}

/// A box as far out from `x` and `y` as `radius` on every side.
fn about(x: Value, y: Value, radius: &Value) -> Value {
    json!({
        "left": op!(sub: x, radius),
        "top": op!(sub: y, radius),
        "width": op!(mul: radius, 2),
        "height": op!(mul: radius, 2),
    })
}

/// A dot cut to a gem or rounded off, in its own colour.
fn gem(area: Value, corners: Value, color: Value) -> Value {
    json!({ "box": { "area": area, "corners": corners, "fill": solid(color) } })
}

/// Corners reaching `radius`, which is in the surface's own units.
fn round(radius: &Value) -> Value {
    json!({ "round": { "size": op!(div: radius, "unit") } })
}

fn cut(radius: &Value) -> Value {
    json!({ "cut": { "size": op!(max: op!(div: radius, "unit"), 1) } })
}

fn lit_bar(area: Value, color: Value, blur: f64, light: Value) -> Value {
    json!({ "box": { "area": area, "fill": solid(color), "glow": glow(blur, light) } })
}

fn middle_x() -> Value {
    op!(div: "width", 2)
}

fn middle_y() -> Value {
    op!(div: "height", 2)
}

/// Where what crosses the box from the left stands now.
fn head() -> Value {
    op!(mul: "width", by(1.0, "smooth"))
}

fn units(of: f64) -> Value {
    op!(mul: of, "unit")
}

fn sweep() -> Value {
    let strength = value("strength");
    let of_light = |share: f64| fade("main", op!(mul: share, strength));
    let trail = || json!({ "colour": { "at": 1 } });
    json!({
        "values": [
            named("strength", envelope(0.08, 0.3)),
            named("head", head()),
            named("tail", op!(max: op!(mul: "width", 0.35), units(24.0))),
        ],
        "steps": [{ "draw": [
            { "box": {
                "area": {
                    "left": op!(sub: value("head"), value("tail")),
                    "width": value("tail"),
                    "clip": true,
                },
                "fill": across(fade(trail(), 0), fade(trail(), op!(mul: 0.4, strength))),
            }},
            lit_bar(
                json!({
                    "left": op!(sub: value("head"), op!(div: units(3.0), 2)),
                    "width": units(3.0),
                    "clip": true,
                }),
                fade("main", strength.clone()),
                14.0,
                of_light(0.8),
            ),
            lit_bar(
                json!({
                    "top": op!(sub: "height", units(2.0)),
                    "width": value("head"),
                    "height": units(2.0),
                    "clip": true,
                }),
                of_light(0.9),
                8.0,
                of_light(0.6),
            ),
        ]}],
    })
}

fn alert() -> Value {
    let strength = |share: f64| fade("main", op!(mul: share, value("strength")));
    json!({
        "values": [named("strength", swell())],
        "steps": [{ "draw": [{ "box": {
            "corners": "own",
            "fill": solid(strength(0.14)),
            "edge": { "width": 2, "color": strength(0.9) },
            "glow": { "blur": 16, "spread": 2, "color": strength(0.7) },
        }}]}],
    })
}

/// Slams down larger than it stands, gives a little, and fades at the end.
fn stamp() -> Value {
    let inked = |share: f64| fade("main", op!(mul: share, value("ink")));
    let landing = json!({ "less": ["progress", 0.14] });
    let fading = json!({ "less": [0.72, "progress"] });
    let after = || phase(op!(sub: "progress", 0.14), 0.1, "linear");
    let frame = json!({
        "left": op!(sub: value("x"), op!(div: value("w"), 2)),
        "top": op!(sub: value("y"), op!(div: value("h"), 2)),
        "width": value("w"),
        "height": value("h"),
    });
    let mut ruled = frame.clone();
    ruled["inset"] = op!(mul: 4, "unit", value("scale"));
    let dot = value("dot");
    json!({
        "values": [
            named("landed", by(0.14, "ease_out")),
            named("scale", choose(
                landing.clone(),
                op!(sub: 2.2, op!(mul: 1.2, value("landed"))),
                choose(fading.clone(), 1, op!(sub: 1, op!(mul:
                    0.06,
                    op!(sub: 1, after()),
                    json!({ "sin": op!(mul: after(), "pi") })
                ))),
            )),
            named("ink", op!(mul: 0.92, choose(
                landing,
                op!(add: 0.35, op!(mul: 0.65, value("landed"))),
                choose(fading, phase(op!(sub: 1, "progress"), 0.28, "linear"), 1),
            ))),
            named("height", op!(min: op!(mul: "height", 0.8), units(40.0))),
            named("size", op!(mul: op!(div: value("height"), "unit"), 0.48)),
            named("width", op!(min:
                op!(mul:
                    op!(add: op!(mul: "letters", value("size"), 0.74), op!(mul: value("size"), 1.8)),
                    "unit"
                ),
                op!(mul: "width", 0.92)
            )),
            named("x", op!(add: middle_x(), op!(mul:
                op!(sub: json!({ "scatter": 0 }), 0.5),
                op!(max: op!(sub: "width", value("width")), 0),
                0.5
            ))),
            named("y", middle_y()),
            named("w", op!(mul: value("width"), value("scale"))),
            named("h", op!(mul: value("height"), value("scale"))),
            named("spread", op!(add:
                1,
                op!(mul: 0.25, phase(op!(sub: "progress", 0.14), 0.86, "linear"))
            )),
        ],
        "steps": [
            { "when": [{ "less": [0, "letters"] }], "draw": [
                { "box": {
                    "area": frame,
                    "corners": { "round": { "size": op!(mul: 4, value("scale")) } },
                    "fill": solid(inked(0.08)),
                    "edge": {
                        "width": op!(mul: 3, value("scale")),
                        "color": fade("main", value("ink")),
                    },
                }},
                { "box": {
                    "area": ruled,
                    "corners": { "round": { "size": op!(mul: 2, value("scale")) } },
                    "edge": { "width": value("scale"), "color": inked(0.8) },
                }},
                { "word": {
                    "area": frame,
                    "size": op!(mul: value("size"), value("scale")),
                    "line_height": op!(div: value("h"), "unit"),
                    "color": fade("main", value("ink")),
                }},
            ]},
            {
                "when": [{ "less": [0, "letters"] }, { "at_most": [0.14, "progress"] }],
                "repeat": 8,
                "values": [
                    named("angle", op!(mul: scatter(1), op!(mul: 2, "pi"))),
                    named("reach", lot(0.55, 0.35, 17)),
                    named("dot", op!(mul: lot(1.5, 3.0, 33), "unit")),
                ],
                "draw": [gem(
                    about(
                        op!(add: value("x"), op!(mul:
                            json!({ "cos": value("angle") }),
                            value("w"), value("reach"), value("spread")
                        )),
                        op!(add: value("y"), op!(mul:
                            json!({ "sin": value("angle") }),
                            value("h"), value("reach"), value("spread"), 1.4
                        )),
                        &dot,
                    ),
                    round(&dot),
                    inked(0.8),
                )],
            },
        ],
    })
}

fn groove() -> Value {
    // The colours a theme names, or three of the event's own.
    let stripes = |repeat: Value, when: Value, color: Value| {
        let local = value("local");
        json!({
            "repeat": repeat,
            "values": [
                named("stripe", op!(min:
                    op!(max: op!(div: "height", op!(mul: "count", 2)), units(2.0)),
                    units(7.0)
                )),
                named("local", phase(
                    op!(sub: "progress", op!(mul: 0.08, "index")),
                    op!(sub: 1, op!(mul: 0.08, op!(sub: "count", 1))),
                    "linear",
                )),
                named("left", choose(
                    json!({ "less": [local, 0.7] }),
                    0,
                    op!(mul: "width", phase(op!(sub: local, 0.7), 0.3, "smooth")),
                )),
                named("right", choose(
                    json!({ "less": [local, 0.45] }),
                    op!(mul: "width", phase(local.clone(), 0.45, "ease_out_back")),
                    "width",
                )),
            ],
            "when": [when, { "less": [0, local] }, { "less": [local, 1] }],
            "draw": [{ "box": {
                "area": {
                    "left": value("left"),
                    "top": op!(sub: "height", op!(mul:
                        value("stripe"),
                        op!(sub: "count", "index")
                    )),
                    "width": op!(sub: value("right"), value("left")),
                    "height": value("stripe"),
                    "clip": true,
                },
                "corners": { "round": {
                    "size": op!(div: op!(div: value("stripe"), "unit"), 2),
                    "keep": [false, true, true, false],
                }},
                "fill": solid(fade(color, 0.9)),
            }}],
        })
    };
    json!({ "steps": [
        stripes(
            json!(3),
            json!({ "less": ["colours", 1] }),
            pick(json!(["event", op!(shade: "event", 0.35), op!(shade: "event", -0.35)])),
        ),
        stripes(
            json!("colours"),
            json!({ "less": [0, "colours"] }),
            json!({ "colour": { "at": "index" } }),
        ),
    ]})
}

fn scan() -> Value {
    let light = |share: f64| fade("main", op!(mul: share, value("strength")));
    let (arm, thick) = (value("arm"), units(2.0));
    let right = |less: &Value| op!(sub: "width", less);
    let foot = |less: &Value| op!(sub: "height", less);
    json!({
        "values": [
            named("strength", envelope(0.06, 0.18)),
            named("y", op!(mul: "height", by(1.0, "smooth"))),
            named("trail", op!(min: units(28.0), value("y"))),
            named("arm", op!(min:
                units(24.0),
                op!(div: "width", 4),
                op!(div: "height", 4)
            )),
        ],
        "steps": [
            { "when": [{ "at_most": [1, value("trail")] }], "draw": [{ "box": {
                "area": {
                    "top": op!(sub: value("y"), value("trail")),
                    "height": value("trail"),
                },
                "fill": { "linear": {
                    "from": [0.5, 0.0],
                    "to": [0.5, 1.0],
                    "colors": [fade("main", 0), light(0.3)],
                }},
            }}]},
            { "draw": [lit_bar(
                json!({
                    "top": op!(sub: value("y"), op!(div: thick, 2)),
                    "height": thick,
                    "clip": true,
                }),
                fade("main", value("strength")),
                10.0,
                light(0.8),
            )]},
            // A bracket in each corner.
            { "repeat": 4, "draw": [
                { "fill": {
                    "area": {
                        "left": pick(json!([0, right(&arm), right(&arm), 0])),
                        "top": pick(json!([0, 0, foot(&thick), foot(&thick)])),
                        "width": arm,
                        "height": thick,
                    },
                    "color": fade("main", value("strength")),
                }},
                { "fill": {
                    "area": {
                        "left": pick(json!([0, right(&thick), right(&thick), 0])),
                        "top": pick(json!([0, 0, foot(&arm), foot(&arm)])),
                        "width": thick,
                        "height": arm,
                    },
                    "color": fade("main", value("strength")),
                }},
            ]},
        ],
    })
}

fn flash() -> Value {
    let size = value("size");
    let right = op!(sub: "width", size);
    let foot = op!(sub: "height", size);
    // Each mount is a square cut away along the side facing the middle.
    let mount = |left: Value, top: Value, kept: usize| {
        json!({ "box": {
            "area": { "left": left, "top": top, "width": size, "height": size },
            "corners": { "cut": {
                "size": op!(div: size, "unit"),
                "keep": std::array::from_fn::<_, 4, _>(|corner| corner == kept),
            }},
            "fill": solid(fade(json!({ "colour": { "at": 1 } }), value("ink"))),
        }})
    };
    json!({
        "values": [
            named("burst", op!(max: op!(sub: 1, op!(div: "progress", 0.35)), 0)),
            named("ink", json!({ "envelope": {
                "of": op!(div: op!(sub: "progress", 0.1), 0.9),
                "rise": 0.15,
                "fall": 0.25,
            }})),
            named("size", op!(mul:
                op!(min: units(22.0), op!(div: "width", 5), op!(div: "height", 5)),
                op!(sub: 1.5, op!(mul:
                    0.5,
                    phase(op!(sub: "progress", 0.1), 0.2, "ease_out")
                ))
            )),
        ],
        "steps": [
            { "when": [{ "less": [0, value("burst")] }], "draw": [{ "fill": {
                "color": fade("main", op!(mul: 0.6, value("burst"), value("burst"))),
            }}]},
            { "when": [{ "at_most": [0.1, "progress"] }], "draw": [
                mount(json!(0), json!(0), 2),
                mount(right.clone(), json!(0), 3),
                mount(right, foot.clone(), 0),
                mount(json!(0), foot, 1),
            ]},
        ],
    })
}

fn ripple() -> Value {
    let left_over = |share: f64| fade("main", op!(mul: share, op!(sub: 1, value("phase"))));
    let radius = value("radius");
    json!({
        "values": [
            named("reach", op!(max: op!(div: op!(max: "width", "height"), 2), units(8.0))),
        ],
        "steps": [{
            "repeat": 3,
            "values": [
                named("phase", op!(div: op!(sub: "progress", op!(mul: 0.18, "index")), 0.64)),
                named("radius", op!(max:
                    op!(mul: value("reach"), phase(value("phase"), 1, "ease_out")),
                    units(2.0)
                )),
            ],
            "when": [{ "at_most": [0, value("phase")] }, { "less": [value("phase"), 1] }],
            "draw": [{ "box": {
                "area": about(middle_x(), middle_y(), &radius),
                "corners": round(&radius),
                "edge": { "width": 2, "color": left_over(0.9) },
                "glow": glow(6.0, left_over(0.5)),
            }}],
        }],
    })
}

fn prism() -> Value {
    let strength = value("strength");
    let second = json!({ "colour": { "at": 1 } });
    let jewels = pick(json!(["main", second, colour(2, second.clone())]));
    let crest = json!({ "colour": { "at": 3 } });
    let pane = |share: f64| fade(jewels.clone(), op!(mul: share, strength, value("fade")));
    let radius = value("radius");
    let mut gem_box = about(value("head"), middle_y(), &radius);
    gem_box["clip"] = json!(true);
    json!({
        "values": [
            named("strength", envelope(0.1, 0.28)),
            named("head", head()),
            named("pane", op!(max: op!(mul: "width", 0.14), units(12.0))),
            named("radius", op!(min:
                op!(max: op!(mul: "height", 0.28), units(4.0)),
                units(11.0)
            )),
            named("rim", swell()),
        ],
        "steps": [
            {
                "repeat": 3,
                "values": [
                    named("right", op!(sub: value("head"), op!(mul: value("pane"), "index"))),
                    named("fade", op!(sub: 1, op!(mul: 0.24, "index"))),
                ],
                "draw": [{ "box": {
                    "area": {
                        "left": op!(sub: value("right"), value("pane")),
                        "width": value("pane"),
                        "clip": true,
                    },
                    "fill": across(pane(0.05), pane(0.36)),
                }}],
            },
            { "draw": [
                { "box": {
                    "area": gem_box,
                    "corners": cut(&radius),
                    "fill": solid(fade(crest.clone(), op!(mul: 0.92, strength))),
                    "glow": glow(10.0, fade(crest.clone(), op!(mul: 0.72, strength))),
                }},
                { "box": {
                    "corners": "own",
                    "edge": {
                        "width": 1.5,
                        "color": fade(crest, op!(mul: 0.75, value("rim"))),
                    },
                    "glow": glow(10.0, fade("main", op!(mul: 0.45, value("rim")))),
                }},
            ]},
        ],
    })
}

/// Words typed in behind a caret that then blinks slowly, under a bar drawn out along the top.
fn transmission() -> Value {
    let light = |share: f64| fade("main", op!(mul: share, value("strength")));
    let inset = units(6.0);
    // In microseconds, two fifths of a second lit and as long dark.
    let blinks = op!(div:
        op!(mul:
            op!(max: op!(sub: "progress", 0.8), 0),
            op!(mul: "duration", 1000)
        ),
        op!(mul: 400, 1000)
    );
    let down = op!(div: "progress", 0.4);
    json!({
        "values": [named("strength", envelope(0.0, 0.12))],
        "reveal": { "to": 0.8 },
        "over": [
            {
                "when": [{ "less": [op!(mod: json!({ "floor": blinks }), 2), 1] }],
                "draw": [lit_bar(
                    json!({
                        "left": "caret_left",
                        "top": "caret_top",
                        "width": op!(max: op!(mul: "caret_height", 0.5), units(4.0)),
                        "height": "caret_height",
                    }),
                    light(0.9),
                    8.0,
                    light(0.7),
                )],
            },
            { "draw": [lit_bar(
                json!({
                    "left": inset,
                    "top": units(2.0),
                    "width": op!(mul:
                        op!(sub: "width", op!(mul: 2, inset)),
                        by(0.3, "ease_out")
                    ),
                    "height": units(3.0),
                }),
                fade("main", value("strength")),
                10.0,
                light(0.7),
            )]},
            { "when": [{ "less": ["progress", 0.4] }], "draw": [{ "fill": {
                "area": {
                    "top": op!(mul: "height", down),
                    "height": "unit",
                    "clip": true,
                },
                "color": fade("main", op!(mul: 0.5, op!(sub: 1, down))),
            }}]},
        ],
    })
}

/// Held by a strip of tape, with a smudge round it and short lines off its top corners as it lands.
fn sticky_note() -> Value {
    let (width, height) = (op!(min: op!(mul: "width", 0.3), units(96.0)), units(18.0));
    let (slap, burst) = (value("slap"), value("burst"));
    let mut flying = [[0.0_f32; 2]; 6];
    for (line, [x, y]) in flying.iter_mut().enumerate() {
        let side = if line < 3 { -1.0_f32 } else { 1.0 };
        let (across, up) = [(1.0_f32, 0.35_f32), (0.75, 0.75), (0.35, 1.0)][line % 3];
        let norm = (across * across + up * up).sqrt();
        (*x, *y) = (side * across / norm, -up / norm);
    }
    let end = |reach: Value| {
        json!([
            op!(add:
                pick(json!([0, 0, 0, "width", "width", "width"])),
                op!(mul: pick(json!(flying.map(|[x, _]| x))), reach)
            ),
            op!(mul: pick(json!(flying.map(|[_, y]| y))), reach),
        ])
    };
    json!({
        "values": [
            named("slap", by(0.45, "linear")),
            named("burst", by(0.3, "linear")),
            named("reach", op!(add:
                units(6.0),
                op!(mul: 14, "unit", phase(burst.clone(), 1, "ease_out"))
            )),
        ],
        "inside": [{ "draw": [{ "fill": {
            "area": {
                "left": op!(div: op!(sub: "width", width), 2),
                "top": op!(sub: 0, op!(mul: height, 0.45)),
                "width": width,
                "height": height,
            },
            "color": colour(1, fade("accent", 0.3)),
        }}]}],
        "under": [{ "when": [{ "less": [slap, 1] }], "draw": [{ "glow": {
            "corners": "own",
            "glow": {
                "offset": [0, 3],
                "blur": 18,
                "spread": op!(mul: 12, phase(slap.clone(), 1, "ease_out")),
                "color": fade(colour(2, fade("ink", 0.45)), op!(sub: 1, slap)),
            },
        }}]}],
        "over": [{ "when": [{ "less": [burst, 1] }], "repeat": 6, "draw": [{ "line": {
            "from": end(value("reach")),
            "to": end(op!(add: value("reach"), units(10.0))),
            "width": units(2.0),
            "color": fade(colour(0, "ink"), op!(mul: 0.8, op!(sub: 1, burst))),
        }}]}],
    })
}

/// How far out from either side of the card, in turn.
fn beside(reach: &Value) -> Value {
    pick(json!([op!(sub: 0, reach), op!(add: "width", reach)]))
}

fn halo(blur: f64, spread: f64, share: f64) -> Value {
    json!({ "draw": [{ "glow": { "corners": "own", "glow": {
        "blur": blur,
        "spread": op!(mul: spread, value("swell")),
        "color": fade("main", op!(mul: share, value("swell"))),
    }}}]})
}

/// Lands softly: a warm glow swells round it and a little dust puffs up beside its foot.
fn cushion() -> Value {
    let puff = by(0.5, "linear");
    let settled = by(0.5, "ease_out");
    let dot = value("dot");
    json!({
        "values": [named("swell", swell())],
        "under": [
            halo(26.0, 10.0, 0.75),
            {
                "when": [{ "less": ["progress", 0.5] }],
                "repeat": 6,
                "values": [
                    named("reach", op!(mul: lot(14.0, 26.0, 0), "unit", settled)),
                    named("rise", op!(mul: lot(4.0, 12.0, 8), "unit", settled)),
                    named("dot", op!(mul:
                        lot(2.0, 3.0, 16),
                        "unit",
                        op!(sub: 1, op!(mul: 0.5, puff))
                    )),
                ],
                "draw": [gem(
                    about(beside(&value("reach")), op!(sub: "height", value("rise")), &dot),
                    round(&dot),
                    fade(colour(1, fade("ink", 0.5)), op!(sub: 1, puff)),
                )],
            },
        ],
    })
}

fn stained_glass() -> Value {
    let second = || json!({ "colour": { "at": 1 } });
    let gold = || colour(2, "ink");
    let strength = value("strength");
    let lift = by(0.75, "linear");
    let risen = by(0.75, "ease_out");
    let (crown, mote, stone) = (value("crown"), value("mote"), value("stone"));
    let keystone = pick(json!([gold(), second()]));
    json!({
        "values": [
            named("swell", swell()),
            named("beam", by(0.72, "linear")),
            named("strength", op!(mul:
                json!({ "envelope": { "of": value("beam"), "rise": 0.12, "fall": 0.35 } }),
                op!(sub: 1, phase(op!(sub: "progress", 0.72), 0.28, "linear"))
            )),
        ],
        "inside": [{
            "repeat": 3,
            "values": [named("crown", op!(mul: 4, "unit", pick(json!([0.75, 1, 0.75]))))],
            "draw": [gem(
                about(
                    op!(add: middle_x(), op!(mul: pick(json!([-16, 0, 16])), "unit")),
                    json!(0),
                    &crown,
                ),
                cut(&crown),
                pick(json!(["main", gold(), "main"])),
            )],
        }],
        "under": [
            halo(24.0, 8.0, 0.72),
            {
                "when": [{ "less": ["progress", 0.75] }],
                "repeat": 8,
                "values": [
                    named("reach", op!(mul: lot(10.0, 28.0, 0), "unit", risen)),
                    named("rise", op!(mul: lot(6.0, 22.0, 12), "unit", risen)),
                    named("mote", op!(mul:
                        lot(2.5, 3.0, 24),
                        "unit",
                        op!(sub: 1, op!(mul: 0.45, lift))
                    )),
                ],
                "draw": [gem(
                    about(
                        beside(&value("reach")),
                        op!(sub:
                            op!(mul: "height", scatter(36)),
                            op!(mul: value("rise"), 0.5)
                        ),
                        &mote,
                    ),
                    cut(&mote),
                    fade(
                        pick(json!(["main", second(), gold()])),
                        op!(mul: op!(sub: 1, lift), 0.92),
                    ),
                )],
            },
        ],
        "over": [
            // Light running along the top and the foot.
            {
                "when": [{ "less": [0, strength] }],
                "repeat": 2,
                "values": [named("tail", op!(max: op!(mul: "width", 0.28), units(18.0)))],
                "draw": [lit_bar(
                    json!({
                        "left": op!(sub:
                            op!(mul: "width", phase(value("beam"), 1, "smooth")),
                            value("tail")
                        ),
                        "top": pick(json!([0, op!(sub: "height", units(2.0))])),
                        "width": value("tail"),
                        "height": units(2.0),
                        "clip": true,
                    }),
                    fade(gold(), op!(mul: 0.88, strength)),
                    8.0,
                    fade("main", op!(mul: 0.65, strength)),
                )],
            },
            // A stone on each corner.
            {
                "when": [{ "less": [0, strength] }],
                "repeat": 4,
                "values": [named("stone", op!(mul:
                    3.5,
                    "unit",
                    op!(add: 0.65, op!(mul: 0.35, strength))
                ))],
                "draw": [{ "box": {
                    "area": about(
                        pick(json!([0, "width", "width", 0])),
                        pick(json!([0, 0, "height", "height"])),
                        &stone,
                    ),
                    "corners": cut(&stone),
                    "fill": solid(fade(keystone.clone(), op!(mul: 0.9, strength))),
                    "glow": glow(8.0, fade(keystone, op!(mul: 0.6, strength))),
                }}],
            },
        ],
    })
}
