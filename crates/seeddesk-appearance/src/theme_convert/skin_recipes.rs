//! Built-in skin variant recipes (all 14 variants / 57 `(kind, variant)` pairs)
//! for upgrading legacy `skins` entries to declarative `skin_recipes`.

use serde_json::{json, Map, Value};

pub(crate) const STANDARD: &str = "standard";
const BEVELLED: &str = "bevelled";
const BRACKETS: &str = "brackets";
const FROSTED: &str = "frosted";
const GRID: &str = "grid";
const KINTSUGI: &str = "kintsugi";
const LOTUS: &str = "lotus";
const READOUT: &str = "readout";
const SCANLINES: &str = "scanlines";
const SEGMENTED: &str = "segmented";
const SEIGAIHA: &str = "seigaiha";
const TAPE: &str = "tape";
const VITRAIL: &str = "vitrail";
const WALNUT: &str = "walnut";
const WOVEN: &str = "woven";

/// Every legacy control kind and the built-in skin variants it historically accepted.
pub(crate) const LEGACY_SKIN_KINDS: &[(&str, &[&str])] = &[
    ("button", &[STANDARD, BEVELLED, LOTUS, VITRAIL, WOVEN]),
    ("field", &[STANDARD, BEVELLED, VITRAIL, WOVEN]),
    ("check_box", &[STANDARD, VITRAIL]),
    ("switch", &[STANDARD, VITRAIL]),
    ("slider", &[STANDARD, VITRAIL]),
    ("tab", &[STANDARD, BEVELLED, VITRAIL, WOVEN]),
    ("scrollbar", &[STANDARD, BEVELLED, VITRAIL]),
    ("progress", &[STANDARD, SEGMENTED, VITRAIL]),
    ("menu_panel", &[STANDARD, BEVELLED, VITRAIL, WOVEN]),
    ("menu_item", &[STANDARD, VITRAIL]),
    ("dialog", &[STANDARD, BEVELLED, VITRAIL]),
    ("tooltip", &[STANDARD, BEVELLED, VITRAIL]),
    ("card", &[STANDARD, BEVELLED, VITRAIL, WOVEN]),
    (
        "title_bar",
        &[
            STANDARD, READOUT, TAPE, WALNUT, KINTSUGI, SEIGAIHA, VITRAIL, WOVEN,
        ],
    ),
    ("title_button", &[STANDARD, READOUT, KINTSUGI, VITRAIL]),
    ("focus_border", &[STANDARD, BRACKETS, VITRAIL]),
    ("bar", &[STANDARD, VITRAIL, WOVEN]),
    ("bar_button", &[STANDARD, VITRAIL, WOVEN]),
    ("notification", &[STANDARD, VITRAIL, WOVEN]),
    ("popup", &[STANDARD, VITRAIL, WOVEN]),
    ("lock_field", &[STANDARD, VITRAIL]),
    ("chat_bubble", &[STANDARD, LOTUS, VITRAIL]),
    ("veil", &[STANDARD, SCANLINES, FROSTED]),
    ("curtain", &[STANDARD, GRID, SEIGAIHA, VITRAIL]),
    ("capture_outline", &[STANDARD, BRACKETS, VITRAIL]),
];

/// Protected controls SeedDesk always draws itself; no `skin_recipes` entry may be emitted.
pub(crate) fn is_protected_skin_kind(kind: &str) -> bool {
    kind == "lock_field"
}

fn allowed_variants(kind: &str) -> Option<&'static [&'static str]> {
    LEGACY_SKIN_KINDS
        .iter()
        .find_map(|&(name, variants)| (name == kind).then_some(variants))
}

const THIRD: f32 = 1.0 / 3.0;

/// Deterministic scatter hash matching `appearance::skin::windows::scattered`.
const fn scattered(seed: u32) -> u32 {
    let mut value = seed.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    value ^= value >> 15;
    value = value.wrapping_mul(0x2c1b_3c6d);
    value ^= value >> 12;
    value
}

fn px(px: f32) -> Value {
    json!({ "px": px })
}

fn mix(from: impl Into<Value>, to: impl Into<Value>, share: f32) -> Value {
    json!({ "mix": [from.into(), to.into(), share] })
}

fn solid(color: impl Into<Value>) -> Value {
    json!({ "solid": color.into() })
}

fn theme_s(color: &str) -> Value {
    json!({ "theme": color })
}

fn filled(when: Value, rect: Value, color: impl Into<Value>) -> Value {
    json!({ "when": when, "draw": { "box": { "rect": rect, "fill": solid(color) } } })
}

fn group(when: Value, rect: Value, ops: Vec<Value>) -> Value {
    json!({ "when": when, "draw": { "group": { "rect": rect, "ops": ops } } })
}

fn within(place: &str, mut op: Value) -> Value {
    op["within"] = json!(place);
    op
}

fn and(conditions: &Value, also: &Value) -> Value {
    let also: &Map<String, Value> = also.as_object().expect("a condition");
    conditions
        .as_array()
        .expect("conditions")
        .iter()
        .map(|one| {
            let mut one = one.clone();
            one.as_object_mut()
                .expect("a condition")
                .extend(also.clone());
            one
        })
        .collect()
}

fn falling(top: Value, bottom: Value) -> Value {
    json!({ "linear": { "from": [0.5, 0.0], "to": [0.5, 1.0], "colors": [top, bottom] } })
}

fn own_glow() -> Value {
    json!({ "look_offset": 1.0, "look_blur": 1.0, "look_spread": 1.0, "color": "glow" })
}

fn own_box(shape: Value) -> Value {
    json!({ "draw": { "box": {
        "corners": shape,
        "fill": solid("face"),
        "edge": { "width": { "edge": 1.0 }, "color": "border" },
        "glow": own_glow(),
    }}})
}

fn cut(size: Value) -> Value {
    json!({ "form": "cut", "size": size })
}

fn round(least: f32) -> Value {
    json!({ "form": "round", "size": { "share": 0.5, "least": least } })
}

fn edge_inset() -> Value {
    json!({ "corner": 1.0, "least": 1.0 })
}

fn inset_or_edge() -> Value {
    json!({ "corner": 1.0, "least": 1.0, "floor": { "edge": 1.0 } })
}

fn edge() -> Value {
    json!({ "edge": 1.0, "least": 1.0 })
}

fn leaded(face: &str, strength: f32, from: &str) -> Value {
    json!({ "cycle": [
        { "mix": [face, from, strength] },
        { "mix": [face, "secondary", strength] },
        { "mix": [face, "success", strength] },
    ]})
}

fn rail(side: &str, when: Value, thickness: Value, color: Value) -> Value {
    json!({ "when": when, "draw": { "edge_band": {
        "side": side,
        "offset": { "edge": 1.0, "least": 1.0 },
        "start": { "corner": 1.0, "least": 1.0 },
        "end": { "corner": 1.0, "least": 1.0 },
        "thickness": thickness,
        "color": color,
    }}})
}

fn glass_button() -> Value {
    let room = json!({ "edge": 2.0, "px": 4.0, "least": 6.0 });
    let held = json!([{ "pressed": true, "disabled": false, "faced": true, "room": room }]);
    let held_still = json!([{ "pressed": true, "disabled": false, "faced": true,
        "room": room, "hovered": false, "selected": false }]);
    let held_lit = json!([
        { "pressed": true, "disabled": false, "faced": true, "room": room, "hovered": true },
        { "pressed": true, "disabled": false, "faced": true, "room": room, "selected": true },
    ]);
    let lit = json!([
        { "pressed": false, "disabled": false, "faced": true, "room": room, "hovered": true },
        { "pressed": false, "disabled": false, "faced": true, "room": room, "selected": true },
    ]);
    let rest = json!([{ "pressed": false, "disabled": false, "faced": true, "room": room,
        "hovered": false, "selected": false }]);
    let thin = json!({ "px": 1.0 });
    let deep = json!({ "share": 0.2, "least": 1.0, "most": 2.0 });
    json!([
        { "draw": "standard" },
        rail("top", held.clone(), thin.clone(), json!({ "mix": ["face", "shadow", 0.45] })),
        rail("bottom", held_still, thin.clone(), json!({ "mix": ["face", "highlight", 0.32] })),
        rail("bottom", held_lit, deep.clone(), json!({ "mix": ["face", "highlight", 0.32] })),
        rail("top", lit.clone(), thin.clone(), json!({ "mix": ["face", "highlight", 0.36] })),
        rail("bottom", lit, deep, json!({ "mix": ["face", "accent", 0.72] })),
        rail("top", rest.clone(), thin.clone(), json!({ "mix": ["face", "highlight", 0.24] })),
        rail("bottom", rest, thin, json!({ "mix": ["face", "shadow", 0.42] })),
    ])
}

