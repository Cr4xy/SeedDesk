//! 5x7 whole-pixel printable-ASCII font (unsupported chars render as a visible box) for counted
//! frames that cannot warm a glyph cache. Integer-scaled only (no smoothing or fractional scaling)
//! so CPU canvas and GPU emit identical geometry via for_each_dot.

use crate::canvas::Canvas;
use crate::geom::Rect;

/// Columns of one glyph. Bit `r` of column `c` is the pixel at row `r`.
const COLUMNS: usize = 5;

pub const GLYPH_WIDTH: i32 = 5;
pub const GLYPH_HEIGHT: i32 = 7;
pub const GLYPH_ADVANCE: i32 = GLYPH_WIDTH + 1;

const MISSING: [u8; COLUMNS] = [0x7f, 0x41, 0x41, 0x41, 0x7f];

const FONT: [[u8; COLUMNS]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00], // space
    [0x00, 0x00, 0x5f, 0x00, 0x00], // !
    [0x00, 0x03, 0x00, 0x03, 0x00], // "
    [0x14, 0x7f, 0x14, 0x7f, 0x14], // #
    [0x24, 0x2a, 0x7f, 0x2a, 0x12], // $
    [0x63, 0x13, 0x08, 0x64, 0x63], // %
    [0x36, 0x49, 0x55, 0x22, 0x50], // &
    [0x00, 0x00, 0x03, 0x00, 0x00], // '
    [0x00, 0x1c, 0x22, 0x41, 0x00], // (
    [0x00, 0x41, 0x22, 0x1c, 0x00], // )
    [0x2a, 0x1c, 0x3e, 0x1c, 0x2a], // *
    [0x08, 0x08, 0x3e, 0x08, 0x08], // +
    [0x00, 0x40, 0x30, 0x30, 0x00], // ,
    [0x08, 0x08, 0x08, 0x08, 0x08], // -
    [0x00, 0x00, 0x60, 0x60, 0x00], // .
    [0x40, 0x30, 0x08, 0x06, 0x01], // /
    [0x3e, 0x51, 0x49, 0x45, 0x3e], // 0
    [0x00, 0x42, 0x7f, 0x40, 0x00], // 1
    [0x42, 0x61, 0x51, 0x49, 0x46], // 2
    [0x41, 0x49, 0x49, 0x49, 0x36], // 3
    [0x18, 0x14, 0x12, 0x7f, 0x10], // 4
    [0x27, 0x45, 0x45, 0x45, 0x39], // 5
    [0x3e, 0x49, 0x49, 0x49, 0x30], // 6
    [0x01, 0x71, 0x09, 0x05, 0x03], // 7
    [0x36, 0x49, 0x49, 0x49, 0x36], // 8
    [0x06, 0x49, 0x49, 0x49, 0x3e], // 9
    [0x00, 0x00, 0x36, 0x36, 0x00], // :
    [0x00, 0x40, 0x36, 0x36, 0x00], // ;
    [0x08, 0x14, 0x22, 0x41, 0x00], // <
    [0x14, 0x14, 0x14, 0x14, 0x14], // =
    [0x00, 0x41, 0x22, 0x14, 0x08], // >
    [0x02, 0x01, 0x51, 0x09, 0x06], // ?
    [0x3e, 0x41, 0x5d, 0x55, 0x1e], // @
    [0x7e, 0x09, 0x09, 0x09, 0x7e], // A
    [0x7f, 0x49, 0x49, 0x49, 0x36], // B
    [0x3e, 0x41, 0x41, 0x41, 0x22], // C
    [0x7f, 0x41, 0x41, 0x41, 0x3e], // D
    [0x7f, 0x49, 0x49, 0x49, 0x41], // E
    [0x7f, 0x09, 0x09, 0x09, 0x01], // F
    [0x3e, 0x41, 0x49, 0x49, 0x7a], // G
    [0x7f, 0x08, 0x08, 0x08, 0x7f], // H
    [0x00, 0x41, 0x7f, 0x41, 0x00], // I
    [0x30, 0x40, 0x40, 0x40, 0x3f], // J
    [0x7f, 0x08, 0x14, 0x22, 0x41], // K
    [0x7f, 0x40, 0x40, 0x40, 0x40], // L
    [0x7f, 0x02, 0x0c, 0x02, 0x7f], // M
    [0x7f, 0x02, 0x0c, 0x10, 0x7f], // N
    [0x3e, 0x41, 0x41, 0x41, 0x3e], // O
    [0x7f, 0x09, 0x09, 0x09, 0x06], // P
    [0x3e, 0x41, 0x51, 0x21, 0x5e], // Q
    [0x7f, 0x09, 0x19, 0x29, 0x46], // R
    [0x46, 0x49, 0x49, 0x49, 0x31], // S
    [0x01, 0x01, 0x7f, 0x01, 0x01], // T
    [0x3f, 0x40, 0x40, 0x40, 0x3f], // U
    [0x1f, 0x20, 0x40, 0x20, 0x1f], // V
    [0x7f, 0x20, 0x18, 0x20, 0x7f], // W
    [0x63, 0x14, 0x08, 0x14, 0x63], // X
    [0x03, 0x04, 0x78, 0x04, 0x03], // Y
    [0x61, 0x51, 0x49, 0x45, 0x43], // Z
    [0x00, 0x7f, 0x41, 0x41, 0x00], // [
    [0x01, 0x06, 0x08, 0x30, 0x40], // \
    [0x00, 0x41, 0x41, 0x7f, 0x00], // ]
    [0x04, 0x02, 0x01, 0x02, 0x04], // ^
    [0x40, 0x40, 0x40, 0x40, 0x40], // _
    [0x00, 0x01, 0x02, 0x00, 0x00], // `
    [0x20, 0x54, 0x54, 0x54, 0x78], // a
    [0x7f, 0x44, 0x44, 0x44, 0x38], // b
    [0x38, 0x44, 0x44, 0x44, 0x20], // c
    [0x38, 0x44, 0x44, 0x44, 0x7f], // d
    [0x38, 0x54, 0x54, 0x54, 0x18], // e
    [0x08, 0x7e, 0x09, 0x01, 0x02], // f
    [0x08, 0x54, 0x54, 0x54, 0x3c], // g
    [0x7f, 0x04, 0x04, 0x04, 0x78], // h
    [0x00, 0x44, 0x7d, 0x40, 0x00], // i
    [0x20, 0x40, 0x44, 0x3d, 0x00], // j
    [0x7f, 0x10, 0x28, 0x44, 0x00], // k
    [0x00, 0x41, 0x7f, 0x40, 0x00], // l
    [0x7c, 0x04, 0x78, 0x04, 0x78], // m
    [0x7c, 0x04, 0x04, 0x04, 0x78], // n
    [0x38, 0x44, 0x44, 0x44, 0x38], // o
    [0x7c, 0x14, 0x14, 0x14, 0x08], // p
    [0x08, 0x14, 0x14, 0x14, 0x7c], // q
    [0x7c, 0x08, 0x04, 0x04, 0x08], // r
    [0x48, 0x54, 0x54, 0x54, 0x24], // s
    [0x04, 0x3f, 0x44, 0x40, 0x20], // t
    [0x3c, 0x40, 0x40, 0x20, 0x7c], // u
    [0x1c, 0x20, 0x40, 0x20, 0x1c], // v
    [0x3c, 0x40, 0x38, 0x40, 0x3c], // w
    [0x44, 0x28, 0x10, 0x28, 0x44], // x
    [0x0c, 0x50, 0x50, 0x50, 0x3c], // y
    [0x44, 0x64, 0x54, 0x4c, 0x44], // z
    [0x00, 0x08, 0x36, 0x41, 0x00], // {
    [0x00, 0x00, 0x7f, 0x00, 0x00], // |
    [0x00, 0x41, 0x36, 0x08, 0x00], // }
    [0x0c, 0x02, 0x04, 0x08, 0x06], // ~
];

