//! What declarative recipes draw, held against the bevelled skin that draws the same thing, and
//! what they can never do however they are written.

use super::super::theme::{Published, SkinRecipes, Theme};
use super::super::{high_contrast, TrustedSurface};
use super::recipe::{
    SkinRecipe, MAX_CALLS, MAX_COLOR_PARTS, MAX_LENGTH_PARTS, MAX_NESTING, MAX_OPS, MAX_POINTS,
    MAX_REPEAT, MAX_TILED,
};
use super::tests::{every_kind, recorded, AdoptedGuard};
use super::*;
use serde_json::{json, Value};

fn recipe(ops: Value) -> SkinRecipe {
    serde_json::from_value(json!({ "ops": ops })).expect("a recipe is read")
}

fn drawing(recipes: &[(Kind, Value)]) -> Theme {
    let mut theme = coloured();
    for (kind, ops) in recipes {
        theme.skin_recipes = theme.skin_recipes.with(*kind, recipe(ops.clone()));
    }
    theme.validate().expect("a drawable theme");
    theme
}

#[test]
fn only_a_menu_panel_casts_a_drop_shadow() {
    let cast: SkinRecipe = serde_json::from_value(json!({
        "drop_shadow": true,
        "ops": [{ "draw": "standard" }],
    }))
    .expect("a recipe is read");
    for kind in Kind::ALL.into_iter().filter(|kind| kind.takes_recipes()) {
        let refused = cast.validate(kind);
        assert_eq!(refused.is_ok(), kind == Kind::MenuPanel, "{kind:?}");
        if kind != Kind::MenuPanel {
            assert!(refused.unwrap_err().contains("drop shadow"), "{kind:?}");
        }
    }
    // A published theme whose button asks for one draws that button by the standard skin.
    let readable = SkinRecipes::readable(json!({
        "button": { "drop_shadow": true, "ops": [{ "draw": "standard" }] },
        "menu_panel": { "drop_shadow": true, "ops": [{ "draw": "standard" }] },
    }));
    assert!(readable.get(Kind::Button).is_none());
    assert!(readable
        .get(Kind::MenuPanel)
        .is_some_and(|recipe| recipe.drop_shadow));
}

#[test]
fn a_bar_without_its_own_face_or_under_a_blur_gives_its_notices_no_ground() {
    let area = Area::new(0, 1040, 1920, 40);
    let slot = Area::new(1500, 1040, 36, 40);
    let look = Look::new(Family::Shell)
        .rest(Color::rgb(20, 24, 40))
        .edge(1, Color::rgb(90, 100, 120));
    let over = |ops: Value| {
        let theme = drawing(&[(Kind::Bar, ops)]);
        let drawn = recorded(|p| bar(p, &theme, area, &look));
        bar_surface_over(&drawn, area, slot)
    };
    let tint = json!({ "solid": { "mix": ["transparent", { "literal": "#ffffff" }, 0.3] } });
    // On the standard bar the art is read against its face.
    assert_eq!(
        over(json!([{ "draw": "standard" }, { "draw": { "box": { "fill": tint } } }]))
            .map(|layers| layers.len()),
        Some(1)
    );
    // Without it the bar's ground is clear, and whatever is behind the bar shows through.
    assert_eq!(over(json!([{ "draw": { "box": { "fill": tint } } }])), None);
    assert_eq!(
        over(
            json!([{ "draw": { "box": { "rect": { "width": { "share": 0.5 } },
            "fill": { "solid": { "literal": "#204060" } } } } }])
        ),
        None,
        "a face over only part of the bar leaves the slot bare"
    );
    // A blur takes in what stands round the bar, whose colours are not known.
    assert_eq!(
        over(
            json!([{ "draw": "standard" }, { "draw": { "backdrop": { "blur": 8.0,
            "tint": { "mix": ["transparent", { "literal": "#ffffff" }, 0.3] } } } }])
        ),
        None
    );
}

