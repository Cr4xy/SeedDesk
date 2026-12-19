//! Device-grid text/bitmap lowering and clipped scene rectangles.
use crate::raster::*;
use seeddesk_core::desktop_protocol::{SceneRect, SolidSceneElement};
use seeddesk_core::model::Rect;
use seeddesk_ui::text_layout::LineLayout;
pub fn blend_premultiplied_pixel(destination: &mut [u8], source: [u8; 4]) {
    let inverse = 255_u16 - u16::from(source[3]);
    for channel in 0..4 {
        let behind = (u16::from(destination[channel]) * inverse + 127) / 255;
        destination[channel] = u8::try_from(u16::from(source[channel]) + behind)
            .expect("premultiplied source-over channel fits u8");
    }
}
/// Lays one shaped line's coverage runs without recording it as shown text:
/// a field's text, which the field selects itself, or a line a caller has
/// recorded already.
pub fn lay_text_line(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    font: ShellFont,
    line: &LineLayout,
    x: i32,
    y: i32,
    rgba: [u8; 4],
) {
    for (left, top, glyph) in positioned_shell_glyphs(font, line, grid) {
        push_coverage_bitmap(
            elements,
            grid,
            &glyph,
            grid.device_x(x) + left,
            grid.device_y(y) + top,
            rgba,
        );
    }
}
/// Skips transparent pixels because the broker rejects invisible scene elements.
pub fn push_coverage_bitmap(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    glyph: &ShellGlyph,
    x: i32,
    y: i32,
    rgba: [u8; 4],
) {
    if glyph.width <= 0 || glyph.height <= 0 {
        return;
    }
    if let Some(color) = &glyph.color {
        push_color_bitmap(elements, grid, color, glyph.width, x, y);
        return;
    }
    let stride = glyph.width as usize;
    let rows = glyph.height as usize;
    let mut open: Vec<BitmapRun> = Vec::new();
    for (row_index, row) in glyph.coverage.chunks(stride).take(rows).enumerate() {
        let row_y = y + i32::try_from(row_index).expect("coverage row fits i32");
        let mut continued: Vec<BitmapRun> = Vec::new();
        let mut run_coverage = 0;
        let mut run_start = 0;
        // A trailing transparent sentinel column flushes the last run.
        for (column, sampled) in row.iter().copied().chain(std::iter::once(0)).enumerate() {
            let column = i32::try_from(column).expect("coverage column fits i32");
            if sampled == run_coverage {
                continue;
            }
            if run_coverage != 0 {
                let run_width = column - run_start;
                let extended = open
                    .iter()
                    .position(|run| {
                        run.column == run_start
                            && run.width == run_width
                            && run.coverage == run_coverage
                    })
                    .map(|index| open.swap_remove(index));
                continued.push(extended.map_or(
                    BitmapRun {
                        column: run_start,
                        width: run_width,
                        coverage: run_coverage,
                        top: row_y,
                        height: 1,
                    },
                    |run| BitmapRun {
                        height: run.height + 1,
                        ..run
                    },
                ));
            }
            run_coverage = sampled;
            run_start = column;
        }
        for ended in open.drain(..) {
            push_bitmap_run(elements, grid, x, rgba, ended);
        }
        open = continued;
    }
    for ended in open {
        push_bitmap_run(elements, grid, x, rgba, ended);
    }
}

