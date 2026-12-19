//! Shared test-only fixtures and pixel/text-field helpers for `seeddesk-app-widgets`.

use std::cell::Cell;
use std::ops::Range;
use std::sync::Arc;

use seeddesk_ui::text_layout::{LineLayout, Paragraph as TextParagraph};
use seeddesk_ui::TextFieldModifiers;

use crate::canvas::Canvas;
use crate::field::Field;
use crate::field_input::{Host, Metrics, View};
use crate::geom::Rect;
use crate::text::Text;

pub(crate) const MOD_PLAIN: TextFieldModifiers = TextFieldModifiers {
    shift: false,
    control: false,
    alt: false,
    logo: false,
};
pub(crate) const MOD_SHIFT: TextFieldModifiers = TextFieldModifiers {
    shift: true,
    ..MOD_PLAIN
};
pub(crate) const MOD_CTRL: TextFieldModifiers = TextFieldModifiers {
    control: true,
    ..MOD_PLAIN
};
pub(crate) const MOD_ALT: TextFieldModifiers = TextFieldModifiers {
    alt: true,
    ..MOD_PLAIN
};
pub(crate) const MOD_LOGO: TextFieldModifiers = TextFieldModifiers {
    logo: true,
    ..MOD_PLAIN
};
pub(crate) const MOD_CTRL_SHIFT: TextFieldModifiers = TextFieldModifiers {
    shift: true,
    control: true,
    ..MOD_PLAIN
};

