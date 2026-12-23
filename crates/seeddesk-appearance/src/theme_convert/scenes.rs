//! Built-in session scene timelines (all 10 legacy scene names) for upgrading
//! legacy `scenes.*.name` entries to declarative `scenes.*.timeline` JSON.

use crate::appearance::theme::scenes::timeline::{
    ReadoutToken, SceneArea, SceneCircle, SceneColor, SceneCondition, SceneDraw, SceneEase,
    SceneExpr, SceneOp, SceneRepeat, SceneStep, SceneTimeline, SceneValue,
};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, FRAC_PI_6, PI};
use SceneEase::{EaseIn, EaseOutBack, Linear, Smooth};
use SceneOp::{Bottom, FadeBack, Height, Index, Left, Progress, Right, Top, Width};

pub(crate) const SCENE_MOMENTS: [&str; 4] = ["unlock", "lock", "session_end", "resume"];

/// Declarative [`SceneTimeline`] matching the legacy built-in scene `name`, or
/// `None` for any unknown name.
pub(crate) fn built_in_scene_timeline(name: &str) -> Option<SceneTimeline> {
    let timeline = match name {
        "boot_readout" => boot_readout(),
        "crt_collapse" => picture_tube(false),
        "crt_warmup" => picture_tube(true),
        "book_open" => book_open(),
        "book_close" => book_close(),
        "curtains_open" => curtains_open(),
        "lights_dim" => lights(
            mul([0.55.into(), less_smooth(0.0, 1.0)]),
            by_fade_back(
                phase(0.0, 1.0, Smooth),
                mul([0.4.into(), sin(mul([PI.into(), Progress.into()]))]),
            ),
        ),
        "lights_up" => lights(
            mul([0.5.into(), sin(mul([PI.into(), Progress.into()]))]),
            less_smooth(0.0, 1.0),
        ),
        "rose_bloom" => rose_bloom(),
        "rose_vespers" => rose_vespers(),
        _ => return None,
    };
    timeline.validate().ok()?;
    Some(timeline)
}

fn add<const N: usize>(of: [SceneExpr; N]) -> SceneExpr {
    SceneOp::Add(of.into()).into()
}

fn mul<const N: usize>(of: [SceneExpr; N]) -> SceneExpr {
    SceneOp::Mul(of.into()).into()
}

fn sub(left: impl Into<SceneExpr>, right: impl Into<SceneExpr>) -> SceneExpr {
    SceneOp::Sub(left.into(), right.into()).into()
}

fn div(left: impl Into<SceneExpr>, right: impl Into<SceneExpr>) -> SceneExpr {
    SceneOp::Div(left.into(), right.into()).into()
}

fn whole(left: impl Into<SceneExpr>, right: impl Into<SceneExpr>) -> SceneExpr {
    SceneOp::Floor(div(left, right)).into()
}

fn round(of: SceneExpr) -> SceneExpr {
    SceneOp::Round(of).into()
}

fn sin(of: SceneExpr) -> SceneExpr {
    SceneOp::Sin(of).into()
}

fn cos(of: SceneExpr) -> SceneExpr {
    SceneOp::Cos(of).into()
}

fn min(left: impl Into<SceneExpr>, right: impl Into<SceneExpr>) -> SceneExpr {
    SceneOp::Min(vec![left.into(), right.into()]).into()
}

fn max(left: impl Into<SceneExpr>, right: impl Into<SceneExpr>) -> SceneExpr {
    SceneOp::Max(vec![left.into(), right.into()]).into()
}

fn phase(from: f32, to: f32, ease: SceneEase) -> SceneExpr {
    SceneOp::Phase {
        of: Progress.into(),
        from: from.into(),
        to: to.into(),
        ease,
    }
    .into()
}

fn less_smooth(from: f32, to: f32) -> SceneExpr {
    sub(1.0, phase(from, to, Smooth))
}

fn by_fade_back(ends: SceneExpr, uncovers: SceneExpr) -> SceneExpr {
    pick([ends, uncovers], FadeBack)
}

