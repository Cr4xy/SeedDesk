//! Pictures keep clear of the unit-square edge including stroke width so buttons do not clip them;
//! small marks use heavier strokes (MARK) than general icons (LINE) to stay legible at 20px.
//! Chevrons denote interactive controls (fold/step), whereas filled triangles are passive
//! indicators (sort direction, dropdown, submenu).

use std::f64::consts::FRAC_PI_2;

use super::sketch::{Picture, Sketch};
mod commands;
pub use commands::CommandIcon;

const LINE: f64 = 0.10;

/// How wide a small mark's strokes are: heavier than a picture's lines,
/// because a mark is drawn smaller.
const MARK: f64 = 0.144;

/// How wide a grip's rails are: a little lighter than a mark's strokes, or
/// three of them run together.
const GRIP: f64 = 0.116;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Common {
    Command(CommandIcon),
    New,
    Open,
    Save,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Delete,
    Plus,
    Minus,
    Close,
    Grip,
    Search,
    ChevronUp,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    TriangleUp,
    TriangleDown,
    TriangleLeft,
    TriangleRight,
}

impl Common {
    pub const ALL: [Self; 65] = [
        Self::Command(CommandIcon::Print),
        Self::Command(CommandIcon::Help),
        Self::Command(CommandIcon::Refresh),
        Self::Command(CommandIcon::Settings),
        Self::Command(CommandIcon::Play),
        Self::Command(CommandIcon::Pause),
        Self::Command(CommandIcon::Stop),
        Self::Command(CommandIcon::Select),
        Self::Command(CommandIcon::Brush),
        Self::Command(CommandIcon::Fill),
        Self::Command(CommandIcon::Text),
        Self::Command(CommandIcon::Line),
        Self::Command(CommandIcon::Rectangle),
        Self::Command(CommandIcon::Ellipse),
        Self::Command(CommandIcon::Crop),
        Self::Command(CommandIcon::Resize),
        Self::Command(CommandIcon::FlipAcross),
        Self::Command(CommandIcon::FlipDown),
        Self::Command(CommandIcon::Rotate),
        Self::Command(CommandIcon::Grid),
        Self::Command(CommandIcon::Move),
        Self::Command(CommandIcon::Flag),
        Self::Command(CommandIcon::Link),
        Self::Command(CommandIcon::Clock),
        Self::Command(CommandIcon::ZoomIn),
        Self::Command(CommandIcon::ZoomOut),
        Self::Command(CommandIcon::List),
        Self::Command(CommandIcon::Previews),
        Self::Command(CommandIcon::Hidden),
        Self::Command(CommandIcon::Archive),
        Self::Command(CommandIcon::NewFolder),
        Self::Command(CommandIcon::Check),
        Self::Command(CommandIcon::Eraser),
        Self::Command(CommandIcon::Picker),
        Self::Command(CommandIcon::Polygon),
        Self::Command(CommandIcon::Curve),
        Self::Command(CommandIcon::Gradient),
        Self::Command(CommandIcon::Glow),
        Self::Command(CommandIcon::Spray),
        Self::Command(CommandIcon::Star(4)),
        Self::Command(CommandIcon::Star(5)),
        Self::Command(CommandIcon::Star(6)),
        Self::Command(CommandIcon::Star(8)),
        Self::New,
        Self::Open,
        Self::Save,
        Self::Undo,
        Self::Redo,
        Self::Cut,
        Self::Copy,
        Self::Paste,
        Self::Delete,
        Self::Plus,
        Self::Minus,
        Self::Close,
        Self::Grip,
        Self::Search,
        Self::ChevronUp,
        Self::ChevronDown,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::TriangleUp,
        Self::TriangleDown,
        Self::TriangleLeft,
        Self::TriangleRight,
    ];
}