/// A painted ARGB8888 test frame (scale 1) with pixel and region queries.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TestFrame {
    pub(crate) bytes: Vec<u8>,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl TestFrame {
    #[track_caller]
    pub(crate) fn paint(
        width: i32,
        height: i32,
        ground: Option<u32>,
        draw: impl FnOnce(&mut Canvas),
    ) -> Self {
        let mut bytes = vec![0_u8; (width * height * 4) as usize];
        {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            if let Some(colour) = ground {
                canvas.clear(colour);
            }
            draw(&mut canvas);
        }
        Self {
            bytes,
            width,
            height,
        }
    }

    #[track_caller]
    pub(crate) fn paint_text(
        width: i32,
        height: i32,
        ground: Option<u32>,
        draw: impl FnOnce(&mut Canvas, &Text),
    ) -> Self {
        let text = Text::new().expect("the compiled-in font");
        Self::paint(width, height, ground, |canvas| draw(canvas, &text))
    }

    #[track_caller]
    pub(crate) fn keep(self) -> Self {
        crate::frame_png::keep(&self.bytes, self.width, self.height, 1);
        self
    }

    #[track_caller]
    pub(crate) fn pixel(&self, x: i32, y: i32) -> u32 {
        assert!(
            (0..self.width).contains(&x) && (0..self.height).contains(&y),
            "pixel ({x}, {y}) outside {}x{} frame",
            self.width,
            self.height
        );
        let at = ((y * self.width + x) * 4) as usize;
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().expect("four bytes"))
    }

    #[track_caller]
    pub(crate) fn holds(&self, area: Rect, colour: u32) -> bool {
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if self.pixel(x, y) == colour {
                    return true;
                }
            }
        }
        false
    }

    #[track_caller]
    pub(crate) fn count(&self, area: Rect, colour: u32) -> usize {
        let mut n = 0;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if self.pixel(x, y) == colour {
                    n += 1;
                }
            }
        }
        n
    }

    /// How many pixels in `area` differ from `ground` (whatever their edges were softened to).
    #[track_caller]
    pub(crate) fn inked(&self, area: Rect, ground: u32) -> usize {
        let mut n = 0;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if self.pixel(x, y) != ground {
                    n += 1;
                }
            }
        }
        n
    }

    pub(crate) fn is_solid(&self, colour: u32) -> bool {
        let pixel = colour.to_le_bytes();
        self.bytes.as_chunks::<4>().0.iter().all(|p| *p == pixel)
    }

    /// Whether something is drawn in `area` in `ink` over `behind`: a pixel nearer
    /// `ink` than `behind` in RGB distance. Small lettering is laid down with soft
    /// edges, so a glyph need not have a pixel of exactly its ink.
    #[track_caller]
    pub(crate) fn drawn_in(&self, area: Rect, ink: u32, behind: u32) -> bool {
        let distance = |a: u32, b: u32| {
            (0..3)
                .map(|shift| {
                    let (a, b) = ((a >> (shift * 8)) & 0xff, (b >> (shift * 8)) & 0xff);
                    (i64::from(a) - i64::from(b)).pow(2)
                })
                .sum::<i64>()
        };
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let colour = self.pixel(x, y);
                if distance(colour, ink) < distance(colour, behind) {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FixedMetrics {
    pub(crate) char_width: i32,
    pub(crate) line_height: Option<i32>,
}

pub(crate) const MONO_7: FixedMetrics = FixedMetrics {
    char_width: 7,
    line_height: None,
};
pub(crate) const MONO_8_16: FixedMetrics = FixedMetrics {
    char_width: 8,
    line_height: Some(16),
};
pub(crate) const MONO_10: FixedMetrics = FixedMetrics {
    char_width: 10,
    line_height: None,
};

impl Metrics for FixedMetrics {
    fn measure(&self, text: &str, _: f32) -> i32 {
        text.chars().count() as i32 * self.char_width
    }

    fn line_height(&self, size: f32) -> i32 {
        self.line_height
            .unwrap_or_else(|| (size * 1.3).round().max(1.0) as i32)
    }
}

pub(crate) struct CountingFixed {
    pub(crate) char_width: i32,
    pub(crate) calls: Cell<usize>,
}

impl CountingFixed {
    pub(crate) const fn new(char_width: i32) -> Self {
        Self {
            char_width,
            calls: Cell::new(0),
        }
    }
}

impl Metrics for CountingFixed {
    fn measure(&self, text: &str, _: f32) -> i32 {
        self.calls.set(self.calls.get() + 1);
        text.chars().count() as i32 * self.char_width
    }
}

/// `Text`-backed metrics for `text_box` layout-caching tests: forwards `measure`, `layout_key`, and
/// `paragraph_line` (counting shaping calls), leaving other `Metrics` methods defaulted.
pub(crate) struct CountingText<'a> {
    pub(crate) text: &'a Text,
    pub(crate) calls: Cell<usize>,
}

impl<'a> CountingText<'a> {
    pub(crate) const fn new(text: &'a Text) -> Self {
        Self {
            text,
            calls: Cell::new(0),
        }
    }
}

impl Metrics for CountingText<'_> {
    fn measure(&self, source: &str, size: f32) -> i32 {
        self.text.measure(source, size)
    }

    fn layout_key(&self) -> u64 {
        self.text.layout_key()
    }

    fn paragraph_line(
        &self,
        paragraph: &TextParagraph,
        range: Range<usize>,
        size: f32,
    ) -> Option<Arc<LineLayout>> {
        self.calls.set(self.calls.get() + 1);
        self.text
            .layout_paragraph_line(paragraph, range, size, None)
    }
}

pub(crate) struct FieldHost<M = FixedMetrics> {
    pub(crate) field: Field,
    pub(crate) metrics: M,
    pub(crate) area: Rect,
    pub(crate) size: f32,
    pub(crate) changed: usize,
    pub(crate) failures: usize,
}

impl<M> FieldHost<M> {
    pub(crate) const fn new(field: Field, metrics: M, area: Rect, size: f32) -> Self {
        Self {
            field,
            metrics,
            area,
            size,
            changed: 0,
            failures: 0,
        }
    }
}

impl FieldHost<Text> {
    #[track_caller]
    pub(crate) fn with_text(field: Field, area: Rect, size: f32) -> Self {
        Self::new(
            field,
            Text::new().expect("the compiled-in font"),
            area,
            size,
        )
    }
}

impl<M: Metrics> Host for FieldHost<M> {
    fn text_field(&self) -> Option<View<'_>> {
        Some(View {
            field: &self.field,
            text: &self.metrics,
            area: self.area,
            size: self.size,
        })
    }

    fn text_field_mut(&mut self) -> Option<&mut Field> {
        Some(&mut self.field)
    }

    fn text_field_changed(&mut self) {
        self.changed += 1;
    }

    fn text_field_layout_failed(&mut self) {
        self.failures += 1;
    }
}