fn glass_tab() -> Value {
    let chosen = json!([{ "selected": true, "disabled": false, "faced": true, "min_height": 6.0 }]);
    let crest = json!({ "share": 0.25, "least": 1.0, "most": 2.0 });
    json!([
        { "draw": "standard" },
        { "when": chosen, "draw": { "box": {
            "rect": { "trim_x": { "px": 1.0 }, "y": crest, "height": { "share": 0.5, "least": 2.0 } },
            "fill": { "linear": { "from": [0.5, 0.0], "to": [0.5, 1.0],
                "colors": [{ "mix": ["transparent", "accent", 0.24] }, "transparent"] } },
        }}},
        { "when": chosen, "draw": { "group": {
            "rect": { "trim_x": { "corner": 1.0, "least": 1.0 } },
            "ops": [{ "when": [{ "min_width": 9.0 }], "draw": { "repeat": {
                "rect": { "y": { "px": 1.0 }, "height": crest },
                "axis": "x",
                "cells": { "count": 3 },
                "gap": { "px": 1.0 },
                "gap_color": { "mix": ["face", { "theme": "shadow" }, 0.8] },
                "ops": [{ "draw": { "box": { "fill": { "solid": leaded("face", 0.88, "accent") } } } }],
            }}}],
        }}},
        { "when": [{ "hovered": true, "selected": false, "disabled": false, "faced": true }],
          "draw": { "edge_band": { "side": "top", "offset": { "px": 1.0 }, "thickness": { "px": 1.0 },
            "start": { "corner": 1.0, "least": 1.0 }, "end": { "corner": 1.0, "least": 1.0 },
            "color": { "mix": ["face", "accent", 0.55] } }}},
    ])
}

fn glass_card() -> Value {
    let inset = json!({ "corner": 1.0, "least": 2.0, "floor": { "edge": 1.0, "px": 1.0 } });
    let room = json!({ "edge": 2.0, "px": 4.0, "least": 6.0 });
    let strip = |thickness: f32, color: Value| {
        json!({ "edge_band": { "side": "left", "offset": { "edge": 1.0, "least": 1.0 },
            "thickness": { "px": thickness }, "color": color,
            "start": inset, "end": inset } })
    };
    json!([
        { "draw": "standard" },
        rail("top", json!([{ "faced": true, "room": room }]), json!({ "px": 1.0 }),
            json!({ "mix": ["face", { "theme": "highlight" }, 0.22] })),
        { "when": [{ "selected": true, "faced": true, "min_height": 8.0 }], "draw": strip(2.0, json!("accent")) },
        { "when": [{ "hovered": true, "selected": false, "faced": true, "min_height": 8.0 }],
          "draw": strip(1.0, json!({ "mix": ["face", "accent", 0.55] })) },
    ])
}

fn glass_progress() -> Value {
    let panes = json!({ "cycle": [
        "mark",
        { "mix": ["mark", "secondary", 0.65] },
        { "mix": ["mark", "success", 0.65] },
        { "mix": ["mark", "error", 0.65] },
        { "mix": ["mark", "warning", 0.65] },
    ]});
    json!([
        { "draw": { "box": { "corners": { "form": "look" }, "fill": { "solid": "rest" } } } },
        { "within": "filled", "draw": { "repeat": {
            "axis": "x",
            "cells": { "every": { "size": { "cross": 2.0, "px": 2.0, "least": 4.0 } } },
            "gap": { "cross": 0.166_666_67, "least": 1.0 },
            "gap_color": { "theme": "shadow" },
            "ops": [
                { "draw": { "box": { "corners": { "form": "look" }, "fill": { "solid": panes } } } },
                { "when": [{ "min_width": 3.0, "min_height": 4.0 }], "draw": { "edge_band": {
                    "side": "top", "offset": { "px": 1.0 }, "thickness": { "px": 1.0 },
                    "start": { "px": 1.0 }, "end": { "px": 1.0 },
                    "color": { "mix": [panes, { "theme": "highlight" }, 0.35] } }}},
            ],
        }}},
    ])
}

fn glass_switch() -> Value {
    let faceted =
        |size: f32, least: f32| json!({ "form": "cut", "size": { "share": size, "least": least } });
    let knob = |glow: Value, when: Value| {
        json!({ "when": when, "within": "thumb", "draw": { "box": {
            "corners": faceted(0.416_666_67, 1.5),
            "fill": { "solid": "mark" },
            "edge": { "width": { "px": 1.0 }, "color": { "mix": ["mark", { "theme": "shadow" }, 0.72] } },
            "glow": glow,
        }}})
    };
    let core = |when: Value, color: Value| {
        json!({ "when": when, "within": "thumb", "draw": { "box": {
            "rect": { "align_x": "center", "align_y": "center",
                "width": { "share": 0.333_333_34, "least": 2.0 },
                "height": { "share": 0.333_333_34, "least": 2.0 } },
            "corners": faceted(0.5, 1.0),
            "fill": { "solid": color },
        }}})
    };
    let on = json!([{ "selected": true, "disabled": false }]);
    let off = json!([{ "selected": false, "disabled": false, "min_height": 8.0 }]);
    json!([
        { "draw": { "box": {
            "corners": { "form": "cut",
                "size": { "share": 0.333_333_34, "least": 2.0, "most": 8.0 } },
            "fill": { "solid": "face" },
            "edge": { "width": { "edge": 1.0 }, "color": "border" },
            "glow": { "look_offset": 1.0, "look_blur": 1.0, "look_spread": 1.0, "color": "glow" },
        }}},
        { "when": on, "within": "filled", "draw": { "repeat": {
            "rect": { "trim_x": { "px": 1.0 }, "trim_y": { "px": 1.0 } },
            "axis": "x",
            "cells": { "count": 3 },
            "gap": { "px": 1.0 },
            "gap_color": { "mix": ["face", { "theme": "shadow" }, 0.8] },
            "ops": [{ "draw": { "box": { "fill": { "solid": leaded("face", 0.55, "success") } } } }],
        }}},
        knob(json!({ "blur": 6.0, "color": { "with_alpha": ["warning", 0.470_588_24] } }), on.clone()),
        knob(Value::Null, json!([{ "selected": false }, { "disabled": true }])),
        core(on, json!({ "mix": ["mark", "warning", 0.55] })),
        core(off, json!({ "mix": ["mark", "accent", 0.35] })),
    ])
}

fn raised(kind_pushes: bool) -> Value {
    let bands = |when: Value, lit: &str, shaded: &str| {
        [
            ("bottom", shaded),
            ("right", shaded),
            ("top", lit),
            ("left", lit),
        ]
        .map(|(side, color)| {
            json!({ "when": when, "draw": { "edge_band": {
                "side": side, "thickness": { "bevel": 1.0, "least": 1.0 }, "color": color,
            }}})
        })
    };
    let mut ops = vec![json!({ "draw": { "box": { "fill": { "solid": "face" } } } })];
    if kind_pushes {
        ops.extend(bands(json!([{ "pressed": false }]), "highlight", "shadow"));
        ops.extend(bands(json!([{ "pressed": true }]), "shadow", "highlight"));
    } else {
        ops.extend(bands(json!([]), "highlight", "shadow"));
    }
    Value::Array(ops)
}

fn blocks() -> Value {
    json!([
        { "draw": { "box": { "corners": { "form": "look" }, "fill": { "solid": "rest" } } } },
        { "within": "filled", "draw": { "repeat": {
            "axis": "x",
            "cells": { "every": { "size": { "cross": 2.0, "least": 1.0 } } },
            "gap": { "cross": 0.5, "least": 1.0 },
            "ops": [{ "draw": { "box": {
                "corners": { "form": "look" }, "fill": { "solid": "mark" } } } }],
        }}},
    ])
}

fn panes(face: &Value, first: &str, strength: f32, from: usize) -> Value {
    let colors = [first, "secondary", "success", "error", "warning"];
    let panes: Vec<Value> = (0..5)
        .map(|index| mix(face.clone(), colors[(index + from) % 5], strength))
        .collect();
    json!({ "cycle": panes })
}

struct Leaded<'a> {
    face: Value,
    first: &'a str,
    strength: f32,
    from: usize,
    lead: f32,
}

impl Leaded<'_> {
    fn strip(&self, when: Value, rect: Value, axis: &str, cells: Value) -> Value {
        json!({ "when": when, "draw": { "repeat": {
            "rect": rect,
            "axis": axis,
            "cells": cells,
            "gap": px(1.0),
            "gap_color": mix(self.face.clone(), theme_s("shadow"), self.lead),
            "ops": [filled(json!([]), json!({}),
                panes(&self.face, self.first, self.strength, self.from))],
        }}})
    }
}