impl Picture for Common {
    fn sketch(&self, sketch: &mut Sketch) {
        match self {
            Self::Command(icon) => icon.sketch(sketch),
            Self::New => {
                sketch.stroke(
                    &[
                        (0.30, 0.11),
                        (0.60, 0.11),
                        (0.74, 0.29),
                        (0.74, 0.89),
                        (0.30, 0.89),
                        (0.30, 0.11),
                    ],
                    LINE,
                );
                sketch.stroke(&[(0.60, 0.11), (0.60, 0.29), (0.74, 0.29)], LINE * 0.9);
            }
            Self::Open => {
                sketch.stroke(
                    &[
                        (0.80, 0.46),
                        (0.80, 0.34),
                        (0.46, 0.34),
                        (0.38, 0.22),
                        (0.12, 0.22),
                        (0.12, 0.78),
                    ],
                    LINE,
                );
                sketch.stroke(
                    &[
                        (0.12, 0.78),
                        (0.26, 0.46),
                        (0.88, 0.46),
                        (0.74, 0.78),
                        (0.12, 0.78),
                    ],
                    LINE,
                );
            }
            Self::Save => {
                sketch.stroke(
                    &[
                        (0.16, 0.16),
                        (0.72, 0.16),
                        (0.84, 0.28),
                        (0.84, 0.84),
                        (0.16, 0.84),
                        (0.16, 0.16),
                    ],
                    LINE,
                );
                sketch.block((0.34, 0.16), (0.66, 0.38), 0.0);
                sketch.stroke(
                    &[(0.30, 0.84), (0.30, 0.56), (0.70, 0.56), (0.70, 0.84)],
                    LINE,
                );
            }
            Self::Undo => turning_arrow(sketch, false),
            Self::Redo => turning_arrow(sketch, true),
            Self::Cut => {
                sketch.stroke(&[(0.28, 0.14), (0.64, 0.62)], LINE);
                sketch.stroke(&[(0.72, 0.14), (0.36, 0.62)], LINE);
                sketch.ring((0.28, 0.76), 0.13, LINE);
                sketch.ring((0.72, 0.76), 0.13, LINE);
            }
            // The sheet behind stops short of the one in front, with a gap
            // round it, so the front one reads as lying on it rather than as
            // two outlines crossing.
            Self::Copy => {
                sketch.frame((0.18, 0.14), (0.62, 0.58), LINE);
                sketch.cut(|sketch| {
                    sketch.block((0.30, 0.34), (0.90, 0.94), 0.0);
                });
                sketch.ink();
                sketch.frame((0.38, 0.42), (0.82, 0.86), LINE);
            }
            Self::Paste => {
                sketch.frame((0.24, 0.22), (0.76, 0.88), LINE);
                sketch.block((0.38, 0.12), (0.62, 0.30), 0.0);
            }
            Self::Delete => {
                sketch.stroke(&[(0.14, 0.26), (0.86, 0.26)], LINE);
                sketch.stroke(
                    &[(0.38, 0.26), (0.38, 0.14), (0.62, 0.14), (0.62, 0.26)],
                    LINE,
                );
                sketch.stroke(
                    &[(0.24, 0.26), (0.30, 0.88), (0.70, 0.88), (0.76, 0.26)],
                    LINE,
                );
                sketch.stroke(&[(0.42, 0.40), (0.44, 0.76)], LINE * 0.8);
                sketch.stroke(&[(0.58, 0.40), (0.56, 0.76)], LINE * 0.8);
            }
            Self::Plus => {
                sketch.stroke(&[(0.50, 0.20), (0.50, 0.80)], MARK);
                sketch.stroke(&[(0.20, 0.50), (0.80, 0.50)], MARK);
            }
            Self::Minus => {
                sketch.stroke(&[(0.20, 0.50), (0.80, 0.50)], MARK);
            }
            Self::Close => {
                sketch.stroke(&[(0.26, 0.26), (0.74, 0.74)], MARK);
                sketch.stroke(&[(0.74, 0.26), (0.26, 0.74)], MARK);
            }
            Self::ChevronUp => {
                sketch.stroke(&[(0.26, 0.60), (0.50, 0.36), (0.74, 0.60)], MARK);
            }
            Self::ChevronDown => {
                sketch.stroke(&[(0.26, 0.40), (0.50, 0.64), (0.74, 0.40)], MARK);
            }
            Self::ChevronLeft => {
                sketch.stroke(&[(0.60, 0.26), (0.36, 0.50), (0.60, 0.74)], MARK);
            }
            Self::ChevronRight => {
                sketch.stroke(&[(0.40, 0.26), (0.64, 0.50), (0.40, 0.74)], MARK);
            }
            // Spread to the ends of the square rather than crowded in the
            // middle, so that the gaps between the rails survive a small
            // button on a screen that makes one pixel of one logical pixel.
            Self::Grip => {
                for y in [0.26, 0.50, 0.74] {
                    sketch.stroke(&[(0.22, y), (0.78, y)], GRIP);
                }
            }
            Self::Search => {
                sketch.ring((0.40, 0.40), 0.24, LINE * 1.3);
                sketch.stroke(&[(0.58, 0.58), (0.84, 0.84)], MARK);
            }
            Self::TriangleUp => {
                sketch.fill(&[(0.12, 0.72), (0.88, 0.72), (0.50, 0.28)]);
            }
            Self::TriangleDown => {
                sketch.fill(&[(0.12, 0.28), (0.88, 0.28), (0.50, 0.72)]);
            }
            Self::TriangleLeft => {
                sketch.fill(&[(0.72, 0.12), (0.72, 0.88), (0.28, 0.50)]);
            }
            Self::TriangleRight => {
                sketch.fill(&[(0.28, 0.12), (0.28, 0.88), (0.72, 0.50)]);
            }
        }
    }
}

