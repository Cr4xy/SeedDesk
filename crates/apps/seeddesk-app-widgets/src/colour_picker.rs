//! HSV state is stored rather than derived back from RGB because black loses hue and saturation and
//! grey loses hue, so dragging to black/grey and back would otherwise reset to red.

pub mod panel;
pub mod swatch;

use crate::{canvas::Canvas, geom::Rect};

/// Step of 2 device pixels is visually indistinguishable from 1 while avoiding thousands of fills
/// per pointer motion.
const GRADIENT_STEP: i32 = 2;
const STRENGTH_STEP: f64 = 0.02;
const HUE_STEP: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picker {
    /// Degrees around the hue circle, 0 through 360.
    hue: f64,
    /// How far from grey, 0 through 1.
    saturation: f64,
    /// How far from black, 0 through 1.
    value: f64,
}

impl Picker {
    pub fn new(rgb: [u8; 3]) -> Self {
        let mut picker = Self {
            hue: 0.0,
            saturation: 1.0,
            value: 1.0,
        };
        picker.set_rgb(rgb);
        picker
    }

    /// Moves to this colour, keeping whichever of the three the colour cannot
    /// say anything about.
    pub fn set_rgb(&mut self, rgb: [u8; 3]) {
        let [red, green, blue] = rgb.map(|channel| f64::from(channel) / 255.0);
        let highest = red.max(green).max(blue);
        let lowest = red.min(green).min(blue);
        let span = highest - lowest;
        self.value = highest;
        if highest > 0.0 {
            self.saturation = span / highest;
        }
        if span <= 0.0 {
            return;
        }
        let hue = if highest == red {
            (green - blue) / span
        } else if highest == green {
            2.0 + (blue - red) / span
        } else {
            4.0 + (red - green) / span
        };
        self.hue = (hue * 60.0).rem_euclid(360.0);
    }

    pub fn rgb(self) -> [u8; 3] {
        let sector = self.hue / 60.0;
        let fraction = sector - sector.floor();
        let strongest = self.value;
        let weakest = self.value * (1.0 - self.saturation);
        let falling = self.value * (1.0 - self.saturation * fraction);
        let rising = self.value * (1.0 - self.saturation * (1.0 - fraction));
        let [red, green, blue] = match sector.floor() as i64 % 6 {
            0 => [strongest, rising, weakest],
            1 => [falling, strongest, weakest],
            2 => [weakest, strongest, rising],
            3 => [weakest, falling, strongest],
            4 => [rising, weakest, strongest],
            _ => [strongest, weakest, falling],
        };
        [red, green, blue].map(|channel| (channel * 255.0).round().clamp(0.0, 255.0) as u8)
    }

    pub fn at(self, saturation: f64, value: f64) -> [u8; 3] {
        Self {
            hue: self.hue,
            saturation: saturation.clamp(0.0, 1.0),
            value: value.clamp(0.0, 1.0),
        }
        .rgb()
    }

    pub fn hue_at(degrees: f64) -> [u8; 3] {
        Self {
            hue: degrees.rem_euclid(360.0),
            saturation: 1.0,
            value: 1.0,
        }
        .rgb()
    }

    pub fn hue(self) -> f64 {
        self.hue
    }
    pub fn saturation(self) -> f64 {
        self.saturation
    }
    pub fn value(self) -> f64 {
        self.value
    }
    pub fn set_hue(&mut self, degrees: f64) {
        self.hue = degrees.clamp(0.0, 360.0);
    }
    pub fn set_strength(&mut self, saturation: f64, value: f64) {
        self.saturation = saturation.clamp(0.0, 1.0);
        self.value = value.clamp(0.0, 1.0);
    }

    /// Updates on press and every drag motion (never waiting for release), clamping out-of-bounds
    /// points to the nearest edge.
    pub fn aim_square(&mut self, square: Rect, x: f64, y: f64) {
        self.set_strength(
            share(x, square.x, square.width),
            1.0 - share(y, square.y, square.height),
        );
    }

    pub fn aim_strip(&mut self, strip: Rect, y: f64) {
        self.set_hue(share(y, strip.y, strip.height) * 360.0);
    }