fn crown(count: u32, strength: f32) -> Value {
    let deep = json!({ "share": 1.0 / 7.0, "least": 2.0, "most": 3.0 });
    let under = json!({ "edge": 1.0, "least": 1.0, "plus": deep });
    let glass = Leaded {
        face: json!("rest"),
        first: "accent",
        strength,
        from: 0,
        lead: 0.80,
    };
    json!([
        { "draw": "standard" },
        group(
            json!([{ "min_height": 0.0, "room": { "edge": 2.0, "px": 6.0, "least": 8.0 } }]),
            json!({ "trim_x": edge_inset() }),
            vec![
                glass.strip(
                    json!([{ "min_width": (count * 3).max(5) as f32 }]),
                    json!({ "y": edge(), "height": deep }),
                    "x",
                    json!({ "count": count }),
                ),
                filled(
                    json!([{ "min_width": 5.0 }]),
                    json!({ "y": under, "height": px(1.0) }),
                    mix("rest", "warning", (strength * 0.52).clamp(0.18, 0.55)),
                ),
            ],
        ),
    ])
}

fn glass_field() -> Value {
    let open = json!({ "disabled": false, "faced": true, "min_width": 12.0,
        "room": { "edge": 2.0, "px": 4.0, "least": 6.0 } });
    let foot = |deep: f32| json!({ "align_y": "end", "y": edge(), "height": px(deep) });
    let gem = |side: &str| {
        json!({ "when": [{ "focused": true, "min_width": 14.0 }], "draw": { "box": {
            "rect": { "align_x": side, "align_y": "end", "y": edge(),
                "width": px(3.0), "height": px(3.0) },
            "corners": cut(px(1.5)),
            "fill": solid("warning"),
        }}})
    };
    json!([
        { "draw": "standard" },
        group(json!([open]), json!({ "trim_x": inset_or_edge() }), vec![
            filled(json!([{ "min_width": 3.0 }]), json!({ "y": edge(), "height": px(1.0) }),
                mix("face", "shadow", 0.55)),
            filled(json!([{ "min_width": 3.0, "focused": true }]), foot(2.0),
                mix("accent", "warning", 0.35)),
            filled(json!([{ "min_width": 3.0, "focused": false, "hovered": true }]), foot(1.0),
                mix("face", "accent", 0.55)),
            filled(json!([{ "min_width": 3.0, "focused": false, "hovered": false }]), foot(1.0),
                mix("face", "highlight", 0.22)),
            gem("start"),
            gem("end"),
        ]),
    ])
}

fn glass_check_box() -> Value {
    let large = json!({ "disabled": false, "min_width": 6.0, "min_height": 6.0 });
    let line = json!({
        "x": { "share": 0.25, "cap": edge_inset() },
        "width": { "share": 1.0, "less": { "share": 0.5, "cap": { "corner": 2.0, "least": 2.0 } } },
        "y": px(1.0),
        "height": px(1.0),
    });
    let jewel = |faced: bool, face: &str| {
        json!({ "when": [{ "selected": true, "disabled": false, "faced": faced }],
        "draw": { "box": {
            "rect": { "trim_x": px(2.0), "trim_y": px(2.0) },
            "corners": cut(px(1.5)),
            "fill": solid(mix(face, "secondary", 0.42)),
        }}})
    };
    let inner = json!({ "trim_x": px(4.0), "trim_y": px(4.0) });
    let icon = |families: &[&str], rect: &Value| {
        let when: Vec<_> = families
            .iter()
            .map(|family| json!({ "selected": true, "family": family }))
            .collect();
        json!({ "when": when, "draw": { "icon": { "rect": rect, "color": "mark" } } })
    };
    json!([
        own_box(json!({ "form": "look" })),
        filled(and(&json!([{ "faced": true }]), &large), line.clone(),
            mix("face", "highlight", 0.34)),
        filled(and(&json!([{ "faced": false }]), &large), line, mix("accent", "highlight", 0.34)),
        jewel(true, "face"),
        jewel(false, "accent"),
        { "when": [{ "selected": true, "family": "shell" }], "draw": { "box": {
            "rect": inner,
            "corners": cut(json!({ "share": 0.5, "least": 1.0 })),
            "fill": solid("mark"),
        }}},
        icon(&["widgets", "forms", "settings"], &inner),
        icon(&["mutator"], &json!({})),
    ])
}

fn glass_slider() -> Value {
    let faceted = cut(json!({ "short": 0.4, "least": 1.0, "most": 4.0 }));
    let mut mosaic = glass_progress()[1].clone();
    let text = mosaic.to_string().replace("\"mark\"", "\"selected\"");
    mosaic = serde_json::from_str(&text).expect("a mosaic");
    mosaic["draw"]["repeat"]["ops"][0]["draw"]["box"]["corners"] = faceted.clone();
    let handle = |when: Value, face: &str, glow: bool| {
        let glow = glow.then(
            || json!({ "blur": 8.0, "color": { "with_alpha": ["warning", 150.0_f32 / 255.0] } }),
        );
        within(
            "thumb",
            json!({ "when": when, "draw": { "box": {
                "corners": cut(json!({ "share": 0.5, "least": 1.5 })),
                "fill": solid(face),
                "edge": { "width": px(1.5), "color": mix(face, theme_s("shadow"), 0.72) },
                "glow": glow,
            }}}),
        )
    };
    let heart = |pressed: bool, face: &str| {
        let trim = json!({ "share": THIRD, "cap": { "cross": THIRD }, "least": 2.0 });
        within(
            "thumb",
            json!({ "when": [{ "pressed": pressed, "disabled": false,
                "min_width": 8.0, "min_height": 8.0 }],
            "draw": { "box": {
                "rect": { "trim_x": trim, "trim_y": trim },
                "corners": cut(json!({ "share": 0.5, "least": 1.0 })),
                "fill": solid(mix(face, "warning", 0.62)),
            }}}),
        )
    };
    let mut track = own_box(faceted);
    track["draw"]["box"]["fill"] = solid("rest");
    json!([
        track,
        mosaic,
        handle(
            json!([{ "pressed": true, "disabled": false }]),
            "pressed",
            true
        ),
        handle(
            json!([{ "pressed": true, "disabled": true }]),
            "pressed",
            false
        ),
        handle(
            json!([{ "pressed": false, "hovered": true, "disabled": false }]),
            "mark",
            true
        ),
        handle(
            json!([{ "pressed": false, "hovered": false }, { "pressed": false, "disabled": true }]),
            "mark",
            false
        ),
        heart(true, "pressed"),
        heart(false, "mark"),
    ])
}

fn glass_scrollbar() -> Value {
    let thumb = |pressed: bool, face: &str| {
        json!({ "when": [{ "pressed": pressed }], "within": "thumb", "draw": { "box": {
            "corners": cut(json!({ "share": THIRD, "least": 1.0, "most": 4.0 })),
            "fill": solid(face),
            "edge": { "width": px(1.0), "color": mix(face, theme_s("shadow"), 0.7) },
        }}})
    };
    let spine = |pressed: bool, wide: bool, color: Value| {
        let (long, rect) = if wide {
            (
                "min_width",
                json!({ "trim_x": px(3.0), "align_y": "center", "height": px(1.0) }),
            )
        } else {
            (
                "min_height",
                json!({ "trim_y": px(3.0), "align_x": "center", "width": px(1.0) }),
            )
        };
        let mut when = json!({ "pressed": pressed, "wide": wide, "min_width": 4.0,
            "min_height": 4.0 });
        when[long] = json!(12.0);
        within("thumb", filled(json!([when]), rect, color))
    };
    let held = mix("pressed", "warning", 0.72);
    let loose = mix("mark", "warning", 0.42);
    json!([
        filled(json!([]), json!({}), "rest"),
        thumb(true, "pressed"),
        thumb(false, "mark"),
        spine(true, true, held.clone()),
        spine(true, false, held),
        spine(false, true, loose.clone()),
        spine(false, false, loose),
    ])
}

