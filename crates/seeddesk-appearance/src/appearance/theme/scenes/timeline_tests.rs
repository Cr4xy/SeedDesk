//! What a timeline may say, and what is refused before any of it is drawn.

use super::*;
use serde_json::{json, Value};

fn read(written: Value) -> Result<SceneTimeline, String> {
    let timeline: SceneTimeline =
        serde_json::from_value(written).map_err(|error| error.to_string())?;
    timeline.validate()?;
    Ok(timeline)
}

fn drawing(draw: Value) -> Value {
    json!({"steps": [{"draw": [draw]}]})
}

/// A fill whose right edge is `number`.
fn placed(number: Value) -> Value {
    drawing(json!({"fill": {"area": {"right": number}, "color": "text"}}))
}

#[track_caller]
fn refused(written: Value, reason: &str) {
    let refusal = read(written).expect_err("refused");
    assert!(refusal.contains(reason), "{refusal:?} says {reason:?}");
}

#[test]
fn a_timeline_reads_as_it_is_written() {
    let written = json!({
        "reversed": true,
        "values": [
            {"name": "open", "is": {"phase": {"to": 0.75, "ease": "ease_out_back"}}},
            {"name": "reach", "is": {"mul": [{"value": "open"}, "width", 0.5]}}
        ],
        "steps": [
            {"draw": [{"fill": {"color": {"fade": ["curtain", {"sub": [1.0, "progress"]}]}}}]},
            {
                "when": [{"less": [0.0, {"value": "reach"}]}, {"at_most": ["progress", 0.75]}],
                "repeat": {"count": 12.0, "around": {"x": 400.0, "y": 300.0, "radius": {"value": "reach"}}},
                "draw": [{"halo": {
                    "area": {"left": "x", "top": "y", "right": {"add": ["x", 4.0]}, "bottom": {"add": ["y", 4.0]}},
                    "color": {"pick": {"of": ["focus", {"mix": ["warning", "text", 0.5]}], "by": "index"}},
                    "strength": 1.0
                }}]
            },
            {"draw": [{"readout": {
                "lines": [["prompt", "product"], ["prompt", "screens", "leader", "screen_count"]],
                "left": "left", "top": {"mul": ["index", "line_height"]}, "shown": "progress", "color": "text"
            }}]}
        ]
    });
    let timeline = read(written.clone()).expect("a timeline");
    assert_eq!(serde_json::to_value(&timeline).expect("written"), written);
    assert_eq!(timeline.steps[0].draw.len(), 1);
    assert!(matches!(
        &timeline.steps[0].draw[0],
        SceneDraw::Fill { area, .. } if *area == SceneArea::default()
    ));
}

/// A scene has the theme's colours and SeedDesk's words alone, and reads nothing else.
#[test]
fn a_timeline_names_no_words_colours_or_files_of_its_own() {
    for draw in [
        json!({"readout": {"lines": [["Type your password"]], "left": 0, "top": 0, "shown": 1, "color": "text"}}),
        json!({"readout": {"lines": [[{"text": "hello"}]], "left": 0, "top": 0, "shown": 1, "color": "text"}}),
        json!({"readout": {"lines": [["window_title"]], "left": 0, "top": 0, "shown": 1, "color": "text"}}),
        json!({"fill": {"color": "#ff0000"}}),
        json!({"fill": {"color": "text", "pointer": true}}),
        json!({"image": {"path": "/etc/passwd"}}),
        json!({"shader": {"source": "void main() {}"}}),
    ] {
        assert!(read(drawing(draw.clone())).is_err(), "{draw}");
    }
    assert!(read(placed(json!({"random": []}))).is_err());
    assert!(read(placed(json!("clock"))).is_err());
}