    pub fn step_square(&mut self, [across, down]: [f64; 2]) {
        self.set_strength(
            self.saturation + across * STRENGTH_STEP,
            self.value - down * STRENGTH_STEP,
        );
    }

    pub fn step_strip(&mut self, [across, down]: [f64; 2]) {
        self.set_hue(self.hue + (across + down) * HUE_STEP);
    }
}

fn share(at: f64, from: i32, span: i32) -> f64 {
    ((at - f64::from(from)) / f64::from(span.max(1))).clamp(0.0, 1.0)
}

pub const fn opaque(rgb: [u8; 3]) -> u32 {
    0xff00_0000 | ((rgb[0] as u32) << 16) | ((rgb[1] as u32) << 8) | rgb[2] as u32
    // theme-ratchet: content
}

/// Draws the saturation/value square and hue strip outlined in edge, marking the selection with a
/// hollow ring on the square (so the chosen colour remains visible inside) and a line across the
/// strip.
pub fn paint(canvas: &mut Canvas<'_>, picker: Picker, square: Rect, strip: Rect, edge: u32) {
    let mut y = square.y;
    while y < square.bottom() {
        let height = GRADIENT_STEP.min(square.bottom() - y);
        let value = 1.0 - f64::from(y - square.y) / f64::from(square.height.max(1));
        let mut x = square.x;
        while x < square.right() {
            let width = GRADIENT_STEP.min(square.right() - x);
            let saturation = f64::from(x - square.x) / f64::from(square.width.max(1));
            canvas.fill(
                Rect::new(x, y, width, height),
                opaque(picker.at(saturation, value)),
            );
            x += width;
        }
        y += height;
    }
    let mut y = strip.y;
    while y < strip.bottom() {
        let height = GRADIENT_STEP.min(strip.bottom() - y);
        let degrees = f64::from(y - strip.y) / f64::from(strip.height.max(1)) * 360.0;
        canvas.fill(
            Rect::new(strip.x, y, strip.width, height),
            opaque(Picker::hue_at(degrees)),
        );
        y += height;
    }
    let at_x = square.x + (picker.saturation() * f64::from(square.width)).round() as i32;
    let at_y = square.y + ((1.0 - picker.value()) * f64::from(square.height)).round() as i32;
    outline(
        canvas,
        Rect::new(at_x - 6, at_y - 6, 12, 12),
        seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.picker_dark_mark.argb()),
    );
    outline(
        canvas,
        Rect::new(at_x - 5, at_y - 5, 10, 10),
        seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.picker_light_mark.argb()),
    );
    let hue_y = strip.y + (picker.hue() / 360.0 * f64::from(strip.height)).round() as i32;
    for (offset, colour) in [
        (
            0,
            seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.picker_light_mark.argb()),
        ),
        (
            -1,
            seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.picker_dark_mark.argb()),
        ),
        (
            1,
            seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.picker_dark_mark.argb()),
        ),
    ] {
        canvas.fill(
            Rect::new(
                strip.x,
                (hue_y + offset).clamp(strip.y, strip.bottom() - 1),
                strip.width,
                1,
            ),
            colour,
        );
    }
    outline(canvas, square, edge);
    outline(canvas, strip, edge);
}

