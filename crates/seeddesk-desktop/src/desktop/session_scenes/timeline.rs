//! Draws a theme's own [`SceneTimeline`]: evaluated here, by this code alone, from the scene's
//! progress, one screen's edges and the theme's colours.
//!
//! What a timeline may cost is settled here rather than trusted to its author. The broker refuses
//! a desktop with too much on one display, and a refused answer would hold the lock screen still,
//! so each screen has a share of elements, covered pixels and arithmetic well inside that, and a
//! far smaller one for what it draws on the screens beside it. A timeline past any of them stops
//! where it is and the frame goes on without the rest of it.

use super::*;
use seeddesk_ui::appearance::theme::scenes::timeline::{
    ReadoutToken, SceneArea, SceneColor, SceneCondition, SceneDraw, SceneExpr, SceneOp, SceneStep,
    SceneTimeline, MAX_REPEAT,
};

/// Elements one screen may draw in one frame: a quarter of what the broker draws on a display,
/// which leaves the shell the rest.
pub(in crate::desktop) const SCREEN_ELEMENTS: usize = MAX_SCENE_ELEMENTS / 4;
/// Elements all screens together may draw on themselves in one frame, shared evenly.
pub(in crate::desktop) const FRAME_ELEMENTS: usize = MAX_SCENE_ELEMENTS;
/// Elements all screens together may draw on one another in one frame, shared evenly and beside
/// [`FRAME_ELEMENTS`]. However many screens there are, one display never holds more of a scene than
/// [`SCREEN_ELEMENTS`] and these.
pub(in crate::desktop) const FRAME_STRAYS: usize = 1024;
/// Numbers and colours all screens together may work out in one frame.
const FRAME_EVALUATIONS: u32 = 131_072;
/// How many times over one frame may cover a screen. Readouts are thin and counted as elements.
pub(in crate::desktop) const COVERAGE: i64 = 8;
/// Far past any desktop, and small enough that no sum of positions overflows.
const FARTHEST: f32 = 1_000_000.0;

/// What may still be drawn somewhere.
struct Share {
    elements: usize,
    pixels: i64,
}

/// What is left of one screen's share of a frame.
struct Budget {
    own: Share,
    /// For what lands on the other screens.
    strays: Share,
    evaluations: u32,
    /// Something did not fit. Nothing more is drawn, rather than whatever smaller things would.
    spent: bool,
}

/// What an expression may name where it stands.
#[derive(Clone, Copy, Default)]
struct Cell {
    index: f32,
    count: f32,
    x: f32,
    y: f32,
    line_height: f32,
}

struct Evaluator<'a> {
    stage: &'a Stage<'a>,
    progress: f32,
    values: Vec<(&'a str, f32)>,
    budget: Budget,
}

pub(in crate::desktop) fn draw_timeline(
    elements: &mut Vec<SolidSceneElement>,
    stage: &Stage<'_>,
    timeline: &SceneTimeline,
) {
    let screens = stage.screens.max(1);
    let pixels = i64::from(stage.screen.width) * i64::from(stage.screen.height);
    let mut evaluator = Evaluator {
        stage,
        progress: if timeline.reversed {
            1.0 - stage.progress
        } else {
            stage.progress
        },
        values: Vec::with_capacity(timeline.values.len()),
        budget: Budget {
            own: Share {
                elements: SCREEN_ELEMENTS.min(FRAME_ELEMENTS / screens),
                pixels: pixels * COVERAGE,
            },
            strays: Share {
                elements: FRAME_STRAYS / screens,
                pixels: pixels / screens as i64,
            },
            evaluations: FRAME_EVALUATIONS / screens as u32,
            spent: false,
        },
    };
    for value in &timeline.values {
        let number = evaluator.number(&value.is, Cell::default());
        evaluator.values.push((&value.name, number));
    }
    for step in &timeline.steps {
        evaluator.step(elements, step);
        if evaluator.budget.spent {
            return;
        }
    }
}