#[test]
fn a_timeline_past_a_limit_is_refused() {
    let fill = json!({"fill": {"color": "text"}});
    let steps = |count: usize| json!({"steps": vec![json!({"draw": []}); count]});
    assert!(read(steps(MAX_STEPS)).is_ok());
    refused(steps(MAX_STEPS + 1), "48 steps");
    refused(steps(0), "no steps");
    refused(
        json!({"steps": [{"draw": vec![fill.clone(); MAX_STEP_DRAWS + 1]}]}),
        "8 drawings in one step",
    );
    refused(
        json!({"steps": [{"when": vec![json!({"less": [0, 1]}); MAX_CONDITIONS + 1], "draw": []}]}),
        "4 conditions",
    );
    let named = |count: usize| {
        let values: Vec<Value> = (0..count)
            .map(|at| json!({"name": format!("v{at}"), "is": 1}))
            .collect();
        json!({"values": values, "steps": [{"draw": []}]})
    };
    assert!(read(named(MAX_VALUES)).is_ok());
    refused(named(MAX_VALUES + 1), "32 values");
    for count in [-1.0, MAX_REPEAT as f32 + 1.0] {
        refused(
            json!({"steps": [{"repeat": {"count": count}, "draw": []}]}),
            "repeats a step",
        );
    }
    refused(
        placed(json!({"add": vec![1; MAX_PARTS + 1]})),
        "8 parts in one operation",
    );
    refused(placed(json!({"max": []})), "over nothing");
    refused(
        drawing(json!({"fill": {"color": {"pick": {"of": [], "by": 0}}}})),
        "over nothing",
    );
    let wide = json!({"add": vec![json!({"add": vec![1; MAX_PARTS]}); MAX_PARTS]});
    refused(
        json!({"steps": vec![json!({"draw": [
            {"fill": {"area": {"left": wide, "right": wide}, "color": "text"}}
        ]}); MAX_STEPS]}),
        "2048 numbers",
    );
    let nested = |depth: usize| (1..depth).fold(json!(1), |within, _| json!({"abs": within}));
    assert!(read(placed(nested(MAX_DEPTH))).is_ok());
    refused(placed(nested(MAX_DEPTH + 1)), "16 levels");
    let mixed = (0..MAX_DEPTH).fold(json!("text"), |within, _| json!({"fade": [within, 1]}));
    refused(drawing(json!({"fill": {"color": mixed}})), "16 levels");
}

#[test]
fn a_number_too_large_or_none_at_all_is_refused() {
    assert!(read(placed(json!(MAX_NUMBER))).is_ok());
    for number in [json!(70_000), json!(-70_000), json!(1e300)] {
        refused(placed(number), "past 65536");
    }
    let mut timeline = read(placed(json!(0))).expect("a timeline");
    for number in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        timeline.steps[0].draw = vec![SceneDraw::Halo {
            area: SceneArea::default(),
            color: SceneColor::Text,
            strength: number.into(),
        }];
        assert!(timeline.validate().is_err(), "{number}");
    }
}

#[test]
fn a_name_is_used_only_where_it_means_something() {
    for (op, place) in [
        ("index", "a repetition"),
        ("count", "a repetition"),
        ("x", "round a circle"),
        ("line_height", "a readout"),
    ] {
        refused(placed(json!(op)), place);
    }
    refused(placed(json!({"value": "reach"})), "before naming it");
    refused(
        json!({"values": [
            {"name": "a", "is": {"value": "b"}},
            {"name": "b", "is": 1}
        ], "steps": [{"draw": []}]}),
        "before naming it",
    );
    refused(
        json!({"values": [{"name": "a", "is": 1}, {"name": "a", "is": 2}], "steps": [{"draw": []}]}),
        "twice",
    );
    for name in ["", "Reach", "a b", &"a".repeat(MAX_NAME + 1)] {
        refused(
            json!({"values": [{"name": name, "is": 1}], "steps": [{"draw": []}]}),
            "names a value",
        );
    }
}

/// A curtain or a readout is hundreds of rectangles at once.
#[test]
fn costly_drawings_are_few_and_never_repeated() {
    let readout = |lines: Value| json!({"readout": {"lines": lines, "left": 0, "top": 0, "shown": 1, "color": "text"}});
    for (draw, what) in [
        (json!({"curtain": {}}), "repeats a curtain"),
        (readout(json!([["product"]])), "repeats a readout"),
    ] {
        assert!(read(drawing(draw.clone())).is_ok());
        refused(
            json!({"steps": [{"repeat": {"count": 2}, "draw": [draw]}]}),
            what,
        );
    }
    refused(
        json!({"steps": [{"draw": [{"curtain": {}}, {"curtain": {}}]}]}),
        "1 curtains",
    );
    refused(
        json!({"steps": [{"draw": vec![readout(json!([["product"]])); MAX_READOUTS + 1]}]}),
        "2 readouts",
    );
    refused(
        drawing(readout(json!(vec![["product"]; MAX_READOUT_LINES + 1]))),
        "8 readout lines",
    );
    refused(
        drawing(readout(json!([vec!["product"; MAX_READOUT_TOKENS + 1]]))),
        "8 tokens",
    );
}

#[test]
fn every_easing_runs_from_nothing_to_the_whole() {
    use SceneEase::{EaseIn, EaseOut, EaseOutBack, Linear, Smooth};
    for ease in [Linear, Smooth, EaseIn, EaseOut, EaseOutBack] {
        assert!(ease.at(0.0).abs() < 1e-6, "{ease:?}");
        assert!((ease.at(1.0) - 1.0).abs() < 1e-6, "{ease:?}");
        assert_eq!(ease.at(-3.0), ease.at(0.0), "{ease:?}");
        assert_eq!(ease.at(3.0), ease.at(1.0), "{ease:?}");
        assert!(ease.at(f32::NAN).is_nan(), "{ease:?}");
    }
    assert!(EaseOutBack.at(0.7) > 1.0, "past the end and back");
}