/// History-step arrow using a straight shaft with a U-loop underneath, mirrored for undo vs redo.
/// A curved arc hides half the arrowhead along the curve and makes undo/redo look like
/// near-identical waves.
fn turning_arrow(sketch: &mut Sketch, forward: bool) {
    const SHAFT: f64 = 0.32;
    const TURN: f64 = 0.56;
    const FOOT: f64 = 0.80;
    const RADIUS: f64 = 0.24; // theme-ratchet: content
    const HEAD: f64 = 0.30;
    let (tip, bend, along) = if forward {
        (0.82, 0.34, 1.0)
    } else {
        (0.18, 0.66, -1.0)
    };
    let foot = bend + along * 0.18;
    // The shaft stops at the back of the head, so its round end does not
    // poke out past the point.
    sketch.stroke(&[(tip - along * HEAD * 0.5, SHAFT), (bend, SHAFT)], LINE);
    let (from, to) = if forward {
        (FRAC_PI_2, FRAC_PI_2 * 3.0)
    } else {
        (-FRAC_PI_2, FRAC_PI_2)
    };
    sketch.arc((bend, TURN), RADIUS, from, to, LINE);
    sketch.stroke(&[(bend, FOOT), (foot, FOOT)], LINE);
    sketch.head((tip, SHAFT), (along, 0.0), HEAD, HEAD * 1.05);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PrinterIcon;

impl Picture for PrinterIcon {
    fn sketch(&self, s: &mut Sketch) {
        s.stroke(
            &[(0.25, 0.40), (0.25, 0.12), (0.75, 0.12), (0.75, 0.40)],
            0.055,
        );
        s.stroke(
            &[
                (0.25, 0.70),
                (0.12, 0.70),
                (0.12, 0.40),
                (0.88, 0.40),
                (0.88, 0.70),
                (0.75, 0.70),
            ],
            0.055,
        );
        s.stroke(
            &[
                (0.25, 0.58),
                (0.75, 0.58),
                (0.75, 0.88),
                (0.25, 0.88),
                (0.25, 0.58),
            ],
            0.055,
        );
    }
}