fn pick<const N: usize>(of: [SceneExpr; N], by: SceneOp) -> SceneExpr {
    SceneOp::Pick {
        of: of.into(),
        by: by.into(),
    }
    .into()
}

fn val(name: &str) -> SceneExpr {
    SceneOp::Value(name.to_owned()).into()
}

fn values<const N: usize>(of: [(&str, SceneExpr); N]) -> Vec<SceneValue> {
    of.into_iter()
        .map(|(name, is)| SceneValue {
            name: name.to_owned(),
            is,
        })
        .collect()
}

fn mix(from: SceneColor, to: SceneColor, share: impl Into<SceneExpr>) -> SceneColor {
    SceneColor::Mix(from.into(), to.into(), share.into())
}

fn fade(color: SceneColor, share: impl Into<SceneExpr>) -> SceneColor {
    SceneColor::Fade(color.into(), share.into())
}

fn area<const N: usize>(edges: [(SceneOp, SceneExpr); N]) -> SceneArea {
    let mut area = SceneArea::default();
    for (edge, at) in edges {
        match edge {
            Left => area.left = at,
            Top => area.top = at,
            Right => area.right = at,
            Bottom => area.bottom = at,
            _ => unreachable!("not an edge"),
        }
    }
    area
}

fn square(x: &SceneExpr, y: &SceneExpr, reach: &SceneExpr) -> SceneArea {
    SceneArea {
        left: sub(x.clone(), reach.clone()),
        top: sub(y.clone(), reach.clone()),
        right: add([x.clone(), reach.clone()]),
        bottom: add([y.clone(), reach.clone()]),
    }
}

fn fill(area: SceneArea, color: SceneColor) -> SceneDraw {
    SceneDraw::Fill { area, color }
}

fn halo(area: SceneArea, color: SceneColor, strength: impl Into<SceneExpr>) -> SceneDraw {
    SceneDraw::Halo {
        area,
        color,
        strength: strength.into(),
    }
}

fn less(left: impl Into<SceneExpr>, right: impl Into<SceneExpr>) -> SceneCondition {
    SceneCondition::Less(left.into(), right.into())
}

fn at_most(left: impl Into<SceneExpr>, right: impl Into<SceneExpr>) -> SceneCondition {
    SceneCondition::AtMost(left.into(), right.into())
}

fn step<const W: usize, const D: usize>(
    when: [SceneCondition; W],
    draw: [SceneDraw; D],
) -> SceneStep {
    SceneStep {
        when: when.into(),
        repeat: None,
        draw: draw.into(),
    }
}

trait Repeated {
    fn times(self, count: impl Into<SceneExpr>) -> Self;
}

impl Repeated for SceneStep {
    fn times(mut self, count: impl Into<SceneExpr>) -> Self {
        self.repeat = Some(SceneRepeat {
            count: count.into(),
            around: None,
        });
        self
    }
}

fn timeline(values: Vec<SceneValue>, steps: Vec<SceneStep>) -> SceneTimeline {
    SceneTimeline {
        reversed: false,
        values,
        steps,
    }
}