impl Share {
    fn holds(&self, (elements, pixels): (usize, i64)) -> bool {
        elements <= self.elements && pixels <= self.pixels
    }

    fn take(&mut self, (elements, pixels): (usize, i64)) {
        self.elements -= elements;
        self.pixels -= pixels;
    }
}

impl Evaluator<'_> {
    fn step(&mut self, elements: &mut Vec<SolidSceneElement>, step: &SceneStep) {
        let Some(repeat) = &step.repeat else {
            self.draws(elements, step, Cell::default());
            return;
        };
        // No number comes to none at all.
        let count = self
            .number(&repeat.count, Cell::default())
            .clamp(0.0, MAX_REPEAT as f32)
            .floor();
        let around = repeat.around.as_ref().map(|around| {
            [&around.x, &around.y, &around.radius, &around.turn]
                .map(|number| self.number(number, Cell::default()))
        });
        for index in 0..count as u32 {
            // A repetition costs something even where it draws and compares nothing.
            if self.evaluated().is_none() {
                return;
            }
            let mut cell = Cell {
                index: index as f32,
                count,
                ..Cell::default()
            };
            if let Some([x, y, radius, turn]) = around {
                let angle = cell.index * (std::f32::consts::TAU / count) + turn;
                cell.x = x + (angle.cos() * radius).round();
                cell.y = y + (angle.sin() * radius).round();
            }
            self.draws(elements, step, cell);
            if self.budget.spent {
                return;
            }
        }
    }

    fn draws(&mut self, elements: &mut Vec<SolidSceneElement>, step: &SceneStep, cell: Cell) {
        if !step
            .when
            .iter()
            .all(|condition| self.holds(condition, cell))
        {
            return;
        }
        for draw in &step.draw {
            self.draw(elements, draw, cell);
            if self.budget.spent {
                return;
            }
        }
    }

    fn holds(&mut self, condition: &SceneCondition, cell: Cell) -> bool {
        match condition {
            SceneCondition::Less(left, right) => self.number(left, cell) < self.number(right, cell),
            SceneCondition::AtMost(left, right) => {
                self.number(left, cell) <= self.number(right, cell)
            }
        }
    }

    fn draw(&mut self, elements: &mut Vec<SolidSceneElement>, draw: &SceneDraw, cell: Cell) {
        match draw {
            SceneDraw::Fill { area, color } => {
                if let (Some(area), Some(color)) =
                    (self.area(area, cell), self.visible(color, cell))
                {
                    self.lay(elements, [area], |painter, [area]| {
                        rect(painter, area[0], area[1], area[2], area[3], color);
                    });
                }
            }
            SceneDraw::Halo {
                area,
                color,
                strength,
            } => {
                let (area, color) = (self.area(area, cell), self.visible(color, cell));
                let strength = self.number(strength, cell);
                if let (Some(area), Some(color), true) = (area, color, strength > 0.0) {
                    let reached = HALO.map(|(reach, _)| {
                        [
                            area[0] - reach,
                            area[1] - reach,
                            area[2] + reach,
                            area[3] + reach,
                        ]
                    });
                    self.lay(elements, reached, |painter, _| {
                        let around =
                            Area::new(area[0], area[1], area[2] - area[0], area[3] - area[1]);
                        halo(painter, around, color, strength);
                    });
                }
            }
            SceneDraw::Curtain { area } => {
                if let Some(area) = self.area(area, cell) {
                    self.curtain(elements, area);
                }
            }
            SceneDraw::Readout {
                lines,
                left,
                top,
                shown,
                above,
                color,
            } => {
                let font = self.stage.font;
                for (index, line) in lines.iter().enumerate() {
                    let cell = Cell {
                        index: index as f32,
                        count: lines.len() as f32,
                        line_height: font.line_height as f32,
                        ..Cell::default()
                    };
                    let shown = self.number(shown, cell);
                    if shown.is_nan() || shown <= 0.0 {
                        continue;
                    }
                    let text = typed(&readout_line(line, self.stage.facts), shown);
                    let at = [left, top, above].map(|number| pixel(self.number(number, cell)));
                    let [Some(x), Some(y), Some(above)] = at else {
                        continue;
                    };
                    let Some(color) = self.visible(color, cell) else {
                        continue;
                    };
                    if y + font.line_height <= above {
                        self.words(elements, &text, x, y, color);
                    }
                    if self.budget.spent {
                        return;
                    }
                }
            }
        }
    }

    /// Lays down what `paint` draws, which reaches over `areas`, if all of it still fits.
    fn lay<const PARTS: usize>(
        &mut self,
        elements: &mut Vec<SolidSceneElement>,
        areas: [[i32; 4]; PARTS],
        paint: impl FnOnce(&mut ScenePainter<'_>, [[i32; 4]; PARTS]),
    ) {
        let outputs = self.stage.outputs;
        // This screen's, then the others'.
        let mut laid = [(0, 0); 2];
        for [left, top, right, bottom] in areas {
            for (index, output) in outputs.iter().enumerate() {
                if outputs[..index].contains(output) {
                    continue;
                }
                let width = i64::from(right.min(output.right()) - left.max(output.x));
                let height = i64::from(bottom.min(output.bottom()) - top.max(output.y));
                if width > 0 && height > 0 {
                    let (pieces, pixels) =
                        &mut laid[usize::from(*output != self.stage.grid.output)];
                    *pieces += 1;
                    *pixels += width * height;
                }
            }
        }
        let [own, strays] = laid;
        if own.0 + strays.0 == 0 {
            return;
        }
        if !self.budget.own.holds(own) || !self.budget.strays.holds(strays) {
            self.budget.spent = true;
            return;
        }
        self.budget.own.take(own);
        self.budget.strays.take(strays);
        paint(&mut self.stage.painter(elements), areas);
    }

    /// What a theme's curtain is marked with is only known once it is drawn, so one that does not
    /// fit is taken back. It stays on its own screen, and is drawn straight among the scene's
    /// elements: rounded marks are placed there, and cost thousands of rectangles anywhere else.
    fn curtain(
        &mut self,
        elements: &mut Vec<SolidSceneElement>,
        [left, top, right, bottom]: [i32; 4],
    ) {
        let screen = self.stage.screen;
        let (left, top) = (left.max(screen.x), top.max(screen.y));
        let (right, bottom) = (right.min(screen.right()), bottom.min(screen.bottom()));
        if right <= left || bottom <= top {
            return;
        }
        let area = Area::new(left, top, right - left, bottom - top);
        let pixels = i64::from(area.width) * i64::from(area.height);
        let Stage { grid, .. } = *self.stage;
        let own = &mut self.budget.own;
        let kept = own.holds((1, pixels))
            && paint_if_kept(
                elements,
                |elements| {
                    skin::curtain(
                        &mut ScenePainter::solids(elements, grid).clipped_to(&[grid.output]),
                        &shell_theme(),
                        area,
                        &curtain_look(),
                    );
                },
                |laid| {
                    let held = own.holds((laid, pixels));
                    if held {
                        own.take((laid, pixels));
                    }
                    held
                },
            );
        self.budget.spent |= !kept;
    }

    /// Lays a line down as decoration, which nobody can select: [`push_text`] would record it among
    /// the words the lock screen shows. A line nowhere on its own screen is left out before any of
    /// it is drawn, and the rest is cut at the screen's edges.
    fn words(
        &mut self,
        elements: &mut Vec<SolidSceneElement>,
        text: &str,
        x: i32,
        y: i32,
        color: ThemeColor,
    ) {
        let Stage {
            grid, font, screen, ..
        } = *self.stage;
        if x >= screen.right() || y >= screen.bottom() || y + font.line_height <= screen.y {
            return;
        }
        let line = shell_line(font, text);
        if x as f32 + line.width <= screen.x as f32 {
            return;
        }
        let mut laid = Vec::new();
        lay_text_line(&mut laid, grid, font, &line, x, y, color.premultiplied());
        if self.budget.own.holds((laid.len(), 0)) {
            self.budget.own.take((laid.len(), 0));
            elements.extend(laid);
        } else {
            self.budget.spent = true;
        }
    }

    /// Left, top, right and bottom.
    fn area(&mut self, area: &SceneArea, cell: Cell) -> Option<[i32; 4]> {
        let [left, top, right, bottom] = [&area.left, &area.top, &area.right, &area.bottom]
            .map(|edge| pixel(self.number(edge, cell)));
        Some([left?, top?, right?, bottom?])
    }

    /// A colour something is drawn in. What nobody could see is not drawn, and costs nothing.
    fn visible(&mut self, color: &SceneColor, cell: Cell) -> Option<ThemeColor> {
        self.color(color, cell).filter(|color| color.alpha() > 0)
    }

    fn color(&mut self, color: &SceneColor, cell: Cell) -> Option<ThemeColor> {
        self.evaluated()?;
        let inks = self.stage.inks;
        Some(match color {
            SceneColor::Curtain => inks.curtain,
            SceneColor::CurtainRule => inks.rule,
            SceneColor::Panel => inks.panel,
            SceneColor::PanelEdge => inks.edge,
            SceneColor::Text => inks.text,
            SceneColor::Focus => inks.focus,
            SceneColor::Warm => inks.warm,
            SceneColor::RemoteControl => inks.amethyst,
            SceneColor::Active => inks.emerald,
            SceneColor::Error => inks.ruby,
            SceneColor::Warning => inks.amber,
            SceneColor::Dark => inks.dark(),
            SceneColor::Mix(from, to, share) => {
                let (from, to) = (self.color(from, cell)?, self.color(to, cell)?);
                blend(from, to, self.share(share, cell)?)
            }
            SceneColor::Fade(color, share) => {
                let color = self.color(color, cell)?;
                faded(color, self.share(share, cell)?)
            }
            SceneColor::Pick { of, by } => {
                let at = picked(self.number(by, cell), of.len())?;
                self.color(&of[at], cell)?
            }
        })
    }

    /// [`blend`] takes a share that is no number for a whole one.
    fn share(&mut self, share: &SceneExpr, cell: Cell) -> Option<f32> {
        Some(self.number(share, cell)).filter(|share| !share.is_nan())
    }

    /// Counts one more number or colour, unless there have been too many.
    fn evaluated(&mut self) -> Option<()> {
        let left = self.budget.evaluations.checked_sub(1);
        self.budget.spent |= left.is_none();
        self.budget.evaluations = left?;
        Some(())
    }

    /// No number (and never an endless one) where the arithmetic has no answer, or once too much
    /// was done: whatever is placed or coloured by it is not drawn, nothing is repeated by it, and
    /// no comparison with it holds.
    fn number(&mut self, number: &SceneExpr, cell: Cell) -> f32 {
        if self.evaluated().is_none() {
            return f32::NAN;
        }
        let number = self.answer(number, cell);
        if number.is_finite() {
            number
        } else {
            f32::NAN
        }
    }

    fn answer(&mut self, number: &SceneExpr, cell: Cell) -> f32 {
        let op = match number {
            SceneExpr::Number(number) => return *number,
            SceneExpr::Op(op) => op.as_ref(),
        };
        let screen = self.stage.screen;
        match op {
            SceneOp::Progress => self.progress,
            SceneOp::FadeBack => f32::from(u8::from(self.stage.fade_back)),
            SceneOp::Left => screen.x as f32,
            SceneOp::Top => screen.y as f32,
            SceneOp::Right => screen.right() as f32,
            SceneOp::Bottom => screen.bottom() as f32,
            SceneOp::Width => screen.width as f32,
            SceneOp::Height => screen.height as f32,
            SceneOp::Pi => std::f32::consts::PI,
            SceneOp::Index => cell.index,
            SceneOp::Count => cell.count,
            SceneOp::X => cell.x,
            SceneOp::Y => cell.y,
            SceneOp::LineHeight => cell.line_height,
            SceneOp::Value(name) => self
                .values
                .iter()
                .find(|(known, _)| known == name)
                .map_or(f32::NAN, |(_, number)| *number),
            SceneOp::Add(of) => self.folded(of, cell, |sum, number| sum + number),
            SceneOp::Mul(of) => self.folded(of, cell, |product, number| product * number),
            // `f32::min` and `max` would pass over what is no number.
            SceneOp::Min(of) => self.folded(of, cell, |least, number| {
                if least.is_nan() || least < number {
                    least
                } else {
                    number
                }
            }),
            SceneOp::Max(of) => self.folded(of, cell, |most, number| {
                if most.is_nan() || most > number {
                    most
                } else {
                    number
                }
            }),
            SceneOp::Sub(left, right) => self.number(left, cell) - self.number(right, cell),
            SceneOp::Div(left, right) => self.number(left, cell) / self.number(right, cell),
            SceneOp::Floor(of) => self.number(of, cell).floor(),
            SceneOp::Ceil(of) => self.number(of, cell).ceil(),
            SceneOp::Round(of) => self.number(of, cell).round(),
            SceneOp::Abs(of) => self.number(of, cell).abs(),
            SceneOp::Sin(of) => self.number(of, cell).sin(),
            SceneOp::Cos(of) => self.number(of, cell).cos(),
            SceneOp::Phase { of, from, to, ease } => {
                let of = self.number(of, cell);
                let (from, to) = (self.number(from, cell), self.number(to, cell));
                ease.at(phase(of, from, to))
            }
            SceneOp::Pick { of, by } => match picked(self.number(by, cell), of.len()) {
                Some(at) => self.number(&of[at], cell),
                None => f32::NAN,
            },
        }
    }

    fn folded(&mut self, of: &[SceneExpr], cell: Cell, with: impl Fn(f32, f32) -> f32) -> f32 {
        of.iter()
            .map(|number| self.number(number, cell))
            .reduce(with)
            .unwrap_or(f32::NAN)
    }
}