#[must_use]
pub fn glyph(character: char) -> [u8; COLUMNS] {
    let code = u32::from(character);
    match code.checked_sub(0x20) {
        Some(index) if code < 0x7f => FONT[index as usize],
        _ => MISSING,
    }
}

/// How wide one line of `text` is, with every face pixel `scale` pixels on a
/// side. The empty column after the last glyph is not part of the line.
#[must_use]
pub fn text_width(text: &str, scale: i32) -> i32 {
    let characters = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
    if characters == 0 {
        0
    } else {
        characters
            .saturating_mul(GLYPH_ADVANCE)
            .saturating_sub(1)
            .saturating_mul(scale)
    }
}

/// Wrap one line to the pixel face's width without discarding characters.
/// Break at whitespace where possible, splitting an overlong token when needed.
/// A copy of the rows lettered from it joins them again into the one line.
#[must_use]
pub fn wrap_line(mut text: &str, width: i32, scale: i32) -> Vec<&str> {
    let whole = text;
    let capacity = ((width.max(0).saturating_add(scale.max(1)))
        / GLYPH_ADVANCE.saturating_mul(scale.max(1)))
    .max(1) as usize;
    let mut lines = Vec::new();
    while let Some((limit, _)) = text.char_indices().nth(capacity) {
        let prefix = &text[..limit];
        let end = prefix
            .char_indices()
            .rfind(|(_, c)| c.is_whitespace())
            .map_or(limit, |(index, c)| index + c.len_utf8());
        lines.push(&text[..end]);
        text = &text[end..];
    }
    lines.push(text);
    if lines.len() > 1 {
        let rows: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        crate::shown_text::wrapped(whole, &rows);
    }
    lines
}