fn boot_readout() -> SceneTimeline {
    use ReadoutToken::{
        Cursor, Identity, Leader, Ok, Product, Prompt, ScreenCount, Screens, SystemsOnline,
        WindowCount, Windows,
    };
    let foot = area([(Top, sub(val("edge"), 2.0)), (Bottom, val("edge"))]);
    let typed_from = add([0.02.into(), mul([Index.into(), 0.07.into()])]);
    timeline(
        values([
            (
                "edge",
                add([
                    Top.into(),
                    round(mul([Height.into(), less_smooth(0.3, 1.0)])),
                ]),
            ),
            ("fading", sub(1.0, phase(0.85, 1.0, Linear))),
        ]),
        vec![
            step(
                [less(Top, val("edge"))],
                [
                    SceneDraw::Curtain {
                        area: area([(Bottom, val("edge"))]),
                    },
                    halo(foot.clone(), SceneColor::Focus, val("fading")),
                    fill(
                        foot,
                        fade(mix(SceneColor::Focus, SceneColor::Text, 0.5), val("fading")),
                    ),
                ],
            ),
            step(
                [],
                [SceneDraw::Readout {
                    lines: vec![
                        vec![Prompt, Product],
                        vec![Prompt, Identity, Leader, Ok],
                        vec![Prompt, Screens, Leader, ScreenCount],
                        vec![Prompt, Windows, Leader, WindowCount],
                        vec![Prompt, SystemsOnline, Cursor],
                    ],
                    left: add([Left.into(), whole(Width, 12.0)]),
                    top: add([
                        Top.into(),
                        whole(Height, 4.0),
                        whole(
                            mul([Index.into(), SceneOp::LineHeight.into(), 3.0.into()]),
                            2.0,
                        ),
                    ]),
                    shown: SceneOp::Phase {
                        of: Progress.into(),
                        from: typed_from.clone(),
                        to: add([typed_from, 0.08.into()]),
                        ease: Linear,
                    }
                    .into(),
                    above: val("edge"),
                    color: SceneColor::Focus,
                }],
            ),
        ],
    )
}

fn picture_tube(warming: bool) -> SceneTimeline {
    let core = || mix(SceneColor::Focus, SceneColor::Text, 0.5);
    let line = area([
        (Left, sub(val("centre"), val("drawn"))),
        (Top, sub(val("middle"), 1.0)),
        (Right, add([val("centre"), val("drawn")])),
        (Bottom, add([val("middle"), 1.0.into()])),
    ]);
    let point = square(&val("centre"), &val("middle"), &2.0.into());
    let cover = if warming {
        1.0.into()
    } else {
        by_fade_back(1.0.into(), less_smooth(0.8, 1.0))
    };
    SceneTimeline {
        reversed: warming,
        ..timeline(
            values([
                ("centre", add([Left.into(), whole(Width, 2.0)])),
                ("middle", add([Top.into(), whole(Height, 2.0)])),
                ("squeeze", phase(0.0, 0.5, Smooth)),
                (
                    "open",
                    max(
                        round(mul([div(Height, 2.0), sub(1.0, val("squeeze"))])),
                        1.0,
                    ),
                ),
                (
                    "drawn",
                    max(
                        round(mul([div(Width, 2.0), sub(1.0, phase(0.5, 0.8, EaseIn))])),
                        2.0,
                    ),
                ),
                ("fading", sub(1.0, phase(0.8, 1.0, Linear))),
            ]),
            vec![
                step(
                    [less(Progress, 0.5)],
                    [
                        fill(
                            area([(Bottom, sub(val("middle"), val("open")))]),
                            SceneColor::Curtain,
                        ),
                        fill(
                            area([(Top, add([val("middle"), val("open")]))]),
                            SceneColor::Curtain,
                        ),
                        fill(
                            area([
                                (Top, sub(val("middle"), val("open"))),
                                (Bottom, add([val("middle"), val("open")])),
                            ]),
                            fade(SceneColor::Focus, mul([0.65.into(), val("squeeze")])),
                        ),
                    ],
                ),
                step(
                    [at_most(0.5, Progress)],
                    [fill(area([]), fade(SceneColor::Curtain, cover))],
                ),
                step(
                    [at_most(0.5, Progress), less(Progress, 0.8)],
                    [
                        halo(line.clone(), SceneColor::Focus, 1.0),
                        fill(line, core()),
                    ],
                ),
                step(
                    [at_most(0.8, Progress)],
                    [
                        halo(point.clone(), SceneColor::Focus, val("fading")),
                        fill(point, fade(core(), val("fading"))),
                    ],
                ),
            ],
        )
    }
}