fn push_color_bitmap(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    color: &[u8],
    width: i32,
    x: i32,
    y: i32,
) {
    let stride = usize::try_from(width).unwrap_or(0) * 4;
    if stride == 0 {
        return;
    }
    for (row, pixels) in color.chunks(stride).enumerate() {
        let row_y = y + i32::try_from(row).expect("colour row fits i32");
        let mut run: Option<(i32, [u8; 4])> = None;
        let quantized = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .chain(std::iter::once([0; 4]));
        for (column, rgba) in quantized.enumerate() {
            let column = i32::try_from(column).expect("colour column fits i32");
            if run.is_some_and(|(_, open)| open == rgba) {
                continue;
            }
            if let Some((start, open)) = run.take() {
                if open[3] != 0 {
                    push_device_run(elements, grid, x + start, row_y, column - start, 1, open);
                }
            }
            run = Some((column, rgba));
        }
    }
}
pub fn push_bitmap_run(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    origin_x: i32,
    rgba: [u8; 4],
    run: BitmapRun,
) {
    push_device_run(
        elements,
        grid,
        origin_x + run.column,
        run.top,
        run.width,
        run.height,
        premultiplied_rgba(rgba, run.coverage),
    );
}
pub fn coverage_nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        _ => unreachable!("stored coverage rows hold lowercase hex nibbles"),
    }
}
/// Column-aligned coverage run merged downward across identical rows; keeps blended pixels
/// identical while collapsing stems/bars to one element so the serialized, damaged, and drawn scene
/// stays small.
pub struct BitmapRun {
    pub column: i32,
    pub width: i32,
    pub coverage: u8,
    pub top: i32,
    pub height: i32,
}
/// Clips on the scene grid because fractional-scale rounding can overhang an output's logical
/// bounds, causing the broker to reject the desktop.
pub fn push_device_run(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    rgba: [u8; 4],
) {
    let left = x.max(grid.device_x(grid.output.x));
    let top = y.max(grid.device_y(grid.output.y));
    let right = (x + width).min(grid.device_x(grid.output.right()));
    let bottom = (y + height).min(grid.device_y(grid.output.bottom()));
    if left >= right || top >= bottom {
        return;
    }
    let Some(rectangle) = scene_within(
        grid.device_rect(left, top, right - left, bottom - top),
        grid.output,
    ) else {
        return;
    };
    elements.push(SolidSceneElement {
        rectangle,
        rgba,
        pointer_opaque: false,
    });
}
pub fn scene_within(rectangle: SceneRect, bounds: Rect) -> Option<SceneRect> {
    let limit = SceneRect::from_logical(bounds);
    let left = i64::from(rectangle.x).max(i64::from(limit.x));
    let top = i64::from(rectangle.y).max(i64::from(limit.y));
    let right = rectangle.right().min(limit.right());
    let bottom = rectangle.bottom().min(limit.bottom());
    if left >= right || top >= bottom {
        return None;
    }
    Some(SceneRect {
        x: i32::try_from(left).ok()?,
        y: i32::try_from(top).ok()?,
        width: i32::try_from(right - left).ok()?,
        height: i32::try_from(bottom - top).ok()?,
    })
}
/// Pushes the parts of one rectangle that fall inside an output. Outputs are
/// laid out without overlap, so no part is pushed twice.
pub fn push_clipped(
    elements: &mut Vec<SolidSceneElement>,
    rectangle: Rect,
    rgba: [u8; 4],
    pointer_opaque: bool,
    outputs: &[Rect],
) {
    for (index, output) in outputs.iter().copied().enumerate() {
        if outputs[..index].contains(&output) {
            continue;
        }
        let x = rectangle.x.max(output.x);
        let y = rectangle.y.max(output.y);
        let right = rectangle.right().min(output.right());
        let bottom = rectangle.bottom().min(output.bottom());
        if x < right && y < bottom {
            push_solid(
                elements,
                Rect {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                },
                rgba,
                pointer_opaque,
            );
        }
    }
}
/// Pushes a box in whole logical pixels so controls keep a uniform size across displays; the broker
/// maps edges onto each display's device grid so adjacent boxes sharing a logical edge still share
/// a device edge.
pub fn push_solid(
    elements: &mut Vec<SolidSceneElement>,
    rectangle: Rect,
    rgba: [u8; 4],
    pointer_opaque: bool,
) {
    elements.push(SolidSceneElement {
        rectangle: SceneRect::from_logical(rectangle),
        rgba,
        pointer_opaque,
    });
}