fn pixel(number: f32) -> Option<i32> {
    (!number.is_nan()).then(|| number.round().clamp(-FARTHEST, FARTHEST) as i32)
}

fn picked(by: f32, of: usize) -> Option<usize> {
    (!by.is_nan() && of > 0).then(|| by.floor().rem_euclid(of as f32) as usize % of)
}

fn readout_line(line: &[ReadoutToken], facts: &SceneFacts) -> String {
    let mut text = String::new();
    for token in line {
        match token {
            ReadoutToken::Prompt => text.push_str("> "),
            ReadoutToken::Leader => text.push_str(" ........ "),
            ReadoutToken::Cursor => text.push('_'),
            ReadoutToken::Product => text.push_str("SEEDDESK"),
            ReadoutToken::Identity => text.push_str(ui_static("IDENTITY")),
            ReadoutToken::Screens => text.push_str(ui_static("SCREENS")),
            ReadoutToken::Windows => text.push_str(ui_static("WINDOWS")),
            ReadoutToken::SystemsOnline => text.push_str(ui_static("SYSTEMS ONLINE")),
            ReadoutToken::Ok => text.push_str("OK"),
            ReadoutToken::ScreenCount => text.push_str(&facts.screens.to_string()),
            ReadoutToken::WindowCount if facts.withheld => text.push_str("OK"),
            ReadoutToken::WindowCount => text.push_str(&facts.windows.to_string()),
        }
    }
    text
}