fn page<const W: usize>(
    when: [SceneCondition; W],
    sheet: SceneArea,
    height: SceneExpr,
    face: SceneColor,
    rule: SceneColor,
) -> [SceneStep; 2] {
    let below = add([
        sheet.top.clone(),
        mul([32.0.into(), add([Index.into(), 1.0.into()])]),
    ]);
    let line = SceneArea {
        top: below.clone(),
        bottom: add([below, 1.0.into()]),
        ..sheet.clone()
    };
    [
        step(when.clone(), [fill(sheet, face)]),
        step(when, [fill(line, rule)]).times(whole(sub(height, 1.0), 32.0)),
    ]
}

fn book_open() -> SceneTimeline {
    let showing = || less(0.0, val("reach"));
    let leaf = |reach: &str| {
        area([
            (Left, sub(val("spine"), val(reach))),
            (Right, add([val("spine"), val(reach)])),
        ])
    };
    let cast = add([
        val("reach"),
        whole(mul([val("shadow"), sub(3.0, Index)]), 3.0),
    ]);
    let [sheet, rules] = page(
        [showing()],
        leaf("reach"),
        Height.into(),
        mix(
            SceneColor::Curtain,
            SceneColor::Text,
            mul([0.2.into(), sin(val("turn"))]),
        ),
        SceneColor::CurtainRule,
    );
    timeline(
        values([
            ("spine", add([Left.into(), whole(Width, 2.0)])),
            ("turn", mul([phase(0.0, 1.0, Smooth), FRAC_PI_2.into()])),
            ("reach", round(mul([div(Width, 2.0), cos(val("turn"))]))),
            ("shadow", round(mul([24.0.into(), sin(val("turn"))]))),
        ]),
        vec![
            step(
                [showing()],
                [fill(
                    area([
                        (Left, sub(val("spine"), cast.clone())),
                        (Right, add([val("spine"), cast])),
                    ]),
                    fade(
                        SceneColor::Text,
                        pick([0.05.into(), 0.08.into(), 0.12.into()], Index),
                    ),
                )],
            )
            .times(3.0),
            sheet,
            rules,
            step(
                [showing()],
                [fill(
                    area([
                        (Left, sub(val("spine"), 1.0)),
                        (Right, add([val("spine"), 1.0.into()])),
                    ]),
                    fade(SceneColor::Text, mul([0.5.into(), sub(1.0, Progress)])),
                )],
            ),
        ],
    )
}

fn book_close() -> SceneTimeline {
    let shown = |color| fade(color, val("shown"));
    let between = |left: SceneExpr, right: SceneExpr| SceneArea {
        left,
        right,
        top: val("head"),
        bottom: val("foot"),
    };
    let shade = || mul([0.25.into(), sin(val("turn"))]);
    let cover = || mix(SceneColor::Focus, SceneColor::Text, shade());
    let back = add([val("spine"), val("slide")]);
    let [sheet, rules] = page(
        [less(val("turn"), PI)],
        between(val("edge"), val("spine")),
        val("height"),
        shown(SceneColor::Panel),
        shown(SceneColor::CurtainRule),
    );
    timeline(
        values([
            ("settle", phase(0.7, 1.0, Smooth)),
            ("shown", by_fade_back(1.0.into(), sub(1.0, val("settle")))),
            (
                "width",
                max(
                    min(
                        whole(mul([Width.into(), 7.0.into()]), 10.0),
                        whole(mul([Height.into(), 11.0.into()]), 10.0),
                    ),
                    2.0,
                ),
            ),
            (
                "height",
                min(whole(mul([val("width"), 65.0.into()]), 100.0), Height),
            ),
            ("half", whole(val("width"), 2.0)),
            ("spine", add([Left.into(), whole(Width, 2.0)])),
            ("edge", sub(val("spine"), val("half"))),
            (
                "head",
                add([Top.into(), whole(sub(Height, val("height")), 2.0)]),
            ),
            ("foot", add([val("head"), val("height")])),
            ("turn", mul([phase(0.0, 0.7, Smooth), PI.into()])),
            (
                "slide",
                round(mul([whole(val("half"), 2.0), val("settle")])),
            ),
            (
                "reach",
                round(mul([val("half"), SceneOp::Abs(cos(val("turn"))).into()])),
            ),
        ]),
        vec![
            step([], [fill(area([]), shown(SceneColor::Curtain))]),
            sheet,
            rules,
            step(
                [less(val("turn"), PI)],
                [fill(
                    between(val("spine"), add([val("edge"), val("width")])),
                    shown(mix(SceneColor::Panel, SceneColor::Text, 0.08)),
                )],
            ),
            step(
                [at_most(val("turn"), FRAC_PI_2)],
                [fill(
                    between(val("spine"), add([val("spine"), val("reach")])),
                    shown(mix(SceneColor::Panel, SceneColor::Text, shade())),
                )],
            ),
            step(
                [less(FRAC_PI_2, val("turn"))],
                [
                    fill(
                        between(sub(back.clone(), val("reach")), back.clone()),
                        shown(cover()),
                    ),
                    fill(
                        between(sub(back.clone(), 3.0), back),
                        shown(mix(cover(), SceneColor::Text, 0.4)),
                    ),
                ],
            ),
            step(
                [at_most(FadeBack, 0.0), less(0.0, val("settle"))],
                [fill(area([]), fade(SceneColor::Curtain, val("settle")))],
            ),
        ],
    )
}

