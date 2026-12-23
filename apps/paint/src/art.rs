//! Button icons (44px tools, 20px zoom) use fractional `Picture` geometry via
//! `seeddesk_app_drawing::icon` instead of text to avoid clipping and scale sharply.
//! Shared actions delegate to `Common` for cross-app consistency; every mark must stay inside its
//! bounds (including stroke width) to avoid button clipping.

use seeddesk_app_drawing::icon::{CommandIcon, Common, Picture, Sketch};

use crate::tool::Corners;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Select,
    Brush,
    Eraser,
    Fill,
    Picker,
    Line,
    Rectangle,
    Ellipse,
    Polygon,
    Curve,
    Gradient,
    Star(u32),
    Glow,
    Spray,
    Text,
    Callout,
    Bold,
    Backed,
    Corners(Corners),
    Paste,
    Copy,
    Cut,
    Undo,
    Redo,
    Crop,
    Resize,
    FlipAcross,
    FlipDown,
    New,
    Open,
    Save,
    ZoomOut,
    ZoomIn,
    ZoomFit,
    Filled,
    Outline,
}

impl Icon {
    #[cfg(test)]
    pub const ALL: [Self; 41] = [
        Self::Select,
        Self::Brush,
        Self::Eraser,
        Self::Fill,
        Self::Picker,
        Self::Line,
        Self::Rectangle,
        Self::Ellipse,
        Self::Polygon,
        Self::Curve,
        Self::Gradient,
        Self::Star(4),
        Self::Star(5),
        Self::Star(6),
        Self::Star(8),
        Self::Glow,
        Self::Spray,
        Self::Text,
        Self::Callout,
        Self::Bold,
        Self::Backed,
        Self::Corners(Corners::Sharp),
        Self::Corners(Corners::Slight),
        Self::Corners(Corners::Round),
        Self::Paste,
        Self::Copy,
        Self::Cut,
        Self::Undo,
        Self::Redo,
        Self::Crop,
        Self::Resize,
        Self::FlipAcross,
        Self::FlipDown,
        Self::New,
        Self::Open,
        Self::Save,
        Self::ZoomOut,
        Self::ZoomIn,
        Self::ZoomFit,
        Self::Filled,
        Self::Outline,
    ];
}

impl Picture for Icon {
    fn sketch(&self, sketch: &mut Sketch) {
        match *self {
            Self::Select => Common::Command(CommandIcon::Select).sketch(sketch),
            Self::Brush => Common::Command(CommandIcon::Brush).sketch(sketch),
            Self::Eraser => Common::Command(CommandIcon::Eraser).sketch(sketch),
            Self::Fill => Common::Command(CommandIcon::Fill).sketch(sketch),
            Self::Picker => Common::Command(CommandIcon::Picker).sketch(sketch),
            Self::Line => Common::Command(CommandIcon::Line).sketch(sketch),
            Self::Rectangle => Common::Command(CommandIcon::Rectangle).sketch(sketch),
            Self::Ellipse => Common::Command(CommandIcon::Ellipse).sketch(sketch),
            Self::Polygon => Common::Command(CommandIcon::Polygon).sketch(sketch),
            Self::Curve => Common::Command(CommandIcon::Curve).sketch(sketch),
            Self::Gradient => Common::Command(CommandIcon::Gradient).sketch(sketch),
            Self::Star(points) => Common::Command(CommandIcon::Star(points)).sketch(sketch),
            Self::Glow => Common::Command(CommandIcon::Glow).sketch(sketch),
            Self::Spray => Common::Command(CommandIcon::Spray).sketch(sketch),
            Self::Text => Common::Command(CommandIcon::Text).sketch(sketch),
            Self::Crop => Common::Command(CommandIcon::Crop).sketch(sketch),
            Self::Resize => Common::Command(CommandIcon::Resize).sketch(sketch),
            Self::FlipAcross => Common::Command(CommandIcon::FlipAcross).sketch(sketch),
            Self::FlipDown => Common::Command(CommandIcon::FlipDown).sketch(sketch),
            Self::Callout => callout(sketch),
            Self::Bold => bold(sketch),
            Self::Backed => {
                sketch.block((0.08, 0.24), (0.92, 0.76), 0.22);
                sketch.cut(|sketch| {
                    sketch.stroke(&[(0.28, 0.50), (0.72, 0.50)], 0.110);
                });
            }
            Self::Corners(corners) => corner(sketch, corners),
            Self::ZoomFit => zoom_fit(sketch),
            Self::Filled => {
                sketch.fill(&[(0.16, 0.20), (0.84, 0.20), (0.84, 0.80), (0.16, 0.80)]);
            }
            Self::Outline => {
                sketch.frame((0.16, 0.20), (0.84, 0.80), 0.150);
            }
            Self::Paste => Common::Paste.sketch(sketch),
            Self::Copy => Common::Copy.sketch(sketch),
            Self::Cut => Common::Cut.sketch(sketch),
            Self::Undo => Common::Undo.sketch(sketch),
            Self::Redo => Common::Redo.sketch(sketch),
            Self::New => Common::New.sketch(sketch),
            Self::Open => Common::Open.sketch(sketch),
            Self::Save => Common::Save.sketch(sketch),
            Self::ZoomOut => Common::Minus.sketch(sketch),
            Self::ZoomIn => Common::Plus.sketch(sketch),
        }
    }
}