fn glass_menu_item() -> Value {
    let lit = json!([
        { "hovered": true, "disabled": false, "faced": true, "min_width": 12.0, "min_height": 6.0 },
        { "selected": true, "disabled": false, "faced": true, "min_width": 12.0, "min_height": 6.0 },
    ]);
    json!([
        { "draw": "standard" },
        group(lit.clone(), json!({ "trim_x": edge_inset() }), vec![
            filled(json!([{ "min_width": 5.0 }]), json!({ "height": px(1.0) }),
                mix("face", "highlight", 0.30)),
        ]),
        { "when": lit, "draw": { "box": {
            "rect": { "x": px(2.0), "align_y": "center",
                "width": { "cross": 0.5, "most": 3.0 }, "height": { "share": 0.5, "most": 3.0 } },
            "corners": cut(json!({ "share": 0.5, "least": 1.0 })),
            "fill": solid("warning"),
        }}},
    ])
}

fn glass_bubble() -> Value {
    let large =
        json!([{ "disabled": false, "faced": true, "min_width": 24.0, "min_height": 14.0 }]);
    let inset = json!({ "edge": 1.0, "px": 2.0, "least": 3.0, "floor": { "corner": 1.0 } });
    let pane = |color: &str| mix("face", color, 0.62);
    json!([
        { "draw": "standard" },
        group(large.clone(), json!({ "trim_x": inset_or_edge() }), vec![
            filled(json!([{ "min_width": 7.0 }]), json!({ "y": edge(), "height": px(1.0) }),
                mix("face", "highlight", 0.24)),
        ]),
        group(large, json!({ "trim_y": inset, "x": edge(), "width": px(2.0) }), vec![
            json!({ "when": [{ "min_height": 9.0 }], "draw": { "repeat": {
                "axis": "y",
                "cells": { "count": 3 },
                "gap": px(1.0),
                "gap_color": mix("face", "shadow", 0.80),
                "ops": [filled(json!([]), json!({}),
                    json!({ "cycle": [pane("accent"), pane("secondary"), pane("success")] }))],
            }}}),
        ]),
    ])
}

fn glass_bar() -> Value {
    let across = json!([{ "wide": true, "faced": true }]);
    let left = json!({ "share": 1.0, "less": edge() });
    let deep = json!({ "px": 3.0, "cap": left, "least": 1.0 });
    let glass = Leaded {
        face: json!("rest"),
        first: "accent",
        strength: 0.62,
        from: 0,
        lead: 0.80,
    };
    json!([
        { "draw": "standard" },
        { "when": across, "draw": { "box": {
            "rect": { "y": edge(), "height": { "share": THIRD, "least": 1.0 } },
            "fill": falling(mix("transparent", theme_s("highlight"), 0.14), json!("transparent")),
        }}},
        glass.strip(and(&across, &json!({ "min_width": 15.0 })),
            json!({ "y": edge(), "height": deep }), "x",
            json!({ "about": { "size": px(109.0), "least": 5, "most": 14 } })),
        filled(across, json!({ "y": { "edge": 1.0, "least": 1.0, "plus": deep }, "height": px(1.0) }),
            mix("rest", "warning", 0.34)),
        { "when": [{ "wide": false, "faced": true }], "draw": { "repeat": {
            "rect": { "x": edge(), "width": { "px": 2.0, "cap": left, "least": 1.0 } },
            "axis": "y",
            "cells": { "about": { "size": px(120.0), "least": 4, "most": 12 } },
            "ops": [filled(json!([]), json!({}), panes(&json!("rest"), "accent", 0.52, 0))],
        }}},
    ])
}

fn glass_bar_button() -> Value {
    let light = |when: Value, share: f32| {
        filled(
            and(&when, &json!({ "min_width": 2.0, "min_height": 6.0 })),
            json!({ "y": px(1.0), "height": px(1.0) }),
            mix("face", theme_s("highlight"), share),
        )
    };
    let beacon = |when: Value, chosen: bool, color: &str| {
        let (rect, color) = if chosen {
            (
                json!({ "align_y": "end", "y": px(1.0), "height": px(2.0) }),
                json!(color),
            )
        } else {
            (
                json!({ "align_x": "center", "align_y": "end", "y": px(1.0), "height": px(1.0),
                    "width": { "share": 0.6, "least": 2.0 } }),
                mix("face", color, 0.72),
            )
        };
        filled(
            and(&when, &json!({ "min_width": 3.0, "min_height": 6.0 })),
            rect,
            color,
        )
    };
    json!([
        { "draw": "standard" },
        group(json!([{ "faced": true }]), json!({ "trim_x": edge_inset() }), vec![
            light(json!([{ "selected": true }, { "hovered": true }]), 0.34),
            light(json!([{ "selected": false, "hovered": false }]), 0.18),
            beacon(json!([{ "selected": true, "pressed": true }]), true, "success"),
            beacon(json!([{ "selected": true, "pressed": false }]), true, "accent"),
            beacon(json!([{ "selected": false, "pressed": true }]), false, "success"),
            beacon(json!([{ "selected": false, "pressed": false, "hovered": true }]), false, "accent"),
        ]),
    ])
}

fn glass_title_bar() -> Value {
    let mut ops = Vec::new();
    for lit in [true, false] {
        let pick = |on: f32, off: f32| if lit { on } else { off };
        let when = json!([{ "focused": lit, "min_width": 11.0, "min_height": 7.0 }]);
        ops.push(json!({ "when": when, "draw": { "box": {
            "rect": { "x": edge_inset(), "y": px(1.0),
                "width": { "share": 1.0, "less": edge_inset() },
                "height": { "share": THIRD, "least": 1.0 } },
            "fill": falling(mix("transparent", theme_s("highlight"), pick(0.16, 0.08)),
                json!("transparent")),
        }}}));
        let deep = json!({ "share": 0.25, "least": 2.0, "most": 3.0 });
        let inset = json!({ "corner": 1.0, "px": 2.0, "least": 6.0 });
        let glass = Leaded {
            face: json!("rest"),
            first: "accent",
            strength: pick(0.90, 0.42),
            from: 0,
            lead: 0.80,
        };
        ops.push(group(
            when.clone(),
            json!({ "x": inset, "width": { "share": 1.0, "px": -4.0, "less": inset },
                "height": { "share": 1.0, "px": -2.0 } }),
            vec![
                glass.strip(
                    json!([{ "min_width": 16.0 }]),
                    json!({ "y": px(1.0), "height": deep }),
                    "x",
                    json!({ "about": { "size": px(39.0), "least": 5, "most": 12 } }),
                ),
                filled(
                    json!([{ "min_width": 16.0 }]),
                    json!({ "y": { "px": 1.0, "plus": deep }, "height": px(1.0) }),
                    mix("rest", "warning", pick(0.58, 0.24)),
                ),
            ],
        ));
        if lit {
            let tint = mix("secondary", "warning", 0.35);
            ops.push(json!({ "when": when, "draw": { "box": {
                "rect": { "align_y": "end", "y": px(2.0),
                    "height": { "share": 1.0, "px": -7.0, "least": 1.0 } },
                "fill": falling(json!("transparent"), mix("transparent", tint, 0.24)),
            }}}));
        }
        let trim = if lit {
            mix("accent", "warning", 0.42)
        } else {
            mix("rest", "accent", 0.36)
        };
        ops.push(within(
            "foot",
            filled(
                json!([{ "focused": lit }]),
                json!({ "align_y": "end", "height": px(2.0) }),
                trim,
            ),
        ));
    }
    Value::Array(ops)
}

fn lit_button(inset: f32, least: f32, ops: &[Value]) -> Value {
    let lit = json!([{ "hovered": true }, { "pressed": true }]);
    let inner = json!([{ "min_width": least, "min_height": least }]);
    json!([
        { "draw": "standard" },
        group(lit, json!({ "trim_x": px(inset), "trim_y": px(inset) }), vec![
            json!({ "when": inner, "draw": { "group": { "rect": {}, "ops": ops } } }),
        ]),
    ])
}