fn curtains_open() -> SceneTimeline {
    let shown = |color| fade(color, val("shown"));
    let wood = || shown(mix(SceneColor::Panel, SceneColor::Text, 0.8));
    let drape = |from: SceneExpr| {
        let fold =
            |by: SceneExpr| add([from.clone(), whole(mul([val("reach"), by]), SceneOp::Count)]);
        [
            step(
                [less(0.0, val("reach"))],
                [fill(
                    area([
                        (Left, fold(Index.into())),
                        (Right, fold(add([Index.into(), 1.0.into()]))),
                    ]),
                    shown(mix(
                        SceneColor::PanelEdge,
                        SceneColor::Text,
                        pick([0.0.into(), 0.1.into(), 0.22.into(), 0.08.into()], Index),
                    )),
                )],
            )
            .times(mul([val("pleats"), 4.0.into()])),
            step(
                [],
                [fill(
                    area([
                        (Left, from.clone()),
                        (Top, sub(Bottom, 10.0)),
                        (Right, add([from, val("reach")])),
                    ]),
                    shown(mix(SceneColor::PanelEdge, SceneColor::Text, 0.35)),
                )],
            ),
        ]
    };
    let [left, left_hem] = drape(Left.into());
    let [right, right_hem] = drape(sub(Right, val("reach")));
    let scallop = add([Left.into(), mul([Index.into(), val("scallop"), 2.0.into()])]);
    let lip = add([Top.into(), val("valance")]);
    timeline(
        values([
            ("shown", less_smooth(0.8, 1.0)),
            ("half", whole(Width, 2.0)),
            (
                "reach",
                max(
                    round(mul([
                        val("half"),
                        sub(1.0, mul([0.86.into(), phase(0.0, 0.85, EaseOutBack)])),
                    ])),
                    0.0,
                ),
            ),
            ("pleats", max(whole(val("half"), 56.0), 3.0)),
            ("valance", whole(Height, 14.0)),
            ("scallop", max(whole(val("valance"), 3.0), 4.0)),
        ]),
        vec![
            left,
            left_hem,
            right,
            right_hem,
            step([], [fill(area([(Bottom, lip.clone())]), wood())]),
            step(
                [],
                [fill(
                    SceneArea {
                        left: scallop.clone(),
                        top: lip.clone(),
                        right: min(add([scallop, mul([val("scallop"), 2.0.into()])]), Right),
                        bottom: add([
                            lip,
                            pick([val("scallop"), whole(val("scallop"), 2.0)], Index),
                        ]),
                    },
                    wood(),
                )],
            )
            .times(SceneOp::Ceil(div(Width, mul([val("scallop"), 2.0.into()])))),
        ],
    )
}