#[must_use]
pub const fn line_height(scale: i32) -> i32 {
    GLYPH_HEIGHT * scale
}

/// Visits each lit pixel rect from (x, y) at scale in pen order using the caller's units, so CPU
/// canvas and GPU quads emit identical geometry with no per-frame allocation.
pub fn for_each_dot(text: &str, x: i32, y: i32, scale: i32, mut visit: impl FnMut(Rect)) {
    let mut pen = x;
    for character in text.chars() {
        for (column, bits) in (0..).zip(glyph(character)) {
            for row in 0..GLYPH_HEIGHT {
                if bits & (1 << row) != 0 {
                    visit(Rect::new(
                        pen + column * scale,
                        y + row * scale,
                        scale,
                        scale,
                    ));
                }
            }
        }
        pen += GLYPH_ADVANCE * scale;
    }
}

/// Draws text on canvas from top-left (x, y) at scale (logical pixels), registering it as
/// selectable/copyable shown text with selection rects filled behind the glyphs.
pub fn draw(canvas: &mut Canvas, text: &str, x: i32, y: i32, scale: i32, colour: u32) {
    let clip = canvas.logical_view();
    for area in shown(text, x, y, scale, clip) {
        canvas.fill(area, crate::theme::field_selection());
    }
    for_each_dot(text, x, y, scale, |dot| canvas.fill(dot, colour));
}

/// Registers text (logical (x, y), scale, clipped to clip) with crate::shown_text for
/// selection/copy; GPU callers using for_each_dot must call once per line during paint/present and
/// draw the returned logical-pixel selection rects behind the dots.
pub fn shown(text: &str, x: i32, y: i32, scale: i32, clip: Rect) -> Vec<Rect> {
    if text.is_empty() {
        return Vec::new();
    }
    let line = std::sync::Arc::new(layout(text, scale));
    crate::shown_text::shown_without_canvas(
        (f64::from(x), f64::from(y + GLYPH_HEIGHT * scale)),
        clip,
        &line,
        text,
    )
}