fn glass_frame(kind: &str) -> Value {
    let lit = kind == "focus_border";
    let alive = json!([{ "room": { "outline": 2.0, "px": 1.0 } }]);
    let roomy = json!([{ "room": { "outline": 2.0, "px": 32.0 } }]);
    let deep = json!([{ "room": { "outline": 2.0, "px": 1.0 }, "min_outline": 3.0 }]);
    let lead = |share: f32| mix("panel", theme_s("shadow"), share);
    let gilt = json!({ "outline": 1.0, "px": -2.0, "least": 0.0, "most": 1.0 });
    let glass = json!({ "share": 1.0, "less": gilt });
    let strip = |place: &str, outward: bool| {
        let level = matches!(place, "top" | "bottom");
        let at = if outward { gilt.clone() } else { json!({}) };
        let (axis, rect, least, cells, strength, from, lead) = if level {
            (
                "x",
                json!({ "y": at, "height": glass }),
                json!({ "min_width": 15.0 }),
                json!({ "about": { "size": px(47.0), "least": 5, "most": 15,
                    "of": { "share": 1.0, "outline": -2.0 } } }),
                if place == "top" { 0.88 } else { 0.82 },
                0,
                0.80,
            )
        } else {
            (
                "y",
                json!({ "x": at, "width": glass }),
                json!({ "min_height": 12.0 }),
                json!({ "about": { "size": px(47.0), "least": 4, "most": 12 } }),
                0.82,
                2,
                0.84,
            )
        };
        let glass = Leaded {
            face: json!("panel"),
            first: "rest",
            strength,
            from,
            lead,
        };
        within(place, glass.strip(and(&alive, &least), rect, axis, cells))
    };
    let rule = |place: &str, side: &str| {
        within(
            place,
            json!({ "when": deep, "draw": { "edge_band": { "side": side, "thickness": px(1.0),
                "color": mix("warning", "rest", 0.35) } } }),
        )
    };
    let mut ops: Vec<Value> = lit
        .then(|| json!({ "when": alive, "draw": { "box": { "glow": own_glow() } } }))
        .into_iter()
        .collect();
    ops.extend([
        filled(alive.clone(), json!({}), lead(0.86)),
        strip("top", true),
        rule("top", "top"),
        strip("bottom", false),
        rule("bottom", "bottom"),
        strip("left", true),
        strip("right", false),
    ]);
    let light = || theme_s("highlight");
    let pearl = |place: &str, across: &str, down: &str, bud: &str| {
        let size = json!({ "outline": 1.0, "px": 3.0, "least": 5.0, "most": 7.0 });
        let core =
            json!({ "outline": 1.0, "px": 3.0, "least": 5.0, "most": 7.0, "plus": px(-2.0) });
        let level = matches!(place, "top" | "bottom");
        let along = if level { 1.0 } else { 0.0 };
        let at = |inset: f32, size: &Value| {
            json!({ "align_x": across, "align_y": down,
                "x": { "outline": along, "px": inset }, "y": px(inset),
                "width": size, "height": size })
        };
        [
            within(
                place,
                json!({ "when": roomy, "draw": { "box": {
                    "rect": at(0.0, &size),
                    "corners": round(1.0),
                    "fill": solid(lead(0.85)),
                    "edge": { "width": px(1.0), "color": mix("warning", light(), 0.22) },
                }}}),
            ),
            within(
                place,
                json!({ "when": roomy, "draw": { "box": {
                    "rect": at(1.0, &core),
                    "corners": round(0.5),
                    "fill": solid(mix(bud, light(), 0.28)),
                }}}),
            ),
        ]
    };
    let medallion = |place: &str, across: &str, down: &str, jewel: &str| {
        let size = json!({ "outline": 3.0, "px": 3.0, "least": 10.0, "most": 14.0 });
        let rect = json!({ "align_x": across, "align_y": down, "width": size, "height": size });
        within(
            place,
            group(
                roomy.clone(),
                rect,
                vec![
                    json!({ "draw": { "box": {
                        "corners": round(1.0),
                        "fill": solid(lead(0.88)),
                        "edge": { "width": px(1.0), "color": mix("warning", light(), 0.25) },
                        "glow": lit.then(|| {
                            json!({ "look_blur": 0.65, "least_blur": 4.0, "color": "glow" })
                        }),
                    }}}),
                    json!({ "draw": { "box": {
                        "rect": { "trim_x": px(2.0), "trim_y": px(2.0) },
                        "corners": round(1.0),
                        "fill": { "radial": { "center": [0.38, 0.35], "radius": 0.72,
                            "colors": [mix(jewel, light(), 0.72), jewel] } },
                    }}}),
                    json!({ "draw": { "box": {
                        "rect": { "align_x": "center", "align_y": "center",
                            "width": px(3.0), "height": px(3.0) },
                        "corners": cut(json!({ "share": 0.5, "least": 0.5 })),
                        "fill": solid(light()),
                    }}}),
                ],
            ),
        )
    };
    for (mount, [level, across], [upright, down], jewel, bud) in [
        (
            "top_left",
            ["top", "start"],
            ["left", "start"],
            "error",
            "warning",
        ),
        (
            "top_right",
            ["top", "end"],
            ["right", "start"],
            "warning",
            "secondary",
        ),
        (
            "bottom_right",
            ["bottom", "end"],
            ["right", "end"],
            "success",
            "rest",
        ),
        (
            "bottom_left",
            ["bottom", "start"],
            ["left", "end"],
            "secondary",
            "error",
        ),
    ] {
        let against = |place: &str| {
            if matches!(place, "top" | "left") {
                "end"
            } else {
                "start"
            }
        };
        ops.extend(pearl(level, across, against(level), bud));
        ops.extend(pearl(upright, against(upright), down, bud));
        ops.push(medallion(mount, against(upright), against(level), jewel));
    }
    let key = json!({ "outline": 2.0, "px": 1.0, "least": 6.0, "most": 8.0 });
    for (place, across, down, jewel) in [
        ("top", "center", "end", "rest"),
        ("bottom", "center", "start", "warning"),
        ("left", "end", "center", "secondary"),
        ("right", "start", "center", "success"),
    ] {
        ops.push(within(
            place,
            json!({ "when": roomy, "draw": { "box": {
                "rect": { "align_x": across, "align_y": down, "width": key, "height": key },
                "corners": cut(json!({ "share": 0.5, "least": 1.0 })),
                "fill": solid(mix(jewel, "warning", 0.22)),
                "edge": { "width": px(1.0), "color": lead(0.86) },
            }}}),
        ));
    }
    Value::Array(ops)
}

fn lattice(apart: f32, boss: Option<Value>) -> Value {
    let mut marks = vec![
        json!({ "rect": { "width": px(1.0) }, "color": "mark" }),
        json!({ "rect": { "height": px(1.0) }, "color": "mark" }),
    ];
    marks.extend(boss);
    json!([{ "draw": { "tiles": { "across": px(apart), "down": px(apart), "marks": marks } } }])
}

fn glass_curtain() -> Value {
    lattice(
        72.0,
        Some(
            json!({ "rect": { "width": px(3.0), "height": px(3.0) }, "crossing": true,
            "color": mix("mark", "accent", 0.40) }),
        ),
    )
}

fn bands(when: &Value, lit: &Value, shaded: &Value, thickness: &Value) -> Vec<Value> {
    [
        ("bottom", shaded),
        ("right", shaded),
        ("top", lit),
        ("left", lit),
    ]
    .map(|(side, color)| {
        json!({ "when": when, "draw": { "edge_band": {
            "side": side, "thickness": thickness, "color": color } } })
    })
    .into()
}

fn bevel_depth() -> Value {
    json!({ "bevel": 1.0, "least": 1.0 })
}

fn bevelled(kind: &str) -> Value {
    let always = json!([]);
    let mut written = json!({});
    let (light, shade) = (json!("highlight"), json!("shadow"));
    let mut ops = vec![filled(json!([]), json!({}), "face")];
    match kind {
        "button" => {
            let inset = json!({ "bevel": 1.0, "px": 1.0, "least": 2.0 });
            let mut ops = raised(true);
            ops.as_array_mut().unwrap().push(group(
                json!([{ "focused": false }]),
                json!({ "trim_x": inset, "trim_y": inset }),
                bands(
                    &always,
                    &json!("border"),
                    &json!("border"),
                    &json!({ "edge": 1.0 }),
                ),
            ));
            return json!({
                "content": { "when": [{ "pressed": true }], "x": 1.0, "y": 1.0 },
                "focus": { "inset": inset, "corners": {} },
                "ops": ops,
            });
        }
        "field" => {
            ops.extend(bands(&always, &shade, &light, &bevel_depth()));
            let pointed = json!([{ "hovered": true, "focused": false }]);
            let line = json!("border");
            ops.extend(bands(&pointed, &line, &line, &px(1.0)));
            written = json!({ "focus": { "corners": {} } });
        }
        "tab" => {
            ops.extend(bands(&always, &light, &shade, &bevel_depth()));
            ops.push(filled(
                json!([{ "selected": true, "faced": true }]),
                json!({ "trim_x": { "bevel": 1.0 }, "align_y": "end", "height": { "bevel": 1.0 } }),
                "face",
            ));
        }
        "dialog" => {
            ops.extend(bands(&always, &light, &shade, &bevel_depth()));
            let lifted = mix("rest", "highlight", 0.4);
            ops.push(group(
                json!([]),
                json!({ "trim_x": px(1.0), "trim_y": px(1.0) }),
                bands(&always, &lifted, &shade, &bevel_depth()),
            ));
        }
        "scrollbar" => {
            ops = vec![filled(json!([]), json!({}), "rest")];
            for (pressed, face) in [(true, "pressed"), (false, "mark")] {
                let when = json!([{ "pressed": pressed }]);
                ops.push(within("thumb", filled(when, json!({}), face)));
            }
            ops.extend(
                bands(&always, &light, &shade, &bevel_depth())
                    .into_iter()
                    .map(|band| within("thumb", band)),
            );
        }
        _ => ops.extend(bands(&always, &light, &shade, &bevel_depth())),
    }
    if kind == "menu_panel" {
        written["drop_shadow"] = json!(true);
    }
    written["ops"] = Value::Array(ops);
    written
}