fn lights(warmth: SceneExpr, dark: SceneExpr) -> SceneTimeline {
    let band = |by: SceneExpr| add([Top.into(), whole(mul([Height.into(), by]), SceneOp::Count)]);
    let fall = || sub(1.0, div(Index, SceneOp::Count));
    timeline(
        values([("warmth", warmth)]),
        vec![
            step([], [fill(area([]), fade(SceneColor::Dark, dark))]),
            step(
                [less(0.0, val("warmth"))],
                [fill(
                    area([
                        (Top, band(Index.into())),
                        (Bottom, band(add([Index.into(), 1.0.into()]))),
                    ]),
                    fade(SceneColor::Warm, mul([val("warmth"), fall(), fall()])),
                )],
            )
            .times(24.0),
        ],
    )
}

fn ring(extent: &str, half: &str, shown: &str, turn: SceneExpr) -> SceneStep {
    let (x, y) = (SceneOp::X.into(), SceneOp::Y.into());
    let pane = |reach: &SceneExpr| square(&x, &y, reach);
    let strength = |share: f32| mul([share.into(), val(shown)]);
    let jewel = || SceneColor::Pick {
        of: vec![
            SceneColor::Focus,
            SceneColor::RemoteControl,
            SceneColor::Active,
            SceneColor::Error,
            SceneColor::Warning,
        ],
        by: Index.into(),
    };
    SceneStep {
        when: vec![less(0.0, val(shown)), less(2.0, val(extent))],
        repeat: Some(SceneRepeat {
            count: 12.0.into(),
            around: Some(SceneCircle {
                x: val("x"),
                y: val("y"),
                radius: val(extent),
                turn,
            }),
        }),
        draw: vec![
            halo(pane(&val(half)), jewel(), strength(0.55)),
            fill(
                pane(&add([val(half), 2.0.into()])),
                fade(SceneColor::Dark, strength(0.85)),
            ),
            fill(pane(&val(half)), fade(jewel(), strength(0.72))),
            fill(
                pane(&max(whole(val(half), 2.0), 2.0)),
                fade(mix(jewel(), SceneColor::Text, 0.45), strength(0.78)),
            ),
        ],
    }
}

fn pane_size(extent: &str, scale: f32) -> SceneExpr {
    max(round(mul([val(extent), 0.17.into(), scale.into()])), 4.0)
}

fn rose_bloom() -> SceneTimeline {
    let mullion = |from: f32, to: f32, color: SceneColor, share: f32| {
        let at = |inset: f32| {
            add([
                pick(
                    [
                        sub(sub(val("x"), val("split")), 4.0),
                        add([val("x"), val("split")]),
                    ],
                    Index,
                ),
                inset.into(),
            ])
        };
        fill(
            area([(Left, at(from)), (Right, at(to))]),
            fade(color, mul([share.into(), val("shown")])),
        )
    };
    let boss = square(&val("x"), &val("y"), &val("boss"));
    timeline(
        values([
            ("open", phase(0.0, 0.78, EaseOutBack)),
            ("veil", less_smooth(0.25, 0.92)),
            ("shown", less_smooth(0.72, 1.0)),
            ("inner_shown", mul([val("shown"), 0.9.into()])),
            ("x", add([Left.into(), whole(Width, 2.0)])),
            ("y", add([Top.into(), whole(Height, 2.0)])),
            ("most", max(mul([min(Width, Height), 0.48.into()]), 24.0)),
            (
                "split",
                round(mul([mul([Width.into(), 0.52.into()]), val("open")])),
            ),
            (
                "outer",
                mul([
                    val("most"),
                    add([0.28.into(), mul([0.82.into(), val("open")])]),
                ]),
            ),
            ("outer_half", pane_size("outer", 1.0)),
            ("inner", mul([val("outer"), 0.48.into()])),
            ("inner_half", pane_size("inner", 0.75)),
            ("spin", mul([Progress.into(), FRAC_PI_6.into()])),
            (
                "boss",
                max(
                    round(mul([
                        mul([val("most"), 0.1.into()]),
                        sub(1.0, mul([0.35.into(), Progress.into()])),
                    ])),
                    4.0,
                ),
            ),
        ]),
        vec![
            step(
                [less(0.0, val("veil"))],
                [fill(
                    area([]),
                    fade(SceneColor::Curtain, mul([0.82.into(), val("veil")])),
                )],
            ),
            step(
                [],
                [
                    mullion(0.0, 4.0, SceneColor::Dark, 0.75),
                    mullion(1.0, 3.0, SceneColor::Warning, 0.52),
                ],
            )
            .times(2.0),
            ring("outer", "outer_half", "shown", val("spin")),
            ring(
                "inner",
                "inner_half",
                "inner_shown",
                add([sub(0.0, val("spin")), FRAC_PI_6.into()]),
            ),
            step(
                [],
                [
                    halo(
                        boss.clone(),
                        SceneColor::Warning,
                        mul([0.9.into(), val("shown")]),
                    ),
                    fill(
                        boss,
                        fade(
                            mix(SceneColor::Warning, SceneColor::Text, 0.35),
                            mul([0.88.into(), val("shown")]),
                        ),
                    ),
                ],
            ),
        ],
    )
}