fn outline(canvas: &mut Canvas<'_>, area: Rect, colour: u32) {
    for side in [
        Rect::new(area.x, area.y, area.width, 1),
        Rect::new(area.x, area.bottom() - 1, area.width, 1),
        Rect::new(area.x, area.y, 1, area.height),
        Rect::new(area.right() - 1, area.y, 1, area.height),
    ] {
        canvas.fill(side, colour);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_colour_survives_the_trip_through_the_three_a_person_picks() {
        for red in (0..=255_u32).step_by(17) {
            for green in (0..=255_u32).step_by(17) {
                for blue in (0..=255_u32).step_by(17) {
                    let rgb = [red as u8, green as u8, blue as u8];
                    assert_eq!(Picker::new(rgb).rgb(), rgb, "{rgb:?}");
                }
            }
        }
    }

    /// Guards against deriving HSV from RGB on black (loses hue and saturation) or grey (loses
    /// hue), which would snap back to red on drag-out.
    #[test]
    fn a_colour_with_nothing_left_to_say_keeps_what_it_cannot_say() {
        let mut picker = Picker::new([0, 128, 255]);
        let hue = picker.hue();
        picker.set_strength(1.0, 0.0);
        assert_eq!(picker.rgb(), [0, 0, 0]);
        assert!((picker.hue() - hue).abs() < 1e-9);
        picker.set_strength(0.0, 1.0);
        assert_eq!(picker.rgb(), [255, 255, 255]);
        assert!((picker.hue() - hue).abs() < 1e-9);
        picker.set_strength(1.0, 1.0);
        assert_eq!(
            picker.rgb(),
            Picker::hue_at(hue),
            "the colour it went in as is the colour it comes back out as"
        );
    }

    #[test]
    fn the_strip_runs_once_round_every_hue() {
        assert_eq!(Picker::hue_at(0.0), [255, 0, 0]);
        assert_eq!(Picker::hue_at(120.0), [0, 255, 0]);
        assert_eq!(Picker::hue_at(240.0), [0, 0, 255]);
        assert_eq!(Picker::hue_at(360.0), [255, 0, 0]);
    }

    #[test]
    fn a_point_on_the_square_or_strip_picks_the_colour_drawn_there() {
        let square = Rect::new(10, 20, 100, 50);
        let strip = Rect::new(120, 20, 12, 60);
        let mut picker = Picker::new([0, 0, 255]);
        picker.aim_square(square, 110.0, 20.0);
        assert_eq!(picker.rgb(), [0, 0, 255]);
        picker.aim_square(square, 60.0, 500.0);
        assert_eq!(picker.rgb(), [0, 0, 0]);
        picker.aim_square(square, -40.0, 20.0);
        assert_eq!(picker.rgb(), [255, 255, 255]);
        picker.aim_square(square, 110.0, 20.0);
        picker.aim_strip(strip, 40.0);
        assert_eq!(picker.rgb(), [0, 255, 0]);
        picker.aim_strip(strip, -5.0);
        assert_eq!(picker.rgb(), [255, 0, 0]);
    }

    #[test]
    fn arrow_keys_step_strength_brightness_and_hue_and_stop_at_the_ends() {
        let mut picker = Picker::new([255, 0, 0]);
        picker.step_square([0.0, 1.0]);
        assert!((picker.value() - (1.0 - STRENGTH_STEP)).abs() < 1e-9);
        picker.step_square([1.0, -2.0]);
        assert_eq!((picker.saturation(), picker.value()), (1.0, 1.0));
        picker.step_strip([0.0, 1.0]);
        assert!((picker.hue() - HUE_STEP).abs() < 1e-9);
        picker.step_strip([-1.0, -1.0]);
        assert_eq!(picker.hue(), 0.0);
    }

    #[test]
    fn the_square_is_drawn_with_the_colour_the_picker_answers_at_each_point() {
        let (width, height) = (160, 100);
        let mut bytes = vec![0_u8; (width * height * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, width, height, 1);
        let square = Rect::new(4, 4, 120, 80);
        let strip = Rect::new(130, 4, 16, 80);
        let mut picker = Picker::new([200, 120, 40]);
        paint(&mut canvas, picker, square, strip, 0xff80_8080);
        for (x, y) in [(20, 70), (90, 30), (60, 50)] {
            picker.aim_square(square, f64::from(x), f64::from(y));
            let drawn = canvas.pixel(x, y);
            let [red, green, blue] = picker.rgb().map(i32::from);
            let channel = |shift: u32| ((drawn >> shift) & 0xff) as i32;
            for (channel, wanted) in [(channel(16), red), (channel(8), green), (channel(0), blue)] {
                assert!((channel - wanted).abs() <= 8, "at {x},{y}: {drawn:08x}");
            }
        }
        assert_eq!(canvas.pixel(square.x, square.centre_y()), 0xff80_8080);
        assert_eq!(
            canvas.pixel(strip.right() - 1, strip.centre_y()),
            0xff80_8080
        );
    }
}