fn hem() -> Value {
    let double = json!({ "share": 1.0, "px": -35.0, "cap": { "cross": 1.0, "px": -35.0 },
        "least": 0.0, "most": 1.0 });
    let deep = json!({ "outline": 1.0, "px": 1.0, "least": 2.0 });
    let raised = json!({ "outline": 1.0, "px": 1.0, "least": 2.0, "plus": double });
    let mut ops = vec![json!({ "draw": "standard" })];
    for (states, contrast) in [
        (json!([{ "pressed": true }, { "selected": true }]), 0.86_f32),
        (
            json!([{ "pressed": false, "selected": false, "hovered": true }]),
            0.70,
        ),
        (
            json!([{ "pressed": false, "selected": false, "hovered": false }]),
            0.48,
        ),
    ] {
        let thread = mix("face", "accent", contrast);
        let splice = mix("face", theme_s("page"), (contrast + 0.13).min(1.0));
        let mut stitches = Vec::new();
        for n in 0..4 {
            let when =
                |height: f32| json!([{ "min_width": 12.0 * (n + 1) as f32, "min_height": height }]);
            let inset = if n % 2 == 1 { &raised } else { &deep };
            let at = |side: &str, height: Value| {
                json!({ "align_x": side, "align_y": if side == "end" { "end" } else { "start" },
                    "x": px(6.0 * n as f32), "width": px(4.0), "y": inset, "height": height })
            };
            if n == 0 {
                let thick = json!({ "px": 1.0, "plus": double });
                stitches.push(filled(when(18.0), at("end", thick), splice.clone()));
                let two = json!({ "plus": double, "floor": double });
                let one = json!({ "px": 1.0, "less": double });
                stitches.push(filled(when(26.0), at("start", two), splice.clone()));
                stitches.push(filled(when(26.0), at("start", one), thread.clone()));
            } else {
                stitches.push(filled(when(18.0), at("end", px(1.0)), thread.clone()));
                stitches.push(filled(when(26.0), at("start", px(1.0)), thread.clone()));
            }
        }
        ops.push(group(
            and(
                &states,
                &json!({ "disabled": false, "faced": true, "max_outline": 2.0 }),
            ),
            json!({ "trim_x": { "corner": 1.0, "px": 2.0, "least": 5.0 } }),
            stitches,
        ));
    }
    Value::Array(ops)
}

fn seam(upper: bool, lower: bool, focused: bool) -> Vec<Value> {
    let pick = |on: f32, off: f32| if focused { on } else { off };
    let binding = mix("rest", theme_s("accent"), pick(0.42, 0.24));
    let yarn = mix("rest", theme_s("accent"), pick(0.86, 0.54));
    let splice = mix("rest", theme_s("page"), pick(1.0, 0.7));
    let wide = json!([{ "min_width": 12.0 }]);
    let top = |y: f32, deep: f32| json!({ "y": px(y), "height": px(deep) });
    let foot = |y: f32, deep: f32| json!({ "align_y": "end", "y": px(y), "height": px(deep) });
    let mut ops = Vec::new();
    let mut stitches = Vec::new();
    let mut ends = Vec::new();
    let mut cap = |rect: Value| {
        for side in ["start", "end"] {
            let mut rect = rect.clone();
            rect["align_x"] = json!(side);
            rect["width"] = px(3.0);
            ends.push(filled(wide.clone(), rect, splice.clone()));
        }
    };
    if upper {
        ops.push(filled(wide.clone(), top(2.0, 2.0), binding.clone()));
        for (y, hidden) in [(2.0, 1), (3.0, 0)] {
            for (when, thread) in [
                (
                    json!([{ "first_cell": true, "ends": 2 }, { "last_cell": true, "ends": 2 }]),
                    &splice,
                ),
                (
                    json!([{ "first_cell": false, "last_cell": false, "ends": 2 }]),
                    &yarn,
                ),
            ] {
                let mut colors = vec![thread.clone(); 2];
                colors[hidden] = json!("transparent");
                let mut rect = top(y, 1.0);
                rect["width"] = json!({ "share": 0.5 });
                stitches.push(filled(when, rect, json!({ "cycle": colors })));
            }
        }
        cap(top(2.0, 2.0));
    }
    if lower {
        ops.push(filled(wide.clone(), foot(2.0, 1.0), binding));
        let mut rect = foot(3.0, 1.0);
        rect["x"] = json!({ "share": 0.5 });
        rect["width"] = json!({ "share": 1.0, "px": -1.0, "less": { "share": 0.5 } });
        stitches.push(filled(json!([]), rect, yarn));
        cap(foot(2.0, 2.0));
    }
    ops.push(json!({ "when": wide, "draw": { "repeat": {
        "axis": "x",
        "cells": { "about": { "size": px(11.0), "least": 1, "most": 56 } },
        "ops": stitches,
    }}}));
    ops.extend(ends);
    ops
}

fn woven(kind: &str) -> Value {
    let inset = json!({ "trim_x": { "corner": 1.0, "px": 2.0, "least": 5.0 } });
    match kind {
        "bar" => {
            let strip =
                json!({ "width": { "share": 1.0, "less": { "share": THIRD, "most": 144.0 } } });
            let when = json!([{ "wide": true, "faced": true, "min_height": 18.0 }]);
            json!([
                { "draw": "standard" },
                group(when, strip, vec![group(json!([]), inset, seam(true, true, false))]),
            ])
        }
        "title_bar" => [(true, "head"), (false, "foot")]
            .into_iter()
            .flat_map(|(upper, place)| [true, false].map(|focused| (upper, place, focused)))
            .map(|(upper, place, focused)| {
                let when = json!([{ "marks": true, "focused": focused, "faced": true,
                    "room": px(18.0) }]);
                within(
                    place,
                    group(when, inset.clone(), seam(upper, !upper, focused)),
                )
            })
            .collect(),
        _ => hem(),
    }
}

fn brackets(kind: &str) -> Value {
    let arm = json!({ "short": 0.5, "cap": { "short": 0.25, "floor": { "outline": 3.0 } },
        "floor": { "outline": 1.0 } });
    let mut rest = arm.clone();
    rest["less"] = json!({ "outline": 1.0 });
    let arms = [
        ("top", "start"),
        ("left", "start"),
        ("top", "end"),
        ("right", "start"),
        ("bottom", "end"),
        ("right", "end"),
        ("bottom", "start"),
        ("left", "end"),
    ]
    .map(|(place, side)| {
        let rect = if matches!(place, "top" | "bottom") {
            json!({ "align_x": side, "width": arm })
        } else {
            json!({ "align_y": side, "height": rest })
        };
        (place, rect)
    });
    let lit = if kind == "focus_border" {
        &arms[..]
    } else {
        &[]
    };
    let glows = lit.iter().map(|(place, rect)| {
        within(
            place,
            json!({ "draw": { "box": { "rect": rect, "glow": own_glow() } } }),
        )
    });
    let lines = arms
        .iter()
        .map(|(place, rect)| within(place, filled(json!([]), rect.clone(), "rest")));
    glows.chain(lines).collect()
}

fn sight() -> Value {
    let quarter = json!({ "share": 0.25, "cap": { "cross": 0.25 }, "least": 3.0 });
    let arm = json!({ "share": 0.5, "cap": { "cross": 0.5, "cap": quarter }, "least": 1.0 });
    let mut rest = arm.clone();
    rest["less"] = px(1.0);
    let mut ops = Vec::new();
    for (across, down) in [
        ("start", "start"),
        ("end", "start"),
        ("end", "end"),
        ("start", "end"),
    ] {
        ops.push(filled(
            json!([]),
            json!({ "align_x": across, "align_y": down, "width": arm, "height": px(1.0) }),
            "mark",
        ));
        ops.push(filled(
            json!([]),
            json!({ "align_x": across, "align_y": down, "y": px(1.0),
                "width": px(1.0), "height": rest }),
            "mark",
        ));
    }
    lit_button(2.0, 1.0, &ops)
}