fn rose_vespers() -> SceneTimeline {
    let boss = square(&val("x"), &val("y"), &val("boss"));
    let gold = |share: f32| mul([share.into(), val("panes")]);
    let bar = || fade(SceneColor::Warning, gold(0.28));
    let drawn_in =
        |from: f32, by: f32| mul([val("most"), sub(from, mul([by.into(), val("gather")]))]);
    timeline(
        values([
            ("gather", phase(0.0, 0.72, Smooth)),
            ("settle", phase(0.68, 1.0, Smooth)),
            (
                "panes",
                mul([
                    by_fade_back(1.0.into(), sub(1.0, val("settle"))),
                    sub(1.0, mul([0.65.into(), val("settle")])),
                ]),
            ),
            ("x", add([Left.into(), whole(Width, 2.0)])),
            ("y", add([Top.into(), whole(Height, 2.0)])),
            ("most", max(mul([min(Width, Height), 0.5.into()]), 24.0)),
            ("outer", drawn_in(1.18, 0.72)),
            ("outer_half", pane_size("outer", 1.0)),
            ("inner", drawn_in(0.7, 0.46)),
            ("inner_half", pane_size("inner", 0.72)),
            ("spin", mul([sub(1.0, val("gather")), FRAC_PI_4.into()])),
            (
                "boss",
                max(
                    round(mul([
                        mul([val("most"), 0.08.into()]),
                        add([0.5.into(), mul([0.5.into(), val("gather")])]),
                    ])),
                    4.0,
                ),
            ),
        ]),
        vec![
            step(
                [],
                [fill(
                    area([]),
                    fade(
                        SceneColor::Curtain,
                        by_fade_back(
                            add([0.35.into(), mul([0.65.into(), val("settle")])]),
                            mul([0.45.into(), sin(mul([PI.into(), Progress.into()]))]),
                        ),
                    ),
                )],
            ),
            ring("outer", "outer_half", "panes", val("spin")),
            ring("inner", "inner_half", "panes", sub(0.0, val("spin"))),
            step(
                [],
                [
                    fill(
                        area([
                            (Left, sub(val("x"), 2.0)),
                            (Right, add([val("x"), 2.0.into()])),
                        ]),
                        bar(),
                    ),
                    fill(
                        area([
                            (Top, sub(val("y"), 2.0)),
                            (Bottom, add([val("y"), 2.0.into()])),
                        ]),
                        bar(),
                    ),
                    halo(boss.clone(), SceneColor::Warning, gold(0.85)),
                    fill(boss, fade(SceneColor::Warning, gold(0.85))),
                ],
            ),
        ],
    )
}