/// Original under another name with bevel tones of its own, so that every colour a skin mixes can
/// be told from the others.
pub(super) fn coloured() -> Theme {
    let mut theme = Theme::original();
    theme.name = "recipes".to_owned();
    theme.palette.widgets.shared_bevel_light = Color::rgb(250, 240, 220);
    theme.palette.widgets.shared_bevel_shadow = Color::rgb(6, 4, 10);
    theme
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

pub(super) fn glass_button() -> Value {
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

pub(super) fn glass_tab() -> Value {
    let chosen = json!([{ "selected": true, "disabled": false, "faced": true, "min_height": 6.0 }]);
    let crown = json!({ "share": 0.25, "least": 1.0, "most": 2.0 });
    json!([
        { "draw": "standard" },
        { "when": chosen, "draw": { "box": {
            "rect": { "trim_x": { "px": 1.0 }, "y": crown, "height": { "share": 0.5, "least": 2.0 } },
            "fill": { "linear": { "from": [0.5, 0.0], "to": [0.5, 1.0],
                "colors": [{ "mix": ["transparent", "accent", 0.24] }, "transparent"] } },
        }}},
        { "when": chosen, "draw": { "group": {
            "rect": { "trim_x": { "corner": 1.0, "least": 1.0 } },
            "ops": [{ "when": [{ "min_width": 9.0 }], "draw": { "repeat": {
                "rect": { "y": { "px": 1.0 }, "height": crown },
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

pub(super) fn glass_card() -> Value {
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

pub(super) fn glass_progress() -> Value {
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

pub(super) fn glass_switch() -> Value {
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

pub(super) fn raised(kind_pushes: bool) -> Value {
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

fn glass() -> Theme {
    drawing(&[
        (Kind::Button, glass_button()),
        (Kind::Switch, glass_switch()),
        (Kind::Tab, glass_tab()),
        (Kind::Card, glass_card()),
        (Kind::Progress, glass_progress()),
    ])
}

fn look(family: Family, corner: f32) -> Look {
    Look::new(family)
        .rest(Color::rgb(60, 70, 90))
        .hover(Color::rgb(80, 95, 120))
        .pressed(Color::rgb(40, 48, 64))
        .selected(Color::rgb(90, 80, 140))
        .disabled(Color::rgb(70, 70, 70))
        .edge(1, Color::rgb(130, 140, 160))
        .mark(Color::rgb(220, 225, 235))
        .corners(Corners::all(Corner::Round(corner)))
}

fn states() -> Vec<State> {
    let mut states = Vec::new();
    for bits in 0..16_u8 {
        let on = |bit: u8| bits & (1 << bit) != 0;
        states.push(
            State::REST
                .hovered(on(0))
                .pressed(on(1))
                .selected(on(2))
                .disabled(on(3)),
        );
    }
    states
}

/// What shows: the parts a drawing names are for the pointer and for high contrast, and a square
/// box of one colour is the same thing laid down either way.
fn shown(ops: Vec<Op>) -> Vec<Op> {
    ops.into_iter()
        .map(|op| match op {
            Op::Fill(_, area, color) => Op::Fill(Part::Ground, area, color),
            Op::Shaped(_, shaped) => match shaped.fill.solid() {
                Some(color) if shaped.is_plain() && shaped.edge.is_none() => {
                    Op::Fill(Part::Ground, shaped.area, color)
                }
                _ => Op::Shaped(Part::Ground, shaped),
            },
            other => other,
        })
        .filter(
            |op| !matches!(op, Op::Fill(_, area, color) if area.is_empty() || color.alpha() == 0),
        )
        .collect()
}

/// The same art, its corners and outlines within a thousandth of a pixel.
fn assert_same(recipe: Vec<Op>, built_in: Vec<Op>, what: &str) {
    let (recipe, built_in) = (shown(recipe), shown(built_in));
    let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
    let same = recipe.len() == built_in.len()
        && recipe.iter().zip(&built_in).all(|pair| match pair {
            (Op::Shaped(_, a), Op::Shaped(_, b)) => {
                a.area == b.area
                    && a.fill == b.fill
                    && a.glow == b.glow
                    && a.edge.map(|edge| edge.color) == b.edge.map(|edge| edge.color)
                    && near(
                        a.edge.map_or(0.0, |edge| edge.width),
                        b.edge.map_or(0.0, |edge| edge.width),
                    )
                    && a.corners.0.iter().zip(&b.corners.0).all(|(a, b)| {
                        std::mem::discriminant(a) == std::mem::discriminant(b)
                            && near(a.size(), b.size())
                    })
            }
            (a, b) => a == b,
        });
    assert!(same, "{what}\nrecipe   {recipe:#?}\nbuilt in {built_in:#?}");
}

#[test]
fn a_recipe_redraws_bevelled_cards_and_buttons() {
    let recipes = drawing(&[(Kind::Button, raised(true)), (Kind::Card, raised(false))]);
    let original = coloured();
    let area = Area::new(10, 20, 100, 30);
    for width in [1.0, 2.0, 3.0] {
        let lit = look(Family::Widgets, 0.0).bevel(Bevel {
            width,
            light: Color::rgb(240, 240, 240),
            shade: Color::rgb(20, 20, 20),
        });
        let lineless = Look { edge: None, ..lit };
        let (lineless_house, lit_house) = (lineless.house(BEVELLED), lit.house(BEVELLED));
        for state in states() {
            assert_same(
                recorded(|p| button(p, &recipes, area, &lineless, state)),
                recorded(|p| button(p, &original, area, &lineless_house, state)),
                &format!("button {width} {state:?}"),
            );
            assert_same(
                recorded(|p| card(p, &recipes, area, &lit, state)),
                recorded(|p| card(p, &original, area, &lit_house, state)),
                &format!("card {width} {state:?}"),
            );
        }
    }
}

/// Focus, hover, pressing, choosing and disabling each show in a control drawn by a recipe.
#[test]
fn each_state_of_a_recipe_s_control_looks_like_none_of_the_others() {
    let theme = glass();
    let look = look(Family::Widgets, 4.0).focus(2, Color::rgb(255, 200, 0));
    let area = Area::new(0, 0, 44, 24);
    type Control = fn(&mut dyn Painter, &Theme, Area, &Look, State);
    let controls: [Control; 4] = [button, switch, tab, card];
    for control in controls {
        let drawn: Vec<_> = [
            State::REST,
            State::REST.hovered(true),
            State::REST.pressed(true),
            State::REST.selected(true),
            State::REST.focused(true),
            State::REST.disabled(true),
        ]
        .into_iter()
        .map(|state| shown(recorded(|p| control(p, &theme, area, &look, state))))
        .collect();
        for (index, one) in drawn.iter().enumerate() {
            assert!(!one.is_empty());
            assert!(drawn[..index].iter().all(|other| other != one), "{one:?}");
        }
    }
}

pub(super) fn under_high_contrast() -> AdoptedGuard {
    let guard = AdoptedGuard::capture();
    let mut snapshot = crate::appearance::Snapshot::default();
    snapshot.preferences.high_contrast = true;
    crate::appearance::adopt(snapshot);
    assert!(high_contrast());
    guard
}

/// Every kind a theme may write a recipe for.
fn drawable() -> impl Iterator<Item = Kind> {
    Kind::ALL.into_iter().filter(|kind| kind.takes_recipes())
}

/// A recipe for every one of them, covering all of it in one loud colour and naming no state.
fn loud() -> Theme {
    let flood = json!([{ "draw": { "box": { "fill": { "solid": { "literal": "#ff00ff" } } } } }]);
    let recipes: Vec<_> = drawable().map(|kind| (kind, flood.clone())).collect();
    drawing(&recipes)
}

#[test]
fn every_kind_is_drawn_by_its_recipe() {
    let theme = loud();
    let standard = every_kind(&coloured());
    let loud = Color::rgb(255, 0, 255);
    let mut plain = 0;
    for (with, without) in every_kind(&theme).into_iter().zip(standard) {
        if with == without {
            plain += 1;
        } else {
            assert!(with
                .iter()
                .any(|op| matches!(op, Op::Fill(_, _, color) if *color == loud)));
        }
    }
    // A field's selection and caret, a menu's separator, what is chosen through a veil, and the
    // field a passphrase is typed into.
    assert_eq!(plain, 5);
}

/// High contrast and a protected surface draw the standard controls, whatever a theme's recipes
/// say, and no recipe has a way to ask for anything else.
#[test]
fn high_contrast_and_protected_surfaces_never_show_a_recipe() {
    let theme = loud();
    let standard = every_kind(&coloured());
    {
        let _trusted = TrustedSurface::enter();
        assert_eq!(every_kind(&theme), standard);
    }
    assert_ne!(every_kind(&theme), standard);
    let asking = json!({ "ops": [{ "when": [{ "high_contrast": true }], "draw": { "box": {
        "fill": { "solid": "error" } } } }] });
    assert!(serde_json::from_value::<SkinRecipe>(asking.clone()).is_err());

    let _contrast = under_high_contrast();
    let standard = every_kind(&coloured());
    assert_eq!(every_kind(&theme), standard);
    assert_eq!(every_kind(&glass()), standard);
    assert!(Kind::ALL.iter().all(|kind| kind.recipe(&theme).is_none()));

    // Published by somebody who allowed it, such a recipe is dropped and its theme kept.
    let mut published: Value = serde_json::from_slice(
        &Published {
            accent: crate::appearance::Accent::ORIGINAL,
            theme: glass(),
        }
        .to_bytes()
        .unwrap(),
    )
    .unwrap();
    published["theme"]["skin_recipes"]["button"] = asking;
    let read = Published::read(&serde_json::to_vec(&published).unwrap()).expect("still drawn");
    assert!(read.theme.skin_recipes.get(Kind::Button).is_none());
    assert!(read.theme.skin_recipes.get(Kind::Card).is_some());
    assert_eq!(every_kind(&read.theme), standard);
}

/// Every surface that asks for a passphrase protects itself; one that forgot still shows
/// SeedDesk's own field.
#[test]
fn the_passphrase_field_takes_no_recipe() {
    let flood = recipe(json!([{ "draw": { "box": { "fill": { "solid": "error" } } } }]));
    assert!(flood.validate(Kind::Field).is_ok());
    let mut theme = coloured();
    theme.skin_recipes = SkinRecipes::default().with(Kind::LockField, flood);
    assert!(theme.validate().is_err());
    let written = serde_json::to_value(&theme.skin_recipes).unwrap();
    assert!(SkinRecipes::readable(written).is_empty());

    let area = Area::new(0, 0, 200, 40);
    let look = look(Family::Shell, 4.0);
    for state in states() {
        assert_eq!(
            recorded(|p| lock_field(p, &theme, area, &look, state)),
            recorded(|p| lock_field(p, &coloured(), area, &look, state)),
        );
    }
}

/// The applications and the Mutator show the keys by recolouring a control's outline, with no
/// focus colour in its look. Nothing a recipe draws, or leaves out, takes that outline away.
#[test]
fn keyboard_focus_stays_outlined_where_a_look_only_recolours_its_edge() {
    let ring = Color::rgb(255, 200, 0);
    let area = Area::new(0, 0, 60, 24);
    let covering = json!([{ "draw": { "box": { "fill": { "solid": "mark" } } } }]);
    let covered =
        json!([{ "draw": "standard" }, { "draw": { "box": { "fill": { "solid": "mark" } } } }]);
    type Control = fn(&mut dyn Painter, &Theme, Area, &Look, State);
    let controls: [(Kind, Control); 6] = [
        (Kind::Button, button),
        (Kind::Field, field),
        (Kind::CheckBox, check_box),
        (Kind::Switch, switch),
        (Kind::Tab, tab),
        (Kind::Slider, slider_handle),
    ];
    let outlines = |ops: &[Op]| {
        matches!(ops.last(), Some(Op::Shaped(Part::Edge, shaped))
            if shaped.area == area
                && shaped.edge == Some(Edge::new(2.0, ring))
                && shaped.fill == Fill::Solid(Color::TRANSPARENT))
    };
    for family in [Family::Widgets, Family::Mutator] {
        for (kind, control) in controls {
            for ops in [&covering, &covered] {
                let place = if kind == Kind::Slider {
                    "thumb"
                } else {
                    "whole"
                };
                let mut ops = ops.clone();
                let last = ops.as_array_mut().unwrap().last_mut().unwrap();
                last["within"] = json!(place);
                let theme = drawing(&[(kind, ops)]);
                let look = look(family, 4.0).edge(2, ring);
                let drawn = |state| recorded(|p| control(p, &theme, area, &look, state));
                let what = format!("{} {family:?}", kind.name());
                assert!(outlines(&drawn(State::REST.focused(true))), "{what}");
                assert!(!outlines(&drawn(State::REST)), "{what}");

                // A look with a focus colour keeps using that.
                let own = look.focus(1, Color::rgb(1, 2, 3));
                let ops = recorded(|p| control(p, &theme, area, &own, State::REST.focused(true)));
                let bands = area
                    .edges(1)
                    .map(|band| Op::Fill(Part::Edge, band, Color::rgb(1, 2, 3)));
                assert_eq!(ops[ops.len() - 4..], bands, "{what}");
            }
        }
    }
    // Nothing shown at all: the standard control, with its own recoloured outline.
    let theme = drawing(&[(Kind::Button, json!([{ "draw": { "box": {} } }]))]);
    let look = look(Family::Widgets, 4.0).edge(2, ring);
    let focused = State::REST.focused(true);
    assert_eq!(
        recorded(|p| button(p, &theme, area, &look, focused)),
        recorded(|p| button(p, &coloured(), area, &look, focused))
    );
}

/// The desktop presses what a control's ground covers. A recipe that spends everything before the
/// standard control, or names it under a condition that does not hold, still leaves a ground.
#[test]
fn a_press_finds_its_ground_whenever_the_standard_control_is_left_out() {
    let area = Area::new(0, 0, 60, 24);
    let look = look(Family::Shell, 4.0);
    let speck = json!({ "draw": { "box": { "fill": { "solid": "mark" } } } });
    let never = json!({ "when": [{ "attention": true }], "draw": { "box": {} } });
    let exhausting = json!({ "draw": { "repeat": { "axis": "x", "cells": { "count": 30 }, "ops": [
        { "draw": { "repeat": { "axis": "y", "cells": { "count": 24 }, "ops":
            vec![never.clone(); 40] } } },
    ] } } });
    let grounds = |ops: &[Op]| {
        ops.iter()
            .filter(|op| match op {
                Op::Fill(Part::Ground, at, _) => *at == area,
                Op::Shaped(Part::Ground, shaped) => shaped.area == area,
                _ => false,
            })
            .count()
    };
    let drawn = |ops: Value| {
        let theme = drawing(&[(Kind::Button, ops)]);
        recorded(|p| button(p, &theme, area, &look, State::REST))
    };
    // Spent before the standard control comes up: it is drawn all the same.
    let ops = drawn(json!([speck, exhausting, { "draw": "standard" }]));
    assert_eq!(ops[0], Op::Fill(Part::Ground, area, Color::TRANSPARENT));
    assert_eq!(grounds(&ops), 2);
    for left_out in [
        json!([speck, exhausting]),
        json!([speck, { "when": [{ "attention": true }], "draw": "standard" }]),
        json!([speck, { "when": [{ "min_width": 4000.0 }], "draw": "standard" }]),
    ] {
        let ops = drawn(left_out);
        assert_eq!(ops[0], Op::Fill(Part::Ground, area, Color::TRANSPARENT));
        assert_eq!(grounds(&ops), 1);
    }
    // Where the standard control comes first its ground is the only one.
    assert_eq!(grounds(&drawn(json!([{ "draw": "standard" }, speck]))), 1);
    // Measured in a part, the standard control would go missing with that part.
    assert!(recipe(json!([{ "within": "thumb", "draw": "standard" }]))
        .validate(Kind::Scrollbar)
        .is_err());
}

#[test]
fn a_title_bar_s_recipe_stops_at_its_buttons_and_a_notice_keeps_its_attention_colour() {
    let area = Area::new(0, 0, 300, 30);
    let look = look(Family::Shell, 0.0);
    let button = TitleControl {
        area: Area::new(260, 0, 40, 30),
        icon: Icon::Close,
        look: look.rest(Color::rgb(9, 8, 7)),
        state: State::REST,
    };
    let flood = json!([{ "draw": { "box": { "fill": { "solid": "attention" } } } }]);
    let theme = drawing(&[(Kind::TitleBar, flood.clone()), (Kind::Notification, flood)]);
    let urgent = Color::rgb(255, 80, 0);
    let look = look.attention(urgent);
    let bar = recorded(|p| title_bar(p, &theme, area, &look, &[button], true));
    assert!(bar.contains(&Op::Fill(Part::State, Area::new(0, 0, 260, 30), urgent)));
    assert!(bar
        .iter()
        .skip_while(|op| !matches!(op, Op::Fill(Part::State, ..)))
        .filter(|op| !matches!(op, Op::Icon(..)))
        .flat_map(extents)
        .all(|drawn| drawn.right() <= button.area.x));
    // A focused title bar keeps `look.edge` for `ColorExpr::Border` without drawing a keyboard
    // focus outline around the partial clear strip before the buttons.
    let bar_look = look.edge(1, Color::rgb(90, 95, 110));
    let live = TitleLive {
        focused: true,
        ..TitleLive::NONE
    };
    let focused_bar =
        recorded(|p| title_bar_live(p, &theme, area, &bar_look, &[button], true, &live));
    assert!(!focused_bar
        .iter()
        .skip_while(|op| !matches!(op, Op::Fill(Part::State, ..)))
        .any(|op| matches!(op, Op::Shaped(Part::Edge, ..) | Op::Fill(Part::Edge, ..))));
    let notice = recorded(|p| {
        notification(p, &theme, area, &look, State::REST.attention(true), false);
    });
    assert!(notice.contains(&Op::Fill(Part::State, area, urgent)));
}

#[test]
fn a_control_keeps_its_ground_focus_outline_and_standard_skin_whatever_a_recipe_leaves_out() {
    let area = Area::new(0, 0, 60, 24);
    let look = look(Family::Shell, 4.0).focus(2, Color::rgb(255, 200, 0));
    let focused = State::REST.focused(true);

    // Nothing drawn, for a condition that never holds, a box off the control, or one that shows
    // nothing: the standard button stands.
    for ops in [
        json!([{ "when": [{ "attention": true }], "draw": { "box": { "fill": { "solid": "mark" } } } }]),
        json!([{ "draw": { "box": { "rect": { "x": { "px": 500.0 } }, "fill": { "solid": "mark" } } } }]),
        json!([{ "draw": { "box": { "fill": { "solid": "transparent" } } } }]),
        json!([{ "draw": { "box": {} } }]),
    ] {
        let theme = drawing(&[(Kind::Button, ops)]);
        assert_eq!(
            shown(recorded(|p| button(p, &theme, area, &look, focused))),
            shown(recorded(|p| button(p, &coloured(), area, &look, focused))),
        );
    }

    // Art over the whole control: still a ground for the pointer below, and the outline on top.
    let theme = drawing(&[(
        Kind::Button,
        json!([{ "draw": { "box": { "fill": { "solid": "mark" } } } }]),
    )]);
    let ops = recorded(|p| button(p, &theme, area, &look, focused));
    assert_eq!(ops[0], Op::Fill(Part::Ground, area, Color::TRANSPARENT));
    let outline: Vec<_> = area
        .edges(2)
        .map(|band| Op::Fill(Part::Edge, band, Color::rgb(255, 200, 0)))
        .into();
    assert_eq!(ops[ops.len() - 4..], outline);

    // The standard skin alone is the standard control, operation for operation.
    let theme = drawing(&[(Kind::Button, json!([{ "draw": "standard" }]))]);
    assert_eq!(
        recorded(|p| button(p, &theme, area, &look, focused)),
        recorded(|p| button(p, &coloured(), area, &look, focused))
    );
}

/// The box and everything it casts.
fn cast_of(shaped: &Shaped) -> Area {
    let own = geometry::Bounds::of(shaped.area);
    let Some(glow) = shaped.glow else {
        return shaped.area;
    };
    let reach = own.union(glow.reach(own, 1.0));
    let (x, y) = (reach.left.floor() as i32, reach.top.floor() as i32);
    let (right, bottom) = (reach.right.ceil() as i32, reach.bottom.ceil() as i32);
    Area::new(x, y, right - x, bottom - y)
}

fn extents(op: &Op) -> Vec<Area> {
    match op {
        Op::Fill(_, area, _) | Op::Backdrop(_, area, ..) => vec![*area],
        Op::Shaped(_, shaped) => vec![cast_of(shaped)],
        Op::Stroke(_, from, to, width, _) => [from, to]
            .map(|point| {
                let half = width / 2.0;
                let (x, y) = ((point.x - half).round(), (point.y - half).round());
                Area::new(x as i32, y as i32, *width as i32, *width as i32)
            })
            .to_vec(),
        Op::Polygon(_, points, _) => points
            .iter()
            .map(|point| Area::new(point.x.round() as i32, point.y.round() as i32, 0, 0))
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn slopes_stay_inside_the_control_and_polygons_fill_by_rows_where_a_painter_has_no_own_way() {
    let theme = drawing(&[(
        Kind::Card,
        json!([
            { "draw": { "repeat": { "axis": "x", "cells": { "every": { "size": { "px": 8.0 } } },
                "ops": [{ "draw": { "line": { "width": 2.0, "color": "mark", "points": [
                    { "x": { "cross": -1.0 }, "y": { "share": 1.0 } },
                    { "x": { "cross": 1.0 } },
                ] } } }] } } },
            { "draw": { "polygon": { "color": "accent", "points": [
                { "x": { "share": 0.5 }, "y": { "px": -40.0 } },
                { "x": { "share": 2.0 }, "y": { "share": 0.5 } },
                { "x": { "share": 0.5 }, "y": { "share": 1.0 } },
                { "x": { "px": -9.0 }, "y": { "share": 0.5 } },
            ] } } },
        ]),
    )]);
    let area = Area::new(10, 20, 60, 20);
    let look = look(Family::Widgets, 0.0);
    let ops = recorded(|p| card(p, &theme, area, &look, State::REST));
    let count = |wanted: fn(&Op) -> bool| ops.iter().filter(|op| wanted(op)).count();
    assert!(count(|op| matches!(op, Op::Stroke(..))) >= 5);
    assert_eq!(count(|op| matches!(op, Op::Polygon(..))), 1);
    for inner in ops.iter().flat_map(extents) {
        assert!(
            inner.x >= area.x
                && inner.y >= area.y
                && inner.right() <= area.right()
                && inner.bottom() <= area.bottom(),
            "{inner:?}"
        );
    }

    struct Rows(Vec<Area>);
    impl Painter for Rows {
        fn fill(&mut self, area: Area, _: Color) {
            self.0.push(area);
        }
        fn shaped(&mut self, _: &Shaped) {}
        fn stroke(&mut self, _: Point, _: Point, _: f32, _: Color) {}
        fn text(&mut self, _: Area, _: &Text<'_>) {}
        fn image(&mut self, _: Area, _: &Image<'_>) {}
        fn icon(&mut self, _: Area, _: Icon, _: Color) {}
    }
    let mut rows = Rows(Vec::new());
    let triangle = [
        Point::new(0.0, 0.0),
        Point::new(8.0, 0.0),
        Point::new(0.0, 8.0),
    ];
    rows.polygon(&triangle, Color::BLACK);
    assert_eq!(rows.0.len(), 8);
    assert_eq!(rows.0.iter().map(|row| row.width).sum::<i32>(), 36);
    assert!(rows.0.windows(2).all(|pair| pair[0].width > pair[1].width));
    rows.0.clear();
    rows.polygon(&triangle.map(|p| Point::new(p.x, p.y * 1e6)), Color::BLACK);
    assert!(rows.0.len() <= 64, "{}", rows.0.len());
    rows.0.clear();
    rows.polygon(&[Point::new(f32::NAN, f32::NAN); 3], Color::BLACK);
    assert!(rows.0.is_empty());
}

#[test]
fn a_recipe_past_its_limits_is_refused() {
    let flood = json!({ "draw": { "box": { "fill": { "solid": "mark" } } } });
    let filled = |fill: Value| json!([{ "draw": { "box": { "fill": fill } } }]);
    let repeated = |cells: Value, ops: Value| json!({ "draw": { "repeat": { "axis": "x", "cells": cells, "ops": ops } } });
    let points = |count: usize| vec![json!({}); count];
    let mut deep = json!("mark");
    for _ in 0..MAX_COLOR_PARTS {
        deep = json!({ "shade": [deep, 0.1] });
    }
    let nested = repeated(
        json!({ "count": 2 }),
        json!([repeated(
            json!({ "count": 2 }),
            json!([repeated(json!({ "count": 2 }), json!([flood]))])
        )]),
    );
    let mut grouped = json!([flood]);
    for _ in 0..=MAX_NESTING {
        grouped = json!([{ "draw": { "group": { "rect": {}, "ops": grouped } } }]);
    }
    let mut long = json!({ "px": 1.0 });
    for _ in 0..MAX_LENGTH_PARTS {
        long = json!({ "px": 1.0, "plus": long });
    }
    let tiled = |tiles: Value| json!([{ "draw": { "tiles": tiles } }]);
    let mark = json!({ "color": "mark" });
    let refused = [
        ("groups too deep", grouped),
        (
            "a length of too many",
            json!([{ "draw": { "box": { "rect": { "x": long } } } }]),
        ),
        (
            "a jitter of nothing",
            json!([{ "draw": { "box": {
            "rect": { "x": { "jitter": { "steps": 0, "px": 1.0 } } } } } }]),
        ),
        (
            "a jitter past its bits",
            json!([{ "draw": { "box": {
            "rect": { "x": { "jitter": { "steps": 2, "shift": 32 } } } } } }]),
        ),
        (
            "tiles too small",
            tiled(json!({ "across": { "px": 1.0 }, "marks": [mark] })),
        ),
        (
            "tiles of no size",
            tiled(json!({ "down": {}, "marks": [mark] })),
        ),
        (
            "tiles cut too small",
            tiled(json!({
            "down": { "px": 9.0, "most": 1.0 }, "marks": [mark] })),
        ),
        ("tiles in no direction", tiled(json!({ "marks": [mark] }))),
        (
            "tiles of nothing",
            tiled(json!({ "down": { "px": 4.0 }, "marks": [] })),
        ),
        (
            "tiles of too much",
            tiled(json!({ "down": { "px": 4.0 }, "marks": vec![mark.clone(); 9] })),
        ),
        (
            "crossings of rows",
            tiled(json!({ "down": { "px": 4.0 },
            "marks": [{ "crossing": true, "color": "mark" }] })),
        ),
        (
            "tiles inside a group",
            json!([{ "draw": { "group": { "rect": {},
            "ops": tiled(json!({ "down": { "px": 4.0 }, "marks": [mark] })) } } }]),
        ),
        (
            "a button's icon",
            json!([{ "draw": { "icon": { "color": "mark" } } }]),
        ),
        (
            "a button's code",
            json!([{ "draw": { "code": { "color": "mark" } } }]),
        ),
        (
            "a button's trace",
            json!([{ "draw": { "trace": { "color": "mark" } } }]),
        ),
        (
            "a button's sweep",
            json!([{ "draw": { "sweep": {
            "strip": {}, "steps": 2, "strength": 0.5, "color": "mark" } } }]),
        ),
        (
            "a button's corner place",
            json!([{ "within": "top_left", "draw": { "box": {} } }]),
        ),
        (
            "no end cells",
            json!([{ "when": [{ "ends": 0 }], "draw": "standard" }]),
        ),
        (
            "a huge room",
            json!([{ "when": [{ "room": { "px": 1e9 } }], "draw": "standard" }]),
        ),
        ("nothing", json!([])),
        ("too many", Value::Array(vec![flood.clone(); MAX_OPS + 1])),
        (
            "too many inside",
            json!([repeated(
                json!({ "count": 1 }),
                Value::Array(vec![flood.clone(); MAX_OPS])
            )]),
        ),
        ("too deep", json!([nested])),
        (
            "too often",
            json!([repeated(json!({ "count": MAX_REPEAT + 1 }), json!([flood]))]),
        ),
        (
            "never",
            json!([repeated(json!({ "count": 0 }), json!([flood]))]),
        ),
        (
            "least over most",
            json!([repeated(
                json!({ "about": { "size": {}, "least": 5, "most": 2 } }),
                json!([flood])
            )]),
        ),
        (
            "a long line",
            json!([{ "draw": { "line": {
            "width": 1.0, "color": "mark", "points": points(MAX_POINTS + 1) } } }]),
        ),
        (
            "a point",
            json!([{ "draw": { "line": {
            "width": 1.0, "color": "mark", "points": points(1) } } }]),
        ),
        (
            "an open polygon",
            json!([{ "draw": { "polygon": { "color": "mark", "points": points(2) } } }]),
        ),
        ("a deep colour", filled(json!({ "solid": deep }))),
        (
            "a mix past one",
            filled(json!({ "solid": { "mix": ["face", "mark", 1.5] } })),
        ),
        (
            "an empty cycle",
            filled(json!({ "solid": { "cycle": [] } })),
        ),
        (
            "a huge length",
            json!([{ "draw": { "box": { "rect": { "x": { "px": 1e30 } } } } }]),
        ),
        (
            "a huge glow",
            json!([{ "draw": { "box": { "glow": { "blur": 1e9, "color": "mark" } } } }]),
        ),
        (
            "standard twice",
            json!([{ "draw": "standard" }, { "draw": "standard" }]),
        ),
        (
            "standard repeated",
            json!([repeated(
                json!({ "count": 2 }),
                json!([{ "draw": "standard" }])
            )]),
        ),
        (
            "a thumb a button lacks",
            json!([{ "within": "thumb", "draw": "standard" }]),
        ),
        (
            "conditions",
            json!([{ "when": vec![json!({}); 9], "draw": "standard" }]),
        ),
    ];
    for (what, ops) in refused {
        let read = serde_json::from_value::<SkinRecipe>(json!({ "ops": ops }));
        assert!(
            read.is_err() || read.is_ok_and(|read| read.validate(Kind::Button).is_err()),
            "{what}"
        );
    }
    // Lists are refused as they are read, not held whole first.
    for long in [
        json!([{ "draw": { "polygon": { "color": "mark", "points": points(100_000) } } }]),
        json!([{ "draw": { "line": { "width": 1.0, "color": "mark", "points": points(65) } } }]),
        json!([{ "when": points(100_000), "draw": "standard" }]),
        json!([repeated(
            json!({ "count": 1 }),
            Value::Array(vec![flood.clone(); 65])
        )]),
        filled(json!({ "solid": { "cycle": vec!["mark"; 100_000] } })),
        Value::Array(vec![flood.clone(); 100_000]),
    ] {
        assert!(serde_json::from_value::<SkinRecipe>(json!({ "ops": long })).is_err());
    }
    let sloped =
        recipe(json!([{ "draw": { "polygon": { "color": "mark", "points": points(3) } } }]));
    assert!(sloped.validate(Kind::Button).is_ok());
    assert!(sloped.validate(Kind::FocusBorder).is_err());

    // Not numbers: a file cannot write them, and code that does is refused as well.
    let mut lost = recipe(json!([{ "draw": { "box": { "rect": { "x": { "px": 1.0 } } } } }]));
    if let recipe::Draw::Box { rect, .. } = &mut lost.ops[0].draw {
        rect.x.px = f32::NAN;
    }
    assert!(lost.validate(Kind::Button).is_err());

    for unknown in [
        json!({ "ops": [{ "draw": "sparkle" }] }),
        json!({ "ops": [{ "draw": "standard", "spin": 1 }] }),
        json!({ "ops": [{ "draw": { "box": { "wobble": 1 } } }] }),
        json!({ "ops": [{ "when": [{ "dizzy": true }], "draw": "standard" }] }),
        json!({ "ops": [], "name": "x" }),
    ] {
        assert!(serde_json::from_value::<SkinRecipe>(unknown).is_err());
    }

    let mut original = Theme::original();
    original.skin_recipes =
        SkinRecipes::default().with(Kind::Button, recipe(json!([{ "draw": "standard" }])));
    assert!(original.validate().is_err(), "Original stays as it is");
    let stranger: SkinRecipes =
        serde_json::from_value(json!({ "hologram": { "ops": [{ "draw": "standard" }] } })).unwrap();
    assert!(stranger.validate().is_err());

    // Each recipe within its limits, yet more than a theme may carry together.
    let wide = json!({ "cross": 1.2345, "px": 1.2345, "corner": 1.2345, "edge": 1.2345,
        "bevel": 1.2345, "least": 1.2345, "most": 2.2345 });
    let line = json!({ "draw": { "polygon": { "color": "mark",
        "points": vec![json!({ "x": wide, "y": wide }); MAX_POINTS] } } });
    let heavy = recipe(Value::Array(vec![line; MAX_OPS]));
    assert!(heavy.validate(Kind::Button).is_ok());
    let together = SkinRecipes::default()
        .with(Kind::Button, heavy.clone())
        .with(Kind::Card, heavy);
    assert!(together.validate().is_err());
}

/// The most a recipe may ask for, on controls of every size down to nothing and up past any
/// display: a bounded number of calls, and an end.
#[test]
fn the_greediest_recipe_is_cut_off_at_the_same_number_of_calls_on_every_control() {
    let soft = json!({ "draw": { "box": {
        "corners": { "form": "round", "size": { "share": 0.5 } },
        "fill": { "radial": { "center": [0.5, 0.5], "radius": 1.0, "colors": ["mark", "accent"] } },
        "glow": { "blur": 64.0, "spread": 64.0, "offset": [64.0, -64.0], "color": "error" },
    }}});
    let slope = json!({ "draw": { "line": { "width": 64.0, "color": "mark", "closed": true,
        "points": (0..MAX_POINTS).map(|index| json!({
            "x": { "share": (index % 7) as f32 / 3.0 - 0.5 },
            "y": { "share": (index % 5) as f32 / 2.0 - 0.5 },
        })).collect::<Vec<_>>() } } });
    let speck = json!({ "draw": { "box": { "fill": { "solid": "mark" } } } });
    let lattice = |inner: &Value| {
        json!([{ "draw": { "repeat": { "axis": "x", "cells": { "count": MAX_REPEAT }, "ops": [
            { "draw": { "repeat": { "axis": "y", "cells": { "every": { "size": {} } },
                "gap": { "px": 1.0 }, "gap_color": "shadow", "ops": [inner] } } },
        ] } } }])
    };
    let guards = json!({ "when": vec![json!({ "attention": true }); 8], "draw": {
        "box": { "fill": { "solid": "mark" } } } });
    let level = |inner: &Value| {
        // The covers refuse slopes, so they get the boxes alone.
        drawable()
            .map(|kind| {
                let covers = matches!(
                    kind,
                    Kind::FocusBorder | Kind::CaptureOutline | Kind::Veil | Kind::Curtain
                );
                (kind, lattice(if covers { &speck } else { inner }))
            })
            .collect::<Vec<_>>()
    };
    let most = MAX_CALLS as usize;
    let state = State::REST.focused(true).hovered(true);
    let look = look(Family::Shell, 1e9).focus(2, Color::rgb(1, 2, 3));
    for inner in [&soft, &slope, &speck, &guards] {
        let theme = drawing(&level(inner));
        for (kind, ops) in level(inner) {
            for drawn in every_kind(&drawing(&[(kind, ops)])) {
                assert!(drawn.len() <= most, "{}", kind.name());
            }
        }
        for area in [
            Area::default(),
            Area::new(5, 5, -3, 9),
            Area::new(0, 0, 1, 1),
            Area::new(0, 0, 1, 900_000),
            Area::new(-90_000, -90_000, 500_000, 500_000),
            Area::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX),
            Area::new(i32::MAX, i32::MAX, i32::MAX, i32::MAX),
        ] {
            let ops = recorded(|p| card(p, &theme, area, &look, state));
            assert!(ops.len() <= most, "{area:?}: {}", ops.len());
        }
    }
}

/// A painter over a display with this many device pixels to a logical one, adding up what working
/// a recipe's shapes out pixel by pixel would come to.
struct Weighed {
    density: f32,
    strokes: usize,
    sides: f32,
    tests: f32,
    shaded: f32,
}

impl Painter for Weighed {
    fn density(&self) -> f32 {
        self.density
    }
    fn fill(&mut self, _: Area, _: Color) {}
    fn shaped(&mut self, shaped: &Shaped) {
        let reach = shaped.reach(1.0);
        self.shaded += reach.width() * reach.height() * self.density * self.density;
    }
    fn stroke(&mut self, from: Point, to: Point, width: f32, _: Color) {
        self.strokes += 1;
        let (x, y) = ((to.x - from.x).abs(), (to.y - from.y).abs());
        self.tests += (x + width) * (y + width) * self.density * self.density;
        self.sides += 2.0 * (x + y + width) * self.density;
    }
    fn polygon(&mut self, points: &[Point], _: Color) {
        let bounds = geometry::polygon_bounds(points, [-1e6, -1e6, 1e6, 1e6]).expect("a polygon");
        let area = (bounds[2] - bounds[0]) as f32 * (bounds[3] - bounds[1]) as f32;
        self.tests += area * points.len() as f32 * self.density * self.density;
        self.strokes += 1;
        self.sides += points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .map(|(from, to)| (to.x - from.x).abs() + (to.y - from.y).abs())
            .sum::<f32>()
            * self.density;
    }
    fn text(&mut self, _: Area, _: &Text<'_>) {}
    fn image(&mut self, _: Area, _: &Image<'_>) {}
    fn icon(&mut self, _: Area, _: Icon, _: Color) {}
}

/// What a recipe costs a processor is bounded as well as its calls, wherever the cost hides: in a
/// short line made wide, in a polygon's many corners, in a shadow reaching far past a small box,
/// or in a display with more pixels.
#[test]
fn the_pixels_a_recipe_works_out_are_bounded_on_every_display() {
    let star: Vec<Value> = (0..MAX_POINTS)
        .map(|index| {
            json!({ "x": { "share": (index * 37 % 64) as f32 / 63.0 },
                "y": { "share": (index * 23 % 64) as f32 / 63.0 } })
        })
        .collect();
    let cells = |inner: Value| {
        json!([{ "draw": { "repeat": { "axis": "x", "cells": { "count": 64 }, "ops": [
            { "draw": { "repeat": { "axis": "y", "cells": { "count": 2 }, "ops": [inner] } } },
        ] } } }])
    };
    let wide_line = json!({ "draw": { "line": { "width": 64.0, "color": "mark", "points": [
        { "x": { "share": 0.0 }, "y": { "share": 0.0 } },
        { "x": { "share": 1.0 }, "y": { "share": 1.0 } },
    ] } } });
    let long_lines = Value::Array(vec![wide_line.clone(); MAX_OPS]);
    let stars = Value::Array(vec![
        json!({ "draw": { "polygon": { "color": "mark", "points": star } } });
        MAX_OPS
    ]);
    let small_stars = cells(json!({ "draw": { "polygon": { "color": "mark", "points": star } } }));
    let glows = cells(json!({ "draw": { "box": { "glow": {
        "blur": 64.0, "spread": 64.0, "offset": [64.0, 64.0], "color": "error" } } } }));
    let layers = Value::Array(vec![
        json!({ "draw": { "box": { "corners": { "form": "round", "size": { "px": 4.0 } },
            "fill": { "solid": "mark" } } } });
        MAX_OPS
    ]);
    let look = look(Family::Shell, 0.0);
    for ops in [
        long_lines,
        cells(wide_line),
        stars,
        small_stars,
        glows,
        layers,
    ] {
        let theme = drawing(&[(Kind::Card, ops)]);
        for density in [1.0, 2.0, 3.0, f32::NAN, 1e30] {
            for area in [
                Area::new(0, 0, 100, 100),
                Area::new(0, 0, 130, 30),
                Area::new(0, 0, 900, 700),
            ] {
                let mut weighed = Weighed {
                    density,
                    strokes: 0,
                    sides: 0.0,
                    tests: 0.0,
                    shaded: 0.0,
                };
                card(&mut weighed, &theme, area, &look, State::REST);
                if density.is_finite() && density < 1e3 {
                    let own = (area.width * area.height) as f32 * density * density;
                    // The margin is the smoothed pixel round a box, which costs nothing to speak of.
                    assert!(weighed.shaded <= (4.0 * own).max(524_288.0) * 1.1);
                    assert!(weighed.tests <= 131_072.0, "{}", weighed.tests);
                    assert!(weighed.sides <= 2048.0, "{}", weighed.sides);
                }
                assert!(weighed.strokes <= MAX_CALLS as usize / 2);
            }
        }
    }

    // Ordinary marks are far from any of this, also on a fine display.
    let gem = drawing(&[(
        Kind::Card,
        json!([{ "draw": { "polygon": { "color": "mark", "points": [
            { "x": { "px": 20.0 } }, { "x": { "px": 40.0 }, "y": { "px": 20.0 } },
            { "x": { "px": 20.0 }, "y": { "px": 40.0 } }, { "y": { "px": 20.0 } },
        ] } } }]),
    )]);
    let mut weighed = Weighed {
        density: 3.0,
        strokes: 0,
        sides: 0.0,
        tests: 0.0,
        shaded: 0.0,
    };
    card(
        &mut weighed,
        &gem,
        Area::new(0, 0, 900, 700),
        &look,
        State::REST,
    );
    assert_eq!(weighed.strokes, 1);
}

#[test]
fn polygons_and_gaps_at_the_edge_of_every_coordinate_are_bounded() {
    let everywhere = [f32::MIN, f32::MIN, f32::MAX, f32::MAX];
    let corner = Point::new(0.0, 0.0);
    for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for broken in [Point::new(odd, 1.0), Point::new(1.0, odd)] {
            let points = [corner, broken, Point::new(4.0, 4.0)];
            assert_eq!(geometry::polygon_bounds(&points, everywhere), None);
            assert!(recorded(|p| DefaultRows(p).polygon(&points, Color::BLACK)).is_empty());
        }
    }
    let vast = [
        Point::new(f32::MIN, f32::MIN),
        Point::new(f32::MAX, f32::MIN),
        Point::new(0.0, f32::MAX),
    ];
    assert_eq!(
        geometry::polygon_bounds(&vast, [0.0, 0.0, 30.0, 20.0]),
        Some([0, 0, 30, 20])
    );
    assert_eq!(
        geometry::polygon_bounds(&vast, [30.0, 0.0, 30.0, 20.0]),
        None
    );
    assert!(recorded(|p| DefaultRows(p).polygon(&vast, Color::BLACK)).len() <= 65);

    let theme = drawing(&[(
        Kind::Card,
        json!([{ "draw": { "repeat": { "axis": "y", "cells": { "count": 2 },
            "gap": { "px": 4000.0 }, "gap_color": "shadow",
            "ops": [{ "draw": { "box": { "fill": { "solid": "mark" } } } }] } } }]),
    )]);
    let look = look(Family::Shell, 0.0);
    for area in [
        Area::new(0, 0, 9, i32::MAX),
        Area::new(0, i32::MIN, 9, i32::MAX),
        Area::new(i32::MIN, i32::MIN, 9, i32::MAX),
    ] {
        let drawn = recorded(|p| card(p, &theme, area, &look, State::REST));
        let boxes: Vec<_> = drawn[1..].iter().flat_map(extents).collect();
        assert_eq!(boxes.len(), 3);
        assert_eq!(boxes[2].bottom(), area.bottom());
        assert!(boxes.iter().all(|part| part.height > 0));
        for state in [
            State::REST,
            State::REST.selected(true),
            State::REST.mixed(true),
        ] {
            let _ = recorded(|p| switch(p, &glass(), area, &look, state));
        }
    }
}

/// Fills polygons as a painter without a way of its own does.
struct DefaultRows<'a>(&'a mut Recording);

impl Painter for DefaultRows<'_> {
    fn fill(&mut self, area: Area, color: Color) {
        self.0.fill(area, color);
    }
    fn shaped(&mut self, _: &Shaped) {}
    fn stroke(&mut self, _: Point, _: Point, _: f32, _: Color) {}
    fn text(&mut self, _: Area, _: &Text<'_>) {}
    fn image(&mut self, _: Area, _: &Image<'_>) {}
    fn icon(&mut self, _: Area, _: Icon, _: Color) {}
}

#[test]
fn a_repetition_reaches_the_end_of_its_box_however_long_that_is() {
    let theme = drawing(&[(
        Kind::Card,
        json!([{ "draw": { "repeat": { "axis": "y",
            "cells": { "every": { "size": { "px": 1.0 } } }, "gap": { "px": 3.0 },
            "ops": [{ "draw": { "box": { "fill": { "solid": "mark" } } } }] } } }]),
    )]);
    let look = look(Family::Widgets, 0.0);
    for height in [1, 4, 41, 256, 257, 2160] {
        let area = Area::new(0, 7, 30, height);
        let rows: Vec<Area> = shown(recorded(|p| card(p, &theme, area, &look, State::REST)))
            .iter()
            .flat_map(extents)
            .collect();
        assert!(rows.len() <= MAX_REPEAT as usize);
        let pitch = (height + 63) / 64;
        assert!(
            area.bottom() - rows[rows.len() - 1].y <= pitch.max(4),
            "{height}"
        );
        if height <= 256 {
            assert_eq!(rows.len() as i32, (height + 3) / 4);
            assert!(rows.iter().all(|row| row.height == 1));
        }
    }
}

#[test]
fn a_recipe_s_lengths_grow_with_the_text() {
    let _adopted = AdoptedGuard::capture();
    let theme = drawing(&[(
        Kind::Card,
        json!([{ "draw": { "edge_band": {
            "side": "bottom", "thickness": { "px": 3.0 }, "color": "accent" } } }]),
    )]);
    let area = Area::new(0, 0, 80, 40);
    let look = look(Family::Widgets, 0.0);
    for (percent, deep) in [(75, 2), (100, 3), (130, 4)] {
        let mut snapshot = crate::appearance::Snapshot::default();
        snapshot.preferences.text_size = crate::appearance::TextSize::from_percent(percent);
        crate::appearance::adopt(snapshot);
        let bands = shown(recorded(|p| card(p, &theme, area, &look, State::REST)));
        assert_eq!(extents(&bands[0]), [Area::new(0, 40 - deep, 80, deep)]);
    }
}

fn written(kind: Kind, recipe: Value) -> Theme {
    let mut theme = coloured();
    theme.skin_recipes =
        SkinRecipes::default().with(kind, serde_json::from_value(recipe).expect("a recipe"));
    theme.validate().expect("a drawable theme");
    theme
}

#[test]
fn what_one_control_alone_may_ask_for_is_refused_to_the_others() {
    let refused = |kind: Kind, recipe: Value| {
        let read = serde_json::from_value::<SkinRecipe>(recipe.clone());
        assert!(
            read.is_err() || read.is_ok_and(|read| read.validate(kind).is_err()),
            "{} {recipe}",
            kind.name()
        );
    };
    let ops = json!([{ "draw": { "box": { "fill": { "solid": "mark" } } } }]);
    for kind in Kind::ALL {
        for (own, part) in [
            (Kind::Veil, json!({ "base": {} })),
            (
                Kind::TitleBar,
                json!({ "reserve": { "width": { "px": 9.0 } } }),
            ),
            (Kind::Button, json!({ "content": { "x": 1.0 } })),
        ] {
            let mut recipe = part;
            recipe["ops"] = ops.clone();
            if kind != own {
                refused(kind, recipe);
            } else {
                let read: SkinRecipe = serde_json::from_value(recipe).expect("a recipe");
                read.validate(kind).expect("its own");
            }
        }
    }
    // A label may step aside, never away, and a bar keeps a room it can tell without being drawn.
    refused(Kind::Button, json!({ "content": { "x": 4.5 }, "ops": ops }));
    refused(
        Kind::TitleBar,
        json!({ "reserve": { "width": { "share": 0.5 } }, "ops": ops }),
    );
    refused(
        Kind::TitleBar,
        json!({ "reserve": { "width": { "px": 9.0, "plus": { "long": 1.0 } } }, "ops": ops }),
    );
    refused(Kind::Curtain, json!({ "base": {}, "ops": [] }));
    refused(
        Kind::TitleBar,
        json!({ "ops": [{ "draw": { "sweep": {
            "strip": {}, "steps": 13, "strength": 0.5, "color": "mark" } } }] }),
    );
}

fn lines(down: f32, across: Option<f32>, size: f32) -> Value {
    let mut tiles = json!({ "down": { "px": down }, "marks": [
        { "rect": { "width": { "px": size }, "height": { "px": size } }, "color": "mark" } ] });
    if let Some(across) = across {
        tiles["across"] = json!({ "px": across });
    }
    json!([{ "draw": { "tiles": tiles } }])
}

/// A pattern stands still on the surface, whatever of it a control shows, and a surface laid in
/// pieces shows the one it would show whole.
#[test]
fn a_pattern_is_counted_from_the_surface_and_carries_on_from_piece_to_piece() {
    let theme = drawing(&[(Kind::Curtain, lines(7.0, Some(11.0), 3.0))]);
    let look = look(Family::Shell, 0.0);
    let mut seen = std::collections::BTreeSet::new();
    let mut lit = |area: Area| {
        let mut pixels = std::collections::BTreeSet::new();
        for op in &recorded(|p| curtain(p, &theme, area, &look))[1..] {
            let Op::Fill(_, at, _) = op else {
                panic!("{op:?}")
            };
            assert!(at.x >= area.x && at.right() <= area.right());
            assert!(at.y >= area.y && at.bottom() <= area.bottom());
            for x in at.x..at.right() {
                for y in at.y..at.bottom() {
                    assert!(pixels.insert((x, y)), "a mark laid twice");
                }
            }
        }
        seen.extend(pixels.iter().copied());
        pixels
    };
    let whole = lit(Area::new(-25, -13, 90, 61));
    for (x, y) in &whole {
        assert!(x.rem_euclid(11) < 3 && y.rem_euclid(7) < 3);
    }
    assert_eq!(
        whole.len(),
        (-25..65)
            .flat_map(|x: i32| (-13..48).map(move |y: i32| (x, y)))
            .filter(|(x, y)| x.rem_euclid(11) < 3 && y.rem_euclid(7) < 3)
            .count()
    );
    let mut pieces = lit(Area::new(-25, -13, 32, 61));
    pieces.extend(lit(Area::new(7, -13, 58, 20)));
    pieces.extend(lit(Area::new(7, 7, 58, 41)));
    assert_eq!(pieces, whole);
}

/// The finest pattern on the largest display, and on no display at all: so many marks and no more,
/// spread over all of it and still where the surface puts them.
#[test]
fn a_pattern_stays_within_its_marks_on_every_display() {
    let look = look(Family::Shell, 0.0);
    let dense = json!([
        { "draw": { "tiles": { "across": { "px": 2.0 }, "down": { "px": 2.0 }, "marks":
            vec![json!({ "rect": { "width": { "px": 1.0 }, "height": { "px": 1.0 } },
                "color": "mark" }); 4] } } },
        { "draw": { "tiles": { "across": { "px": 2.0 }, "down": { "px": 2.0 }, "marks": [
            { "rect": { "width": { "px": 4000.0 }, "height": { "px": 4000.0 } },
              "crossing": true, "color": "mark" } ] } } },
    ]);
    let rows = lines(2.0, None, 1.0);
    for ops in [dense, rows] {
        let theme = drawing(&[(Kind::Curtain, ops.clone()), (Kind::Card, ops)]);
        for area in [
            Area::new(0, 0, 1, 1),
            Area::new(3, 5, 90, 30),
            Area::new(0, 0, 3840, 2160),
            Area::new(-7680, 11, 7680, 4320),
            Area::new(0, 0, 3, i32::MAX),
            Area::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX),
            Area::new(i32::MAX - 5, i32::MAX - 5, i32::MAX, i32::MAX),
        ] {
            for draw in [
                recorded(|p| curtain(p, &theme, area, &look)),
                recorded(|p| card(p, &theme, area, &look, State::REST)),
            ] {
                assert!(draw.len() <= (MAX_TILED + 2) as usize, "{}", draw.len());
                let mut covered = 0_i64;
                for at in draw.iter().flat_map(extents) {
                    assert!(at.x >= area.x && at.y >= area.y);
                    assert!(at.right() <= area.right() && at.bottom() <= area.bottom());
                    covered += i64::from(at.width) * i64::from(at.height);
                }
                // However many marks there are, they add up to a few layers of the control.
                let own = i64::from(area.width) * i64::from(area.height);
                assert!(covered <= own.saturating_mul(8), "{area:?}");
            }
        }
    }
    // Too many for a whole display: every second, fourth or eighth, to its very end.
    let theme = drawing(&[(Kind::Curtain, lines(2.0, Some(2.0), 1.0))]);
    let area = Area::new(0, 0, 3840, 2160);
    let marks: Vec<Area> = recorded(|p| curtain(p, &theme, area, &look))[1..]
        .iter()
        .flat_map(extents)
        .collect();
    assert!(marks.len() > MAX_TILED as usize / 8);
    let apart = marks[1].x - marks[0].x;
    assert!(apart.count_ones() == 1 && apart > 2);
    assert!(marks
        .iter()
        .all(|mark| mark.x % apart == 0 && mark.y % apart == 0));
    assert!(marks.iter().any(|mark| mark.right() > 3840 - apart));
    assert!(marks.iter().any(|mark| mark.bottom() > 2160 - apart));

    // A small control gets no more than it can show.
    let theme = drawing(&[(Kind::Card, lines(2.0, Some(2.0), 1.0))]);
    let small = recorded(|p| card(p, &theme, Area::new(0, 0, 100, 30), &look, State::REST));
    assert!(small.len() <= 257, "{}", small.len());
}

/// Whatever is asked for at a window's frame, the window's own pixels are never drawn on.
#[test]
fn a_frame_s_art_stands_outside_what_it_surrounds() {
    let places = [
        "whole",
        "top_left",
        "top",
        "top_right",
        "right",
        "bottom_right",
        "bottom",
        "bottom_left",
        "left",
    ];
    let mut ops = Vec::new();
    for place in places {
        for (x, width) in [(-900.0, 1900.0), (0.0, 30.0), (900.0, 4000.0)] {
            let rect = json!({ "x": { "px": x }, "y": { "px": x },
                "width": { "px": width }, "height": { "px": width } });
            ops.push(
                json!({ "within": place, "draw": { "group": { "rect": rect, "ops": [
                { "draw": { "box": { "corners": { "form": "round", "size": { "px": 3.0 } },
                    "fill": { "solid": "mark" } } } },
            ] } } }),
            );
            ops.push(json!({ "within": place,
                "draw": { "box": { "rect": rect, "fill": { "solid": "accent" } } } }));
        }
    }
    let tiles = lines(3.0, Some(3.0), 2.0);
    for ops in [
        Value::Array(ops[..36].to_vec()),
        Value::Array(ops[18..].to_vec()),
        tiles,
    ] {
        let theme = drawing(&[
            (Kind::FocusBorder, ops.clone()),
            (Kind::CaptureOutline, ops),
        ]);
        let look = look(Family::Shell, 0.0);
        for reach in [1, 2, 4, 9] {
            for window in [
                Area::new(50, 60, 300, 200),
                Area::new(50, 60, 3, 200),
                Area::new(0, 0, 1, 1),
            ] {
                let inner = window.inset(reach);
                for (clear, drawn) in [
                    (
                        window,
                        recorded(|p| focus_border(p, &theme, window, reach, &look)),
                    ),
                    (
                        inner,
                        recorded(|p| capture_outline(p, &theme, window, reach, &look)),
                    ),
                ] {
                    let most = window.inset(-reach - 16);
                    assert!(!drawn.is_empty());
                    for at in drawn.iter().flat_map(extents).filter(|at| !at.is_empty()) {
                        let apart = clear.is_empty()
                            || at.right() <= clear.x
                            || at.x >= clear.right()
                            || at.bottom() <= clear.y
                            || at.y >= clear.bottom();
                        assert!(apart, "{at:?} on {clear:?}");
                        assert!(at.x >= most.x && at.right() <= most.right());
                        assert!(at.y >= most.y && at.bottom() <= most.bottom());
                    }
                }
            }
        }
    }
}

/// A veil dims and takes the pointer, and a curtain hides, whatever their recipes make of them.
#[test]
fn a_veil_keeps_its_dim_and_a_curtain_its_sheet() {
    let area = Area::new(0, 0, 900, 700);
    let dim = Color::rgba(0, 0, 0, 150);
    let look = Look::new(Family::Shell).rest(dim).blur(20.0);
    let glass = written(
        Kind::Veil,
        json!({ "base": { "blur": 2.0, "look_blur": 0.5, "tint": "transparent" }, "ops": [] }),
    );
    let drawn = recorded(|p| veil(p, &glass, area, &look, State::REST));
    let [Op::Backdrop(Part::Ground, at, corners, blur, tint)] = drawn[..] else {
        panic!("{drawn:?}")
    };
    assert_eq!((at, corners, blur), (area, Corners::SQUARE, 12.0));
    assert_eq!(tint.alpha(), dim.alpha());
    // Nothing to blur with is the plain dim, and what is chosen through it stays clear.
    let plain = look.blur(0.0);
    let base = written(
        Kind::Veil,
        json!({ "base": { "look_blur": 1.0 }, "ops": [] }),
    );
    for (look, state) in [
        (plain, State::REST),
        (
            look.selected(Color::rgba(1, 1, 1, 9)),
            State::REST.selected(true),
        ),
    ] {
        assert_eq!(
            recorded(|p| veil(p, &base, area, &look, state)),
            recorded(|p| veil(p, &coloured(), area, &look, state))
        );
    }
    for blur in [f32::NAN, f32::INFINITY, -4.0] {
        let drawn = recorded(|p| veil(p, &base, area, &look.blur(blur), State::REST));
        assert_eq!(drawn, [Op::Fill(Part::Ground, area, dim)], "{blur}");
    }

    let sheet = look.rest(Color::rgb(9, 8, 7)).mark(Color::rgb(200, 1, 1));
    let lattice = drawing(&[(Kind::Curtain, lines(40.0, Some(40.0), 1.0))]);
    let drawn = recorded(|p| curtain(p, &lattice, area, &sheet));
    assert!(drawn.len() > 1);
    assert_eq!(
        drawn[0],
        Op::Fill(Part::Ground, area, Color::rgb(9, 8, 7)),
        "the whole opaque sheet comes first"
    );
}

/// A title bar's art leaves room for its window's name, and its buttons to be told apart, however
/// much it asks for; and nothing moves for a person who asked for less of that.
#[test]
fn a_title_bar_s_art_leaves_its_name_and_its_buttons_alone() {
    let _adopted = AdoptedGuard::capture();
    let flood = |place: &str| {
        json!({ "within": place, "draw": { "box": {
            "rect": { "x": { "px": -500.0 }, "y": { "px": -500.0 },
                "width": { "px": 4000.0 }, "height": { "px": 4000.0 } },
            "fill": { "solid": "error" } } } })
    };
    // Solid shadows thrown far past the strip, from all over it.
    let cast = |place: &str, offset: [f32; 2], spread: f32| {
        json!({ "within": place, "draw": { "box": { "fill": { "solid": "error" }, "glow": {
            "offset": offset, "blur": 0.0, "spread": spread, "look_offset": 8.0,
            "look_spread": 8.0, "color": "warning" } } } })
    };
    let greedy = written(
        Kind::TitleBar,
        json!({
            "reserve": { "width": { "px": 4000.0 } },
            "ops": [flood("head"), flood("foot"), flood("reserved"), flood("whole"),
                { "draw": { "sweep": { "strip": { "share": 1.0 }, "steps": 12, "strength": 1.0,
                    "color": "accent" } } },
                cast("head", [64.0, 0.0], 0.0), cast("foot", [0.0, 64.0], 1.0),
                cast("whole", [0.0, 0.0], 64.0), cast("reserved", [64.0, 64.0], 0.0),
                { "within": "reserved", "draw": { "box": {
                    "rect": { "x": { "px": 40.0 }, "align_y": "center",
                        "width": { "px": 4.0 }, "height": { "px": 4.0 } },
                    "glow": { "blur": 4.0, "color": "warning" } } } },
                { "within": "reserved", "draw": { "code": { "color": "mark" } } },
                { "within": "reserved", "draw": { "trace": { "color": "mark" } } },
                { "when": [{ "busy": true }], "draw": { "box": { "fill": { "solid": "mark" } } } },
            ],
        }),
    );
    let look = look(Family::Shell, 0.0);
    for width in [-5, 0, 1, 90, 150, 240, 300, 319, 320, 400, 900, i32::MAX] {
        let kept = title_art_width(&greedy, &look, width);
        assert!((0..=160).contains(&kept), "{width}");
        // Three buttons and the padding on either side of the name come off first, and what is left
        // holds the badge of a window a chat controls and as much again for the name.
        assert!(
            kept == 0 || width - 3 * 34 - 2 * 10 - kept >= 168,
            "{width}"
        );
    }
    assert_eq!(title_art_width(&greedy, &look, 900), 160);
    // So do the larger buttons and gaps a theme has of its own.
    let mut roomy = greedy.clone();
    roomy.spacing.shell.title_button_width = 90;
    roomy.spacing.shell.title_bar_padding = 24;
    for (theme, narrow, wide) in [(&greedy, 449, 450), (&roomy, 729, 730)] {
        assert_eq!(title_art_width(theme, &look, narrow), 0);
        assert_eq!(title_art_width(theme, &look, wide), 160);
    }
    let modest = written(
        Kind::TitleBar,
        json!({ "reserve": { "width": { "px": 20.0 }, "keep": { "px": 500.0 } },
            "ops": [{ "draw": { "box": { "fill": { "solid": "mark" } } } }] }),
    );
    assert_eq!(title_art_width(&modest, &look, 621), 0, "what it keeps");
    assert_eq!(title_art_width(&modest, &look, 622), 20);
    assert!(title_readout_width(&greedy, &look) > 0);
    // Panels of the Mutator borrow the bar and none of its art.
    let panel = Look {
        family: Family::Mutator,
        ..look
    };
    assert_eq!(title_art_width(&greedy, &panel, 900), 0);
    assert_eq!(title_readout_width(&greedy, &panel), 0);

    let activity = [255; 40];
    let draw = |area: Area, scan: Option<f32>, marks: bool| {
        let button = TitleControl {
            area: Area {
                x: area.right() - 40,
                width: 40,
                ..area
            },
            icon: Icon::Close,
            look,
            state: State::REST,
        };
        let live = TitleLive {
            focused: true,
            code: Some(u32::MAX),
            activity: &activity,
            scan,
            ..TitleLive::NONE
        };
        let standard = recorded(|p| {
            title_bar_live(p, &coloured(), area, &look, &[button], marks, &live);
        });
        let drawn = recorded(|p| title_bar_live(p, &greedy, area, &look, &[button], marks, &live));
        assert!(drawn.len() <= MAX_CALLS as usize);
        // The mark on the button comes after all of it.
        let plate = standard.len() - usize::from(marks);
        assert_eq!(drawn.last() == standard.last(), marks);
        let art = drawn[plate..drawn.len() - usize::from(marks)].to_vec();
        // Only what stays in the strip before the buttons is cast at all.
        for op in &art {
            if let Op::Shaped(_, Shaped { glow: Some(_), .. }) = op {
                let at = extents(op)[0];
                assert!(at.x >= area.x && at.right() <= button.area.x, "{at:?}");
                assert!(at.y >= area.y && at.bottom() <= area.bottom(), "{at:?}");
            }
        }
        for at in art.iter().flat_map(extents).filter(|at| !at.is_empty()) {
            assert!(at.x >= area.x && at.right() <= area.right());
            if at.right() > button.area.x {
                let rim = (area.height / 4).clamp(1, 4);
                assert!(at.height <= rim, "{at:?} in {area:?}");
                assert!(at.y == area.y || at.bottom() == area.bottom());
            }
        }
        art
    };
    for height in [1, 5, 12, 28, 60] {
        for scan in [
            None,
            Some(0.0),
            Some(0.5),
            Some(1.0),
            Some(f32::NAN),
            Some(7.0),
        ] {
            for marks in [true, false] {
                draw(Area::new(11, 5, 640, height), scan, marks);
            }
        }
    }
    let bar = Area::new(11, 5, 640, 28);
    let still = draw(bar, None, true);
    let glows = still
        .iter()
        .filter(|op| matches!(op, Op::Shaped(_, Shaped { glow: Some(_), .. })));
    assert_eq!(glows.count(), 1, "the one that stays");
    assert!(draw(bar, Some(0.5), true).len() > still.len());
    assert_eq!(draw(bar, Some(f32::NAN), true), still);
    let mut snapshot = crate::appearance::Snapshot::default();
    snapshot.preferences.reduced_motion = true;
    crate::appearance::adopt(snapshot);
    assert_eq!(draw(bar, Some(0.5), true), still);
}

/// The outline of keyboard focus may stand further in, and is whole on every side of the smallest
/// control; a label moves a few pixels at most.
#[test]
fn the_keyboard_outline_stays_whole_and_inside_wherever_a_recipe_puts_it() {
    let ring = Color::rgb(255, 200, 0);
    for inset in [0.0, 1.0, 3.0, 4096.0, -4096.0] {
        let theme = written(
            Kind::Button,
            json!({
                "focus": { "inset": { "px": inset },
                    "corners": { "form": "cut", "size": { "share": 8.0 } } },
                "content": { "x": 4.0, "y": -4.0 },
                "ops": [{ "draw": { "box": { "fill": { "solid": "mark" } } } }],
            }),
        );
        let look = look(Family::Widgets, 4.0);
        assert!((0..=8).contains(&look.button_outline_inset(&theme)));
        for side in [5, 6, 7, 9, 13, 18, 24, 60] {
            let area = Area::new(7, 9, side * 2, side);
            for width in [1, 2] {
                for look in [look.focus(width, ring), look.edge(width, ring)] {
                    let drawn =
                        recorded(|p| button(p, &theme, area, &look, State::REST.focused(true)));
                    let bounds = match &drawn[drawn.len() - 1] {
                        Op::Shaped(Part::Edge, shaped) => {
                            assert_eq!(shaped.edge, Some(Edge::new(width as f32, ring)));
                            shaped.area
                        }
                        _ => {
                            let bands: Vec<Area> =
                                drawn[drawn.len() - 4..].iter().flat_map(extents).collect();
                            let outer = Area {
                                height: bands[1].bottom() - bands[0].y,
                                ..bands[0]
                            };
                            assert_eq!(outer.edges(width).to_vec(), bands);
                            outer
                        }
                    };
                    let inner = bounds.inset(width);
                    assert!(!inner.is_empty(), "{side} {inset}: {bounds:?}");
                    let least = area.inset(if inset > 0.0 { 8 } else { 0 });
                    assert!(bounds.x >= area.x && bounds.right() <= area.right());
                    assert!(least.is_empty() || bounds.width >= least.width);
                    let held = button_inside(&theme, area, &look, State::REST);
                    assert_eq!((held.x - area.x, held.y - area.y), (4, -4));
                }
            }
        }
    }
}

/// Working lengths out is bounded by itself: a recipe that measures without end and draws nothing
/// by it leaves the standard control, also where it would have drawn something afterwards.
#[test]
fn lengths_nobody_sees_are_not_worked_out_for_ever() {
    let mut long = json!({ "px": 1.0 });
    for _ in 1..MAX_LENGTH_PARTS {
        long = json!({ "share": 0.1, "plus": long });
    }
    let point = json!({ "x": long, "y": long });
    let unseen = json!({ "draw": { "polygon": { "color": "transparent",
        "points": vec![point; 16] } } });
    let speck = json!({ "draw": { "box": { "fill": { "solid": "mark" } } } });
    let area = Area::new(0, 0, 900, 700);
    let look = look(Family::Shell, 0.0);
    let drawn = |theme: &Theme| recorded(|p| card(p, theme, area, &look, State::REST));
    let endless = drawing(&[(
        Kind::Card,
        json!([
            { "draw": { "repeat": { "axis": "x", "cells": { "count": MAX_REPEAT },
                "ops": [unseen, unseen, unseen] } } },
            speck,
        ]),
    )]);
    assert_eq!(drawn(&endless), drawn(&coloured()));
    let short = drawing(&[(Kind::Card, json!([unseen, speck]))]);
    assert_ne!(drawn(&short), drawn(&coloured()));
}

/// The same unevenness in every frame, different from cell to cell, and never past its bounds.
#[test]
fn jitter_is_the_same_every_time_and_stays_within_its_steps() {
    let teeth = |seed: u32| {
        drawing(&[(
            Kind::Card,
            json!([{ "draw": { "repeat": { "axis": "y",
                "cells": { "every": { "size": { "px": 4.0 } } },
                "ops": [{ "draw": { "box": { "fill": { "solid": "mark" }, "rect": {
                    "width": { "px": 10.0, "jitter": { "steps": 7, "seed": seed, "px": 3.0 } },
                } } } }] } } }]),
        )])
    };
    let look = look(Family::Shell, 0.0);
    let widths = |seed: u32, x: i32| -> Vec<i32> {
        let area = Area::new(x, 5, 90, 200);
        recorded(|p| card(p, &teeth(seed), area, &look, State::REST))[1..]
            .iter()
            .flat_map(extents)
            .map(|at| at.width)
            .collect()
    };
    let drawn = widths(3, 0);
    assert_eq!(drawn.len(), 50);
    assert_eq!(drawn, widths(3, 777), "it travels with the control");
    assert_ne!(drawn, widths(4, 0));
    let kinds: std::collections::BTreeSet<i32> = drawn.into_iter().collect();
    assert!(kinds
        .iter()
        .all(|width| (10..=28).contains(width) && (width - 10) % 3 == 0));
    assert!(kinds.len() >= 5);
}

/// Writes down what is asked to fall on nothing a ring surrounds.
#[derive(Default)]
struct Sparing {
    spared: Option<Area>,
    boxes: Vec<(Shaped, Option<Area>)>,
    fills: Vec<Area>,
}

impl Painter for Sparing {
    fn cast_outside(&mut self, inner: Option<Area>) {
        self.spared = inner;
    }
    fn fill(&mut self, area: Area, _: Color) {
        self.fills.push(area);
    }
    fn shaped(&mut self, shaped: &Shaped) {
        self.boxes.push((*shaped, self.spared));
    }
    fn stroke(&mut self, _: Point, _: Point, _: f32, _: Color) {}
    fn text(&mut self, _: Area, _: &Text<'_>) {}
    fn image(&mut self, _: Area, _: &Image<'_>) {}
    fn icon(&mut self, _: Area, _: Icon, _: Color) {}
}

/// A ring may be lit by its look's own shadow alone, kept off the window it surrounds; what is
/// captured has none cast on it. Recipes nobody checked are held to the same.
#[test]
fn nothing_is_cast_on_a_window_by_its_ring_or_on_what_is_captured() {
    let lit =
        |glow: &Value| -> SkinRecipe { recipe(json!([{ "draw": { "box": { "glow": glow } } }])) };
    let buried = |glow: &Value| -> SkinRecipe {
        recipe(json!([{ "draw": { "group": { "rect": {},
            "ops": [{ "draw": { "box": { "glow": glow } } }] } } }]))
    };
    let own = json!({ "look_offset": 1.0, "look_blur": 1.0, "look_spread": 1.0, "color": "glow" });
    let medallion = json!({ "look_blur": 0.65, "least_blur": 4.0, "color": "glow" });
    for allowed in [&own, &medallion] {
        for recipe in [lit(allowed), buried(allowed)] {
            assert!(recipe.validate(Kind::FocusBorder).is_ok());
            assert!(recipe.validate(Kind::CaptureOutline).is_err());
        }
    }
    for (part, value) in [
        ("offset", json!([0.0, 64.0])),
        ("blur", json!(0.5)),
        ("spread", json!(64.0)),
        ("look_offset", json!(1.5)),
        ("look_blur", json!(2.0)),
        ("look_spread", json!(8.0)),
        ("least_blur", json!(5.0)),
        ("color", json!("error")),
        ("color", json!({ "with_alpha": ["glow", 1.0] })),
    ] {
        let mut more = own.clone();
        more[part] = value;
        for recipe in [lit(&more), buried(&more)] {
            assert!(recipe.validate(Kind::FocusBorder).is_err(), "{part}");
            assert!(recipe.validate(Kind::Card).is_ok(), "{part}");
        }
    }

    let thrown = json!({ "offset": [64.0, 64.0], "blur": 0.0, "spread": 64.0, "look_spread": 8.0,
        "color": "error" });
    let hostile = recipe(json!([
        { "draw": { "box": { "glow": own } } },
        { "draw": { "box": { "fill": { "solid": "mark" }, "glow": thrown } } },
        { "within": "top_left",
            "draw": { "box": { "fill": { "solid": "mark" }, "glow": thrown } } },
    ]));
    let mut theme = coloured();
    theme.skin_recipes = SkinRecipes::default()
        .with(Kind::FocusBorder, hostile.clone())
        .with(Kind::CaptureOutline, hostile);
    assert!(theme.validate().is_err());
    let look = look(Family::Shell, 0.0).glow(Some(Glow {
        offset: [0.0, 30.0],
        blur: 0.0,
        spread: 40.0,
        color: Color::rgb(255, 0, 0),
    }));
    let window = Area::new(100, 80, 300, 200);
    let apart = |at: Area, inner: Area| {
        at.is_empty()
            || at.right() <= inner.x
            || at.x >= inner.right()
            || at.bottom() <= inner.y
            || at.y >= inner.bottom()
    };
    for reach in [1, 3, 8] {
        let mut drawn = Sparing::default();
        focus_border(&mut drawn, &theme, window, reach, &look);
        assert!(drawn.boxes.iter().any(|(shaped, _)| shaped.glow.is_some()));
        assert_eq!(drawn.spared, None, "and given back");
        for (shaped, spared) in &drawn.boxes {
            assert!(apart(shaped.area, window));
            assert_eq!(*spared, shaped.glow.map(|_| window));
        }
        let mut drawn = Sparing::default();
        capture_outline(&mut drawn, &theme, window, reach, &look);
        assert!(!drawn.fills.is_empty());
        let inner = window.inset(reach);
        for (shaped, _) in &drawn.boxes {
            assert_eq!(shaped.glow, None);
            assert!(apart(shaped.area, inner));
        }
        assert!(drawn.fills.iter().all(|area| apart(*area, inner)));
    }
}

/// A document of endless recipes is refused as it is read, and the outline of keyboard focus stands
/// where those who leave room for it were told.
#[test]
fn recipes_past_their_number_and_insets_that_follow_the_size_are_refused() {
    let many = |count: usize| -> Value {
        (0..count)
            .map(|index| {
                let standard = json!({ "ops": [{ "draw": "standard" }] });
                (format!("kind-{index}"), standard)
            })
            .collect()
    };
    assert!(serde_json::from_value::<SkinRecipes>(many(64)).is_ok());
    assert!(serde_json::from_value::<SkinRecipes>(many(65)).is_err());
    // Nothing past the first too many is looked at, down to its not being JSON.
    let mut text = serde_json::to_string(&many(65)).unwrap();
    text.truncate(text.len() - 1);
    text.push_str(", [[[ and so on");
    let error = serde_json::from_str::<SkinRecipes>(&text).unwrap_err();
    assert!(error.is_data(), "{error}");

    for (inset, allowed) in [
        (
            json!({ "px": 2.0, "bevel": 1.0, "edge": 1.0, "least": 2.0 }),
            true,
        ),
        (json!({ "share": 0.1 }), false),
        (json!({ "px": 1.0, "floor": { "short": 0.1 } }), false),
        (json!({ "jitter": { "steps": 3, "px": 1.0 } }), false),
    ] {
        let recipe: SkinRecipe = serde_json::from_value(
            json!({ "focus": { "inset": inset }, "ops": [{ "draw": "standard" }] }),
        )
        .expect("a recipe");
        assert_eq!(recipe.validate(Kind::Button).is_ok(), allowed, "{inset}");
    }
}