fn readout() -> Value {
    let quiet = || mix("rest", "mark", 0.35);
    let reserved = |op: Value| within("reserved", op);
    let lamp = json!({ "x": px(6.0), "y": { "share": 0.5, "px": -2.0 },
        "width": px(4.0), "height": px(4.0) });
    let halo = |when: Value, share: f32| {
        reserved(json!({ "when": when, "draw": { "box": { "rect": lamp,
            "glow": { "blur": 4.0, "color": mix("transparent", "accent", share) } } } }))
    };
    let beside = json!({ "code": 1.0, "px": 22.0 });
    let tall = json!({ "share": 0.4, "least": 1.0 });
    let trace = |focused: bool, color: Value| {
        reserved(
            json!({ "when": [{ "focused": focused }], "draw": { "trace": {
                "rect": { "x": beside, "width": px(35.0), "height": tall,
                    "y": { "share": 0.5, "plus": { "share": 0.2 }, "less": tall } },
                "gap": px(1.0),
                "color": color,
            }}}),
        )
    };
    json!({
        "reserve": { "width": { "code": 1.0, "px": 58.0 }, "keep": { "cross": 2.0, "px": 1.0 } },
        "ops": [
            { "draw": { "sweep": { "strip": { "cross": 0.25, "least": 2.0 }, "steps": 6,
                "strength": 0.4, "color": "accent" } } },
            halo(json!([{ "busy": true }]), 0.8),
            halo(json!([{ "busy": false, "focused": true }]), 0.4),
            reserved(filled(json!([{ "busy": true }]), lamp.clone(), "accent")),
            reserved(filled(json!([{ "busy": false }]), lamp.clone(), quiet())),
            reserved(json!({ "draw": { "code": {
                "rect": { "x": px(16.0), "width": { "code": 1.0 } }, "color": "mark" } } })),
            reserved(filled(json!([]), json!({ "x": beside, "width": px(35.0), "height": px(1.0),
                "y": { "share": 0.5, "plus": { "share": 0.2 } } }), quiet())),
            trace(true, json!("accent")),
            trace(false, quiet()),
        ],
    })
}

fn tape() -> Value {
    let strip = |when: Value, ops: Vec<Value>| {
        group(
            json!([]),
            json!({ "trim_x": px(6.0), "trim_y": px(3.0) }),
            vec![group(
                and(&when, &json!({ "min_width": 12.0, "min_height": 6.0 })),
                json!({}),
                ops,
            )],
        )
    };
    let mut ops = Vec::new();
    for (focused, share) in [(true, 0.09_f32), (false, 0.05)] {
        let edge = mix("rest", "mark", share * 2.0);
        let mut laid = vec![
            filled(json!([]), json!({}), mix("rest", "mark", share)),
            filled(json!([]), json!({ "height": px(1.0) }), edge.clone()),
            filled(
                json!([]),
                json!({ "align_y": "end", "height": px(1.0) }),
                edge,
            ),
        ];
        let fibres = (0..4_u32)
            .map(|index| {
                let seed = scattered(index * 7 + 3);
                filled(
                    json!([]),
                    json!({ "x": { "share": ((seed >> 8) % 60) as f32 / 100.0 },
                        "y": { "share": (seed % 100) as f32 / 100.0 },
                        "width": { "share": 0.2, "least": 1.0 }, "height": px(1.0) }),
                    mix("rest", "mark", share * 1.4),
                )
            })
            .collect();
        laid.push(group(json!([]), json!({ "trim_y": px(2.0) }), fibres));
        ops.push(strip(json!([{ "focused": focused }]), laid));
    }
    let tooth = |side: &str, seed: u32| {
        let deep = json!({ "px": 3.0,
            "jitter": { "steps": 3, "seed": seed, "stride": 2, "px": -1.0 } });
        filled(json!([]), json!({ "align_x": side, "width": deep }), "rest")
    };
    ops.push(strip(
        json!([{}]),
        vec![json!({ "draw": { "repeat": {
            "axis": "y",
            "cells": { "every": { "size": px(3.0) } },
            "ops": [tooth("start", 0), tooth("end", 1)],
        }}})],
    ));
    Value::Array(ops)
}

fn walnut() -> Value {
    json!([
        { "draw": { "repeat": {
            "rect": { "y": px(3.0), "height": { "share": 1.0, "px": -7.0 } },
            "axis": "y",
            "cells": { "every": { "size": px(1.0) } },
            "gap": px(2.0),
            "ops": [filled(json!([]), json!({
                "x": { "jitter": { "steps": 40, "share": 0.01 } },
                "width": { "share": 0.3, "jitter": { "steps": 70, "shift": 8, "share": 0.01 } },
            }), json!({ "cycle": [mix("rest", "mark", 0.06), mix("rest", "mark", 0.11)] }))],
        }}},
        within("foot", filled(json!([]), json!({ "align_y": "end", "height": px(3.0) }),
            mix("rest", "mark", 0.8))),
        { "when": [{ "focused": true }], "draw": { "box": {
            "rect": { "y": { "share": THIRD },
                "height": { "share": 1.0, "px": -3.0, "less": { "share": THIRD } } },
            "fill": falling(json!("transparent"), mix("transparent", "border", 0.35)),
        }}},
        within("foot", filled(json!([{ "focused": true }]),
            json!({ "align_y": "end", "y": px(2.0), "height": px(1.0) }), "border")),
    ])
}

fn kintsugi() -> Value {
    let mut ops = Vec::new();
    for focused in [true, false] {
        let when = json!([{ "focused": focused, "min_height": 5.0 }]);
        let pick = |on: f32, off: f32| if focused { on } else { off };
        ops.push(json!({ "when": when, "draw": { "box": {
            "rect": { "height": { "share": THIRD, "least": 1.0 } },
            "fill": falling(mix("transparent", "mark", pick(0.08, 0.04)), json!("transparent")),
        }}}));
        if focused {
            ops.push(json!({ "when": when, "draw": { "box": {
                "rect": { "align_y": "end", "y": px(2.0), "height": { "share": 0.5, "least": 2.0 } },
                "fill": falling(json!("transparent"), mix("transparent", "accent", 0.24)),
            }}}));
            ops.push(filled(
                when.clone(),
                json!({ "trim_x": { "px": 6.0, "cap": { "share": 0.25 } }, "height": px(1.0) }),
                mix("rest", "accent", 0.48),
            ));
        }
        let seam = if focused {
            json!("accent")
        } else {
            mix("rest", "accent", 0.42)
        };
        ops.push(within(
            "foot",
            filled(
                json!([{ "focused": focused }]),
                json!({ "align_y": "end", "height": px(2.0) }),
                seam,
            ),
        ));
        let mut cracks = Vec::new();
        for index in 0..4_u32 {
            let seed = scattered(index * 19 + 7);
            let at = (15 + index * 23 + seed % 11) as f32 / 100.0;
            let rise = 2 + (seed >> 8) % 4;
            let aside = if seed & 1 == 0 { 2.0 } else { -2.0 };
            let x = |aside: f32| json!({ "share": at, "cap": { "share": 1.0, "px": -4.0 }, "plus": px(aside) });
            let mid = json!({ "px": (rise / 2) as f32,
                "cap": { "share": 0.125, "least": 1.0, "most": 3.0 } });
            let upper = json!({ "px": rise as f32,
                "cap": { "share": 0.25, "least": 2.0, "most": 6.0 }, "less": mid });
            let above = |by: Value| json!({ "px": 2.0, "plus": by });
            for (x, y, width, height) in [
                (x(0.0), px(2.0), 1.0, mid.clone()),
                (
                    x(f32::min(aside, 0.0)),
                    json!({ "px": 1.0, "plus": mid }),
                    3.0,
                    px(1.0),
                ),
                (x(aside), above(mid.clone()), 1.0, upper.clone()),
            ] {
                cracks.push(filled(
                    json!([{ "min_width": 13.0 }]),
                    json!({ "x": x, "align_y": "end", "y": y,
                        "width": px(width), "height": height }),
                    mix("rest", "accent", pick(0.82, 0.34)),
                ));
            }
        }
        ops.push(group(when, json!({ "trim_x": px(12.0) }), cracks));
    }
    Value::Array(ops)
}

fn kintsugi_button() -> Value {
    let line = |side: &str| {
        json!({ "draw": { "edge_band": {
            "side": side, "thickness": px(1.0), "color": "mark" } } })
    };
    lit_button(3.0, 3.0, &[line("top"), line("bottom")])
}

