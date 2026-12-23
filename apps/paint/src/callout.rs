//! The callout tool's mark: a number in a circle, and the arrow it points with when it was dragged
//! on to something.

use crate::app::lettering;
use crate::geom::Rect;
use crate::image::{self, path_bounds, Coverage, Image};
use crate::messages::Notice;
use crate::text::Text;
use crate::tool::{arrow_head, centre, lengths_along, stretch_along, Settings};
use seeddesk_ui::appearance::contrast_ratio;

/// How wide the line round the whole mark is, in picture pixels.
const RIM: f64 = 1.0;
/// The number's letter size and the widest it may come out, as shares of the circle's width.
const NUMBER_SIZE: f64 = 0.62;
const NUMBER_ROOM: f64 = 0.66;
/// The arrow's line as a share of the circle's width, and the thinnest it is.
const LINE_SHARE: f64 = 0.12;
const LEAST_LINE: f64 = 3.0;

const BLACK: u32 = 0xff00_0000; // theme-ratchet: content

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Callout {
    /// The picture pixel its circle stands round.
    pub at: (i32, i32),
    /// Where it points, and nothing while that is inside the circle.
    pub to: Option<(i32, i32)>,
    pub number: u32,
}

impl Callout {
    /// Point at `to`, or at nothing when the circle `across` wide covers it.
    pub fn point(&mut self, to: (i32, i32), across: i32) {
        let away = f64::from(to.0 - self.at.0).hypot(f64::from(to.1 - self.at.1));
        self.to = (away > f64::from(across) / 2.0 + RIM).then_some(to);
    }

    /// Draws it onto `image` and answers where it may have changed that; on allocation failure the
    /// image stays as it was.
    pub fn draw(&self, image: &mut Image, text: &Text, settings: Settings) -> Result<Rect, Notice> {
        let across = f64::from(settings.callout_size.max(1));
        let (reach, middle) = (across / 2.0, centre(self.at));
        let arrow = self.to.and_then(|to| Arrow::new(middle, centre(to), reach));
        let mut bounds = path_bounds(&[middle], reach + RIM);
        if let Some(arrow) = &arrow {
            bounds = bounds
                .union(path_bounds(&arrow.line, arrow.width / 2.0 + RIM))
                .union(path_bounds(&arrow.head, RIM));
        }
        let bounds = bounds.intersect(image.bounds());

        let mut rim = Coverage::over(bounds)?;
        let mut body = Coverage::over(bounds)?;
        rim.lay(&[middle], reach + RIM)?;
        body.lay(&[middle], reach)?;
        if let Some(arrow) = &arrow {
            let [tip, left, right] = arrow.head;
            rim.lay(&arrow.line, arrow.width / 2.0 + RIM)?;
            rim.lay(&[tip, left, right, tip], RIM)?;
            body.lay(&arrow.line, arrow.width / 2.0)?;
            body.lay_convex(&arrow.head, 0.0)?;
        }
        let mut number = Coverage::over(path_bounds(&[middle], reach).intersect(image.bounds()))?;
        self.lay_number(&mut number, text, middle, across)?;

        let colour = settings.colour | BLACK;
        let ink = readable_on(colour);
        image.cover_layers(
            &[
                (&rim, image::blend(colour, ink, 0.5)),
                (&body, colour),
                (&number, ink),
            ],
            (settings.ink() >> 24) as u8,
        )
    }

    /// The number, bold, its own ink centred on `middle` rather than its line.
    fn lay_number(
        &self,
        mask: &mut Coverage,
        text: &Text,
        middle: (f64, f64),
        across: f64,
    ) -> Result<(), Notice> {
        let number = self.number.to_string();
        let mut size = across * NUMBER_SIZE;
        let wide = f64::from(text.content_width(&number, size as f32));
        size *= (across * NUMBER_ROOM / wide.max(1.0)).min(1.0);
        let mut ink = Vec::new();
        lettering::lay_bold(text, (0, 0), &number, size as f32, |x, y, covered| {
            ink.push((x, y, covered));
        });
        let span = |along: fn(&(i32, i32, u8)) -> i32| {
            let least = ink.iter().map(along).min().unwrap_or(0);
            let most = ink.iter().map(along).max().unwrap_or(0);
            f64::from(least + most + 1) / 2.0
        };
        let (across, down) = (
            (middle.0 - span(|at| at.0)).round() as i32,
            (middle.1 - span(|at| at.1)).round() as i32,
        );
        for (x, y, covered) in ink {
            mask.cover(x + across, y + down, covered)?;
        }
        Ok(())
    }
}

/// The line and the head a callout points with, from its circle's border on.
struct Arrow {
    line: Vec<(f64, f64)>,
    head: [(f64, f64); 3],
    width: f64,
}

impl Arrow {
    fn new(middle: (f64, f64), tip: (f64, f64), reach: f64) -> Option<Self> {
        let (across, down) = (tip.0 - middle.0, tip.1 - middle.1);
        let away = across.hypot(down);
        if away <= reach {
            return None;
        }
        // It begins a pixel inside the circle, which leaves no gap between their soft edges.
        let share = (reach - 1.0).max(0.0) / away;
        let path = [
            (
                across.mul_add(share, middle.0),
                down.mul_add(share, middle.1),
            ),
            tip,
        ];
        let width = (reach * 2.0 * LINE_SHARE).max(LEAST_LINE);
        let (head, short) = arrow_head(&path, width)?;
        let (along, total) = lengths_along(&path);
        let mut line = Vec::new();
        stretch_along(&path, &along, 0.0, total - short, &mut line);
        Some(Self { line, head, width })
    }
}

/// Black or white, whichever the eye tells better from `colour`.
fn readable_on(colour: u32) -> u32 {
    let parts = |colour: u32| {
        let [_, red, green, blue] = colour.to_be_bytes();
        [red, green, blue]
    };
    let against = |ink: u32| contrast_ratio(parts(ink), parts(colour));
    if against(BLACK) >= against(image::WHITE) {
        BLACK
    } else {
        image::WHITE
    }
}