/// A numbered circle pointing at something.
fn callout(sketch: &mut Sketch) {
    sketch.disc((0.40, 0.40), 0.29);
    sketch.stroke(&[(0.58, 0.58), (0.74, 0.74)], 0.100);
    sketch.head((0.91, 0.91), (1.0, 1.0), 0.24, 0.26);
    sketch.cut(|sketch| {
        sketch.stroke(&[(0.33, 0.32), (0.42, 0.25), (0.42, 0.55)], 0.090);
    });
}

fn bold(sketch: &mut Sketch) {
    const WIDE: f64 = 0.150;
    sketch.stroke(
        &[(0.50, 0.50), (0.30, 0.50), (0.30, 0.20), (0.50, 0.20)],
        WIDE,
    );
    sketch.stroke(&[(0.30, 0.50), (0.30, 0.80), (0.54, 0.80)], WIDE);
    let (up, down) = (-std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2);
    sketch.arc((0.50, 0.35), 0.15, up, down, WIDE);
    sketch.arc((0.54, 0.65), 0.15, up, down, WIDE);
}

/// One corner of a box, rounded as far as the button it stands on says.
fn corner(sketch: &mut Sketch, corners: Corners) {
    const WIDE: f64 = 0.110;
    let rounding = match corners {
        Corners::Sharp => 0.0,
        Corners::Slight => 0.24,
        Corners::Round => 0.54,
    };
    let (near, far) = (0.22, 0.84);
    let bend = near + rounding;
    sketch.stroke(&[(near, far), (near, bend)], WIDE);
    sketch.stroke(&[(bend, near), (far, near)], WIDE);
    if rounding > 0.0 {
        let half_turn = std::f64::consts::PI;
        sketch.arc((bend, bend), rounding, half_turn, half_turn * 1.5, WIDE);
    }
}

fn zoom_fit(sketch: &mut Sketch) {
    sketch.stroke(&[(0.14, 0.40), (0.14, 0.14), (0.40, 0.14)], 0.140);
    sketch.stroke(&[(0.60, 0.14), (0.86, 0.14), (0.86, 0.40)], 0.140);
    sketch.stroke(&[(0.86, 0.60), (0.86, 0.86), (0.60, 0.86)], 0.140);
    sketch.stroke(&[(0.40, 0.86), (0.14, 0.86), (0.14, 0.60)], 0.140);
}

#[cfg(test)]
mod tests {
    use seeddesk_app_drawing::icon::{self, coverage};
    use seeddesk_app_widgets::theme;

    use super::Icon;
    use crate::canvas::Canvas;
    use crate::geom::Rect;

    fn at(mask: &[u8], size: i32, x: i32, y: i32) -> u8 {
        mask[(y * size + x) as usize]
    }

    fn ink(mask: &[u8]) -> usize {
        mask.iter().filter(|coverage| **coverage > 0).count()
    }

    #[test]
    fn a_mark_is_a_square_of_coverage_and_no_size_at_all_is_nothing() {
        for size in [8, 16, 24, 48] {
            for icon in Icon::ALL {
                assert_eq!(
                    coverage(&icon, size).len(),
                    (size * size) as usize,
                    "{icon:?} at {size}"
                );
            }
        }
        assert!(coverage(&Icon::Brush, 0).is_empty());
        assert!(coverage(&Icon::Brush, -4).is_empty());
    }