/// One line of `text` as a layout of whole cells, in logical pixels from its
/// left edge and the foot of its letters.
fn layout(text: &str, scale: i32) -> seeddesk_ui::text_layout::LineLayout {
    use seeddesk_ui::text_layout::{Caret, CaretStop, Cluster, LineLayout};
    let advance = (GLYPH_ADVANCE * scale) as f32;
    let mut clusters = Vec::new();
    let mut carets = Vec::new();
    for (index, (byte, character)) in text.char_indices().enumerate() {
        let x = index as f32 * advance;
        clusters.push(Cluster {
            source: byte..byte + character.len_utf8(),
            x,
            width: advance,
            level: 0,
        });
        carets.push(CaretStop {
            caret: Caret {
                byte,
                ..Caret::default()
            },
            x,
        });
    }
    let width = clusters.len() as f32 * advance;
    carets.push(CaretStop {
        caret: Caret {
            byte: text.len(),
            ..Caret::default()
        },
        x: width,
    });
    LineLayout {
        glyphs: Vec::new(),
        clusters,
        carets,
        width,
        ascent: (GLYPH_HEIGHT * scale) as f32,
        descent: 0.0,
        source_len: text.len(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wrapped_pixel_text_keeps_every_digit_and_unicode_character() {
        for line in [
            "Count 123456789012345678901234567890",
            "alpha beta café γδ",
            "",
        ] {
            let wrapped = wrap_line(line, 100, 3);
            assert_eq!(wrapped.concat(), line);
            assert!(wrapped
                .iter()
                .all(|fragment| text_width(fragment, 3) <= 100));
        }
    }

    use super::{
        draw, for_each_dot, glyph, line_height, text_width, wrap_line, GLYPH_ADVANCE, GLYPH_HEIGHT,
        MISSING,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;

    #[test]
    fn a_line_is_as_wide_as_its_glyphs_and_the_gaps_between_them() {
        assert_eq!(text_width("", 3), 0);
        assert_eq!(text_width("A", 1), 5);
        assert_eq!(text_width("AB", 1), 11);
        assert_eq!(text_width("AB", 3), 33);
        assert_eq!(text_width("\u{e9}t\u{e9}", 2), (3 * GLYPH_ADVANCE - 1) * 2);
        assert_eq!(line_height(3), 21);
    }

    #[test]
    fn a_character_outside_the_face_is_a_box_rather_than_nothing() {
        assert_eq!(glyph('\u{e9}'), MISSING);
        assert_eq!(glyph('\u{7f}'), MISSING);
        assert_eq!(glyph('\n'), MISSING);
        assert_eq!(glyph(' '), [0; 5]);
        assert_ne!(glyph('~'), MISSING);
    }

    #[test]
    fn every_dot_is_a_whole_box_where_its_glyph_has_a_pixel() {
        let mut dots = Vec::new();
        for_each_dot("!.", 10, 20, 3, |dot| dots.push(dot));
        let mut expected: Vec<Rect> = [0, 1, 2, 3, 4, 6]
            .into_iter()
            .map(|row| Rect::new(10 + 2 * 3, 20 + row * 3, 3, 3))
            .collect();
        let pen = 10 + GLYPH_ADVANCE * 3;
        for column in [2, 3] {
            for row in [5, 6] {
                expected.push(Rect::new(pen + column * 3, 20 + row * 3, 3, 3));
            }
        }
        assert_eq!(dots, expected);
        assert!(dots
            .iter()
            .all(|dot| dot.y + dot.height <= 20 + GLYPH_HEIGHT * 3));
    }

    #[test]
    fn drawn_letters_are_exactly_their_dots_at_the_canvas_scale() {
        let (width, height) = (40, 20);
        let mut bytes = vec![0; width * height * 4];
        let mut canvas = Canvas::new(&mut bytes, width as i32, height as i32, 2);
        canvas.clear(0xff000000);
        draw(&mut canvas, "I", 1, 1, 1, 0xffffffff);
        let mut dots = Vec::new();
        for_each_dot("I", 1, 1, 1, |dot| dots.push(dot));
        for y in 0..10 {
            for x in 0..20 {
                let lit = dots.iter().any(|dot| dot.holds_pixel(x, y));
                assert_eq!(
                    canvas.logical_pixel(x, y) == 0xffffffff,
                    lit,
                    "logical pixel ({x}, {y})"
                );
                assert_eq!(
                    canvas.pixel(2 * x + 1, 2 * y + 1),
                    canvas.logical_pixel(x, y)
                );
            }
        }
    }
}
