//! Shared pictures for commands whose meaning several applications share.
use super::super::{Picture, Sketch};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandIcon {
    Print,
    Check,
    Eraser,
    Picker,
    Polygon,
    Curve,
    Gradient,
    Glow,
    Spray,
    Star(u32),
    Help,
    Refresh,
    Settings,
    Play,
    Pause,
    Stop,
    Select,
    Brush,
    Fill,
    Text,
    Line,
    Rectangle,
    Ellipse,
    Crop,
    Resize,
    FlipAcross,
    FlipDown,
    Rotate,
    Grid,
    Move,
    Flag,
    Link,
    Clock,
    ZoomIn,
    ZoomOut,
    List,
    Previews,
    Hidden,
    Archive,
    NewFolder,
}
impl Picture for CommandIcon {
    fn sketch(&self, s: &mut Sketch) {
        const W: f64 = 0.09;
        match self {
            Self::Print => super::PrinterIcon.sketch(s),
            Self::Check => {
                s.stroke(&[(0.20, 0.51), (0.42, 0.74), (0.80, 0.25)], W * 1.3);
            }
            Self::Eraser => eraser(s),
            Self::Picker => picker(s),
            Self::Polygon => polygon(s),
            Self::Curve => curve(s),
            Self::Gradient => gradient(s),
            Self::Glow => glow(s),
            Self::Spray => spray(s),
            Self::Star(points) => {
                let points = (*points).clamp(3, 64);
                let notch = if points <= 5 { 0.4 } else { 0.55 };
                let unit: Vec<_> = (0..points * 2)
                    .map(|i| {
                        let a = PI * f64::from(i) / f64::from(points) - FRAC_PI_2;
                        let reach = if i % 2 == 0 { 1.0 } else { notch };
                        (reach * a.cos(), reach * a.sin())
                    })
                    .collect();
                let bounds = unit.iter().fold(
                    (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
                    |(l, t, r, b), &(x, y)| (l.min(x), t.min(y), r.max(x), b.max(y)),
                );
                s.fill(
                    &unit
                        .iter()
                        .map(|&(x, y)| {
                            (
                                0.17 + (x - bounds.0) * 0.66 / (bounds.2 - bounds.0),
                                0.17 + (y - bounds.1) * 0.66 / (bounds.3 - bounds.1),
                            )
                        })
                        .collect::<Vec<_>>(),
                );
            }

            Self::Help => {
                s.stroke(
                    &[
                        (0.32, 0.30),
                        (0.38, 0.20),
                        (0.59, 0.20),
                        (0.70, 0.30),
                        (0.65, 0.44),
                        (0.50, 0.54),
                        (0.50, 0.63),
                    ],
                    W,
                );
                s.disc((0.50, 0.79), 0.055);
            }
            Self::Refresh => {
                s.arc((0.50, 0.50), 0.29, -FRAC_PI_2, TAU * 0.82, W);
                s.stroke(&[(0.48, 0.11), (0.68, 0.21), (0.49, 0.31)], W);
            }
            Self::Settings => {
                s.ring((0.5, 0.5), 0.22, W);
                s.ring((0.5, 0.5), 0.075, W * 0.7);
                for i in 0..8 {
                    let a = f64::from(i) * TAU / 8.0;
                    s.stroke(
                        &[
                            (0.5 + a.cos() * 0.24, 0.5 + a.sin() * 0.24),
                            (0.5 + a.cos() * 0.36, 0.5 + a.sin() * 0.36),
                        ],
                        W,
                    );
                }
            }
            Self::Play => {
                s.fill(&[(0.30, 0.22), (0.76, 0.50), (0.30, 0.78)]);
            }
            Self::Pause => {
                s.block((0.28, 0.22), (0.42, 0.78), 0.0);
                s.block((0.58, 0.22), (0.72, 0.78), 0.0);
            }
            Self::Stop => {
                s.block((0.24, 0.24), (0.76, 0.76), 0.02);
            }
            Self::Select => {
                s.stroke(
                    &[
                        (0.25, 0.18),
                        (0.73, 0.52),
                        (0.51, 0.57),
                        (0.62, 0.80),
                        (0.49, 0.86),
                        (0.38, 0.63),
                        (0.25, 0.78),
                        (0.25, 0.18),
                    ],
                    W * 0.8,
                );
            }
            Self::Brush => {
                s.stroke(&[(0.42, 0.55), (0.76, 0.21)], 0.14);
                s.stroke(
                    &[
                        (0.28, 0.60),
                        (0.45, 0.70),
                        (0.39, 0.81),
                        (0.17, 0.82),
                        (0.28, 0.60),
                    ],
                    W,
                );
            }
            Self::Fill => {
                s.stroke(
                    &[
                        (0.19, 0.52),
                        (0.47, 0.24),
                        (0.74, 0.52),
                        (0.46, 0.80),
                        (0.19, 0.52),
                    ],
                    W,
                );
                s.stroke(&[(0.29, 0.19), (0.53, 0.42)], W);
                s.fill(&[(0.76, 0.57), (0.83, 0.70), (0.70, 0.70)]);
            }
            Self::Text => {
                s.stroke(&[(0.21, 0.28), (0.21, 0.18), (0.79, 0.18), (0.79, 0.28)], W);
                s.stroke(&[(0.50, 0.18), (0.50, 0.82)], W);
                s.stroke(&[(0.35, 0.82), (0.65, 0.82)], W);
            }
            Self::Line => {
                s.stroke(&[(0.22, 0.78), (0.78, 0.22)], W);
                s.disc((0.22, 0.78), 0.055);
                s.disc((0.78, 0.22), 0.055);
            }
            Self::Rectangle => {
                s.frame((0.19, 0.27), (0.81, 0.73), W);
            }
            Self::Ellipse => {
                s.ellipse((0.5, 0.5), (0.31, 0.22), W);
            }
            Self::Crop => {
                s.stroke(&[(0.28, 0.14), (0.28, 0.72), (0.86, 0.72)], W);
                s.stroke(&[(0.14, 0.28), (0.72, 0.28), (0.72, 0.86)], W);
            }
            Self::Resize => resize(s),
            Self::FlipAcross => flip_across(s),
            Self::FlipDown => flip_down(s),
            Self::Rotate => {
                s.frame((0.38, 0.39), (0.73, 0.74), W * 0.8);
                s.arc((0.5, 0.5), 0.34, PI * 0.9, PI * 0.95, W);
                s.stroke(&[(0.20, 0.30), (0.20, 0.13), (0.36, 0.16)], W);
            }
            Self::Grid => {
                s.frame((0.19, 0.19), (0.81, 0.81), W * 0.8);
                for p in [0.40, 0.60] {
                    s.stroke(&[(p, 0.19), (p, 0.81)], W * 0.6);
                    s.stroke(&[(0.19, p), (0.81, p)], W * 0.6);
                }
            }
            Self::Move => {
                s.stroke(&[(0.18, 0.5), (0.82, 0.5)], W);
                s.stroke(&[(0.5, 0.18), (0.5, 0.82)], W);
                for i in 0..4 {
                    let a = f64::from(i) * FRAC_PI_2;
                    let c = (0.5 + a.cos() * 0.32, 0.5 + a.sin() * 0.32);
                    let b = (0.5 + a.cos() * 0.20, 0.5 + a.sin() * 0.20);
                    s.stroke(
                        &[
                            (b.0 - a.sin() * 0.09, b.1 + a.cos() * 0.09),
                            c,
                            (b.0 + a.sin() * 0.09, b.1 - a.cos() * 0.09),
                        ],
                        W * 0.75,
                    );
                }
            }
            Self::Flag => {
                s.stroke(&[(0.26, 0.16), (0.26, 0.84)], W);
                s.stroke(
                    &[
                        (0.26, 0.21),
                        (0.72, 0.21),
                        (0.65, 0.37),
                        (0.72, 0.53),
                        (0.26, 0.53),
                    ],
                    W,
                );
            }
            Self::Link => {
                s.stroke(
                    &[
                        (0.22, 0.56),
                        (0.17, 0.67),
                        (0.24, 0.80),
                        (0.37, 0.82),
                        (0.50, 0.69),
                    ],
                    W,
                );
                s.stroke(
                    &[
                        (0.50, 0.31),
                        (0.63, 0.18),
                        (0.76, 0.20),
                        (0.83, 0.33),
                        (0.78, 0.44),
                    ],
                    W,
                );
                s.stroke(&[(0.34, 0.66), (0.66, 0.34)], W);
            }
            Self::Clock => {
                s.ring((0.5, 0.5), 0.32, W);
                s.stroke(&[(0.5, 0.28), (0.5, 0.5), (0.66, 0.59)], W);
            }
            Self::List => {
                for y in [0.30, 0.50, 0.70] {
                    s.disc((0.22, y), 0.055);
                    s.stroke(&[(0.42, y), (0.80, y)], W);
                }
            }
            Self::Previews => {
                for (top, line) in [(0.19, 0.30), (0.59, 0.70)] {
                    s.frame((0.19, top), (0.40, top + 0.22), W * 0.8);
                    s.stroke(&[(0.52, line), (0.81, line)], W);
                }
            }
            Self::Hidden => {
                s.ellipse((0.5, 0.5), (0.33, 0.19), W);
                s.disc((0.5, 0.5), 0.10);
            }
            Self::Archive => {
                s.frame((0.17, 0.21), (0.83, 0.37), W * 0.8);
                s.stroke(
                    &[(0.23, 0.37), (0.23, 0.79), (0.77, 0.79), (0.77, 0.37)],
                    W * 0.8,
                );
                s.stroke(&[(0.42, 0.52), (0.58, 0.52)], W);
            }
            Self::NewFolder => {
                s.stroke(&[(0.56, 0.76), (0.15, 0.76), (0.15, 0.27), (0.38, 0.27)], W);
                s.stroke(&[(0.38, 0.27), (0.45, 0.36), (0.85, 0.36), (0.85, 0.54)], W);
                s.stroke(&[(0.62, 0.75), (0.88, 0.75)], W * 1.2);
                s.stroke(&[(0.75, 0.62), (0.75, 0.88)], W * 1.2);
            }
            Self::ZoomIn | Self::ZoomOut => {
                s.ring((0.43, 0.43), 0.24, W);
                s.stroke(&[(0.61, 0.61), (0.81, 0.81)], W * 1.3);
                s.stroke(&[(0.30, 0.43), (0.56, 0.43)], W * 0.7);
                if *self == Self::ZoomIn {
                    s.stroke(&[(0.43, 0.30), (0.43, 0.56)], W * 0.7);
                }
            }
        }
    }
}

fn resize(sketch: &mut Sketch) {
    sketch.frame((0.10, 0.10), (0.58, 0.58), 0.110);
    sketch.stroke(&[(0.42, 0.42), (0.85, 0.85)], 0.110);
    sketch.stroke(&[(0.85, 0.60), (0.87, 0.87), (0.60, 0.85)], 0.110);
}

/// Dash width for the flip axis: thinner than the flanking triangles so it reads as a mirror axis
/// rather than a third shape.
const MIRROR_DASH: f64 = 0.064;

fn flip_across(sketch: &mut Sketch) {
    sketch.fill(&[(0.40, 0.22), (0.40, 0.78), (0.12, 0.78)]);
    sketch.stroke(
        &[(0.60, 0.24), (0.60, 0.76), (0.86, 0.76), (0.60, 0.24)],
        0.080,
    );
    for (from, to) in [(0.12, 0.24), (0.44, 0.56), (0.76, 0.88)] {
        sketch.stroke(&[(0.50, from), (0.50, to)], MIRROR_DASH);
    }
}

fn flip_down(sketch: &mut Sketch) {
    sketch.fill(&[(0.22, 0.40), (0.78, 0.40), (0.78, 0.12)]);
    sketch.stroke(
        &[(0.24, 0.60), (0.76, 0.60), (0.76, 0.86), (0.24, 0.60)],
        0.080,
    );
    for (from, to) in [(0.12, 0.24), (0.44, 0.56), (0.76, 0.88)] {
        sketch.stroke(&[(from, 0.50), (to, 0.50)], MIRROR_DASH);
    }
}

fn eraser(sketch: &mut Sketch) {
    sketch.stroke(
        &[
            (0.7934, 0.3658),
            (0.5742, 0.1466),
            (0.2066, 0.5142),
            (0.4258, 0.7334),
            (0.7934, 0.3658),
        ],
        0.100,
    );
    sketch.fill(&[
        (0.7934, 0.3658),
        (0.5742, 0.1466),
        (0.4125, 0.3083),
        (0.6317, 0.5275),
    ]);
    sketch.stroke(&[(0.12, 0.87), (0.88, 0.87)], 0.100);
}

fn picker(sketch: &mut Sketch) {
    sketch.stroke(&[(0.800, 0.185), (0.665, 0.320)], 0.184);
    sketch.stroke(&[(0.575, 0.335), (0.685, 0.445)], 0.110);
    sketch.stroke(&[(0.590, 0.410), (0.310, 0.690)], 0.084);
    sketch.fill(&[(0.179, 0.821), (0.361, 0.741), (0.259, 0.639)]);
}

fn polygon(sketch: &mut Sketch) {
    let corners = [
        (0.46, 0.18),
        (0.82, 0.36),
        (0.74, 0.80),
        (0.26, 0.76),
        (0.18, 0.40),
    ];
    sketch.stroke(
        &[
            corners[0], corners[1], corners[2], corners[3], corners[4], corners[0],
        ],
        0.090,
    );
    for corner in corners {
        sketch.disc(corner, 0.075);
    }
}

fn curve(sketch: &mut Sketch) {
    sketch.stroke(
        &[
            (0.500, 0.300),
            (0.560, 0.230),
            (0.640, 0.195),
            (0.730, 0.210),
            (0.795, 0.270),
            (0.815, 0.360),
            (0.790, 0.460),
            (0.720, 0.570),
            (0.620, 0.680),
            (0.500, 0.800),
            (0.380, 0.680),
            (0.280, 0.570),
            (0.210, 0.460),
            (0.185, 0.360),
            (0.205, 0.270),
            (0.270, 0.210),
            (0.360, 0.195),
            (0.440, 0.230),
            (0.500, 0.300),
        ],
        0.110,
    );
}

fn gradient(sketch: &mut Sketch) {
    sketch.frame((0.16, 0.24), (0.84, 0.76), 0.090);
    for (left, right) in [(0.16, 0.40), (0.47, 0.56), (0.62, 0.67), (0.73, 0.755)] {
        sketch.fill(&[(left, 0.24), (right, 0.24), (right, 0.76), (left, 0.76)]);
    }
}

fn glow(sketch: &mut Sketch) {
    sketch.disc((0.5, 0.5), 0.13);
    sketch.ring((0.5, 0.5), 0.24, 0.070);
    sketch.ring((0.5, 0.5), 0.34, 0.040);
}

fn spray(sketch: &mut Sketch) {
    for (centre, radius) in [
        ((0.50, 0.50), 0.075),
        ((0.30, 0.32), 0.055),
        ((0.56, 0.24), 0.045),
        ((0.76, 0.36), 0.065),
        ((0.26, 0.58), 0.045),
        ((0.70, 0.62), 0.050),
        ((0.40, 0.76), 0.060),
        ((0.62, 0.80), 0.040),
        ((0.80, 0.78), 0.030),
    ] {
        sketch.disc(centre, radius);
    }
}