    #[test]
    fn every_mark_draws_something_and_none_of_it_reaches_its_own_edge() {
        const SIZE: i32 = 40;
        for icon in Icon::ALL {
            let mask = coverage(&icon, SIZE);
            let drawn = ink(&mask);
            assert!(drawn > SIZE as usize, "{icon:?} draws almost nothing");
            assert!(
                drawn < (SIZE * SIZE) as usize,
                "{icon:?} fills its whole box"
            );
            for along in 0..SIZE {
                for (x, y) in [(along, 0), (along, SIZE - 1), (0, along), (SIZE - 1, along)] {
                    assert_eq!(
                        at(&mask, SIZE, x, y),
                        0,
                        "{icon:?} reaches the edge of its box at {x},{y}"
                    );
                }
            }
        }
    }

    #[test]
    fn no_two_marks_are_the_same_picture() {
        const SIZE: i32 = 32;
        let drawn: Vec<Vec<u8>> = Icon::ALL.iter().map(|icon| coverage(icon, SIZE)).collect();
        for (index, one) in drawn.iter().enumerate() {
            for (other, another) in drawn.iter().enumerate().skip(index + 1) {
                assert_ne!(
                    one,
                    another,
                    "{:?} and {:?} are drawn the same",
                    Icon::ALL[index],
                    Icon::ALL[other]
                );
            }
        }
    }

    #[test]
    fn a_solid_mark_is_solid_and_a_hollow_one_is_hollow() {
        const SIZE: i32 = 40;
        let filled = coverage(&Icon::Filled, SIZE);
        let outline = coverage(&Icon::Outline, SIZE);
        assert_eq!(at(&filled, SIZE, 20, 20), 255, "the filled square is not");
        assert_eq!(at(&outline, SIZE, 20, 20), 0, "the outlined one is filled");
        assert_eq!(
            at(&outline, SIZE, 20, 9),
            at(&filled, SIZE, 20, 9),
            "the two are drawn to the same edge"
        );
        let runs = |mask: &[u8]| {
            (0..SIZE)
                .filter(|x| {
                    at(mask, SIZE, *x, SIZE / 2) > 0
                        && (*x == 0 || at(mask, SIZE, x - 1, SIZE / 2) == 0)
                })
                .count()
        };
        assert_eq!(runs(&filled), 1, "the filled square has a gap in it");
        assert_eq!(runs(&outline), 2, "the outlined one is not hollow");
        assert!(ink(&filled) > ink(&outline));
    }

    #[test]
    fn a_denser_screen_gets_a_sharper_mark_rather_than_a_bigger_one() {
        let small = ink(&coverage(&Icon::Undo, 20));
        let large = ink(&coverage(&Icon::Undo, 40));
        assert!(large > small * 3, "{small} then {large}");
    }

    /// Every mark side by side, at the sizes the buttons wear them, which is
    /// the frame to look at when `SEEDDESK_APP_FRAME_DIR` asks for pictures.
    #[test]
    fn every_mark_draws_on_a_strip_of_its_own() {
        for (side, scale) in [(48, 1), (26, 1), (26, 2), (18, 1), (14, 2)] {
            let count = Icon::ALL.len() as i32;
            let width = side * count;
            let mut bytes = vec![0_u8; (width * side * scale * scale * 4) as usize];
            let mut canvas = Canvas::new(&mut bytes, width * scale, side * scale, scale);
            canvas.clear(theme::role_chrome());
            for (index, mark) in Icon::ALL.iter().enumerate() {
                let area = Rect::new(index as i32 * side, 0, side, side);
                icon::draw(&mut canvas, area, mark, theme::role_text());
            }
            for index in 0..count {
                let lit = (index * side * scale..(index + 1) * side * scale)
                    .flat_map(|x| (0..side * scale).map(move |y| (x, y)))
                    .filter(|(x, y)| canvas.pixel(*x, *y) != theme::role_chrome())
                    .count();
                assert!(lit > 0, "{:?} drew nothing", Icon::ALL[index as usize]);
            }
            seeddesk_app_media::frame_png::keep(&bytes, width * scale, side * scale, scale);
        }
    }
}