fn sun_and_waves() -> Value {
    let reserved = |op: Value| within("reserved", op);
    let tall = |focused: Option<bool>| {
        let mut when = json!({ "min_height": 26.0 });
        if let Some(focused) = focused {
            when["focused"] = json!(focused);
        }
        json!([when])
    };
    let disk = |focused: Option<bool>, [x, y, r]: [i32; 3], color: Value| {
        reserved(json!({ "when": tall(focused), "draw": { "box": {
            "rect": { "x": px((47 + x - r) as f32), "y": { "share": 0.5, "px": (2 + y - r) as f32 },
                "width": px(2.0 * r as f32), "height": px(2.0 * r as f32) },
            "corners": { "form": "round", "size": px(r as f32) },
            "fill": solid(color),
        }}}))
    };
    let ink = |focused: bool| mix("rest", "mark", if focused { 0.91 } else { 0.52 });
    let sun = |focused: bool| {
        if focused {
            json!("accent")
        } else {
            mix("rest", "mark", 0.36)
        }
    };
    let both = [true, false];
    let mut ops: Vec<Value> = both
        .map(|focused| disk(Some(focused), [9, -7, 7], sun(focused)))
        .into();
    for (x, y, extent) in [(-9, -2, 11), (-27, 0, 9), (24, 0, 10), (6, 0, 8)] {
        for inset in [0, 3, 6] {
            let r = extent - inset;
            ops.extend(both.map(|focused| disk(Some(focused), [x, y, r], ink(focused))));
            ops.push(disk(None, [x, y, r - 1], json!("rest")));
        }
    }
    let water = |x: f32, y: f32, width: f32, height: Value| {
        json!({ "x": px(x), "y": { "share": 0.5, "px": 2.0 + y }, "width": px(width),
            "height": height })
    };
    let below = json!({ "share": 1.0, "px": -3.0, "less": { "share": 0.5 } });
    ops.push(reserved(filled(
        tall(None),
        water(9.0, 0.0, 76.0, below),
        "rest",
    )));
    for focused in both {
        ops.push(reserved(filled(
            tall(Some(focused)),
            water(5.0, 0.0, 84.0, px(1.0)),
            ink(focused),
        )));
        ops.push(reserved(filled(
            tall(Some(focused)),
            water(33.0, 2.0, 38.0, px(1.0)),
            sun(focused),
        )));
    }
    json!({ "reserve": { "width": px(94.0), "min_bar": 300.0 }, "ops": ops })
}

fn waves() -> Value {
    let size = json!({ "share": 1.0 / 12.0, "cap": { "cross": 1.0 / 7.0 }, "most": 144.0 });
    let high = json!({ "share": 1.0 / 7.0, "cap": { "cross": 1.0 / 12.0 }, "most": 144.0 });
    let spray = |lower: bool| {
        let (centre, line) = if lower { (-2.0, 0.0) } else { (3.0, 1.0) };
        let sign = if lower { 1.0 } else { -1.0 };
        let mut ops = Vec::new();
        for (offset, fraction) in [(0.0, 10), (-1.4, 7), (1.3, 8), (0.4, 5)] {
            for band in 0..4 {
                let r = json!({ "share": (fraction * (5 - band)) as f32 / 50.0 });
                let aside: f32 = sign * offset;
                let x = if aside < 0.0 {
                    let mut back = json!({ "share": -aside });
                    back["plus"] = r.clone();
                    json!({ "share": centre, "less": back })
                } else {
                    json!({ "share": centre, "plus": { "share": aside }, "less": r })
                };
                let across = json!({ "plus": r, "floor": r });
                ops.push(json!({ "draw": { "box": {
                    "rect": { "x": x, "y": { "share": line, "less": r },
                        "width": across, "height": across },
                    "corners": { "form": "round", "size": { "share": 0.5 } },
                    "fill": solid("rest"),
                    "edge": { "width": { "share": 1.0 / 52.0, "least": 1.0 }, "color": "mark" },
                }}}));
            }
        }
        let left = json!({ "share": centre, "less": { "share": 2.5 } });
        ops.push(filled(
            json!([]),
            json!({ "x": left, "y": { "share": if lower { line } else { line - 1.0 } },
                "width": { "share": 5.0 }, "height": { "share": 1.0 } }),
            "rest",
        ));
        ops.push(filled(
            json!([]),
            json!({ "x": left, "y": { "share": line }, "width": { "share": 5.0 },
                "height": px(2.0) }),
            "mark",
        ));
        let eighth = json!({ "share": 0.125 });
        let y = if lower {
            json!({ "share": line, "plus": eighth })
        } else {
            json!({ "share": line, "less": eighth })
        };
        ops.push(filled(
            json!([]),
            json!({ "x": { "share": centre - 1.0 }, "y": y, "width": { "share": 2.0 },
                "height": px(1.0) }),
            "mark",
        ));
        let side = if lower { "end" } else { "start" };
        group(
            json!([]),
            json!({ "align_x": side, "align_y": side, "width": size, "height": high }),
            vec![group(json!([{ "min_width": 12.0 }]), json!({}), ops)],
        )
    };
    json!([spray(false), spray(true)])
}

fn lotus() -> Value {
    let leaf = json!({ "form": "look", "keep": [true, false, true, false] });
    json!({ "focus": { "corners": leaf }, "ops": [own_box(leaf)] })
}

/// Declarative skin recipe JSON reproducing legacy built-in `(kind, variant)`,
/// or `None` for `"standard"`, protected `"lock_field"`, or unsupported pairs.
pub(crate) fn built_in_skin_recipe_json(kind: &str, variant: &str) -> Option<Value> {
    if is_protected_skin_kind(kind) || variant == STANDARD {
        return None;
    }
    let variants = allowed_variants(kind)?;
    if !variants.contains(&variant) {
        return None;
    }
    let drawn = match (variant, kind) {
        (VITRAIL, "button") => glass_button(),
        (VITRAIL, "field") => glass_field(),
        (VITRAIL, "check_box") => glass_check_box(),
        (VITRAIL, "switch") => glass_switch(),
        (VITRAIL, "slider") => glass_slider(),
        (VITRAIL, "tab") => glass_tab(),
        (VITRAIL, "scrollbar") => glass_scrollbar(),
        (VITRAIL, "progress") => glass_progress(),
        (VITRAIL, "menu_panel") => crown(4, 0.56),
        (VITRAIL, "menu_item") => glass_menu_item(),
        (VITRAIL, "dialog") => crown(6, 0.72),
        (VITRAIL, "tooltip") => crown(3, 0.58),
        (VITRAIL, "notification") => crown(5, 0.78),
        (VITRAIL, "popup") => crown(5, 0.64),
        (VITRAIL, "card") => glass_card(),
        (VITRAIL, "chat_bubble") => glass_bubble(),
        (VITRAIL, "bar") => glass_bar(),
        (VITRAIL, "bar_button") => glass_bar_button(),
        (VITRAIL, "title_bar") => glass_title_bar(),
        (VITRAIL, "title_button") => lit_button(
            3.0,
            7.0,
            &[json!({ "draw": { "box": {
                "corners": { "form": "scoop",
                    "size": { "share": 0.25, "least": 2.0, "most": 5.0 } },
                "edge": { "width": px(1.0), "color": mix("mark", "warning", 0.45) },
            }}})],
        ),
        (VITRAIL, "focus_border" | "capture_outline") => glass_frame(kind),
        (VITRAIL, "curtain") => glass_curtain(),
        (BEVELLED, _) => bevelled(kind),
        (SEGMENTED, "progress") => blocks(),
        (WOVEN, _) => woven(kind),
        (BRACKETS, "focus_border" | "capture_outline") => brackets(kind),
        (SCANLINES, "veil") => json!([{ "draw": { "tiles": { "down": px(4.0), "marks": [
            { "rect": { "align_y": "end", "height": px(1.0) }, "color": "face" },
        ] } } }]),
        (GRID, "curtain") => lattice(40.0, None),
        (FROSTED, "veil") => json!({ "base": { "look_blur": 1.0 }, "ops": [] }),
        (READOUT, "title_bar") => readout(),
        (READOUT, "title_button") => sight(),
        (TAPE, "title_bar") => tape(),
        (WALNUT, "title_bar") => walnut(),
        (KINTSUGI, "title_bar") => kintsugi(),
        (KINTSUGI, "title_button") => kintsugi_button(),
        (SEIGAIHA, "title_bar") => sun_and_waves(),
        (SEIGAIHA, "curtain") => waves(),
        (LOTUS, "button" | "chat_bubble") => lotus(),
        _ => return None,
    };
    Some(if drawn.is_array() {
        json!({ "ops": drawn })
    } else {
        drawn
    })
}
