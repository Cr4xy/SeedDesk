use crate::desktop_protocol::{scene_device_pixel, CursorSpan, SceneRect, SCENE_UNITS_PER_PIXEL};
use crate::model::{Point, Rect};

#[cfg(test)]
use crate::desktop_protocol::DesktopAppearance;

pub const BACKGROUND_RGBA: [u8; 4] = [31, 31, 31, 255];

/// An output's logical desktop rectangle, device pixel dimensions, and render scale. Shell art is
/// composed on the scene grid, so logical bounds select what belongs to the output while scale maps
/// each piece to device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputGrid {
    pub rectangle: Rect,
    pub device_width: i32,
    pub device_height: i32,
    pub scale_percent: u32,
}

impl OutputGrid {
    #[must_use]
    pub const fn unscaled(rectangle: Rect) -> Self {
        Self {
            rectangle,
            device_width: rectangle.width,
            device_height: rectangle.height,
            scale_percent: 100,
        }
    }

    /// The device pixel of this output a scene coordinate measured from the
    /// output's own origin lands on.
    #[must_use]
    pub fn device_pixel(self, units: i64) -> i64 {
        scene_device_pixel(units, self.scale_percent)
    }

    #[must_use]
    pub fn device_pixel_of_logical(self, logical: f64, origin: i32) -> i64 {
        let units = (logical - f64::from(origin)) * f64::from(SCENE_UNITS_PER_PIXEL);
        self.device_pixel(units.round() as i64)
    }
}

/// One rectangle in an output's own device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Map rectangle into grid's device pixels (or None if disjoint). Mapping both edges separately
/// prevents seams or double-paints on shared edges, and sub-pixel elements clamp to at least one
/// device pixel so visible runs are never lost.
#[must_use]
pub fn device_rect(rectangle: SceneRect, grid: OutputGrid) -> Option<DeviceRect> {
    if !rectangle.intersects(grid.rectangle) {
        return None;
    }
    let origin_x = i64::from(grid.rectangle.x) * i64::from(SCENE_UNITS_PER_PIXEL);
    let origin_y = i64::from(grid.rectangle.y) * i64::from(SCENE_UNITS_PER_PIXEL);
    let left = grid.device_pixel(i64::from(rectangle.x) - origin_x);
    let top = grid.device_pixel(i64::from(rectangle.y) - origin_y);
    let right = grid
        .device_pixel(rectangle.right() - origin_x)
        .max(left + 1);
    let bottom = grid
        .device_pixel(rectangle.bottom() - origin_y)
        .max(top + 1);
    Some(DeviceRect {
        x: i32::try_from(left).ok()?,
        y: i32::try_from(top).ok()?,
        width: i32::try_from(right - left).ok()?,
        height: i32::try_from(bottom - top).ok()?,
    })
}

/// One cursor span placed in an output's own device pixels and clipped to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub rgba: [u8; 4],
}

/// Place and clip cursor spans into grid's device pixels. Drawn only on the output containing
/// pointer (preventing double-paint on shared edges) and clipped strictly inside the output.
#[must_use]
pub fn cursor_rects(pointer: Point, grid: OutputGrid, cursor: &[CursorSpan]) -> Vec<CursorRect> {
    cursor
        .iter()
        .filter_map(|span| cursor_rect(pointer, grid, *span))
        .collect()
}

/// Return pointer's hotspot in grid's device pixels (None if off-output). Snapping to device pixels
/// rather than logical ones preserves the exact rasterized cursor silhouette.
#[must_use]
pub fn cursor_hotspot(pointer: Point, grid: OutputGrid) -> Option<(i64, i64)> {
    grid.rectangle.contains(pointer).then(|| {
        (
            grid.device_pixel_of_logical(pointer.x, grid.rectangle.x),
            grid.device_pixel_of_logical(pointer.y, grid.rectangle.y),
        )
    })
}

/// Return unclipped hotspot-relative (left, top, right, bottom) device-pixel edges for a cursor
/// span (None if zero-area), allowing displays to compose one invariant cursor image and move only
/// its hotspot.
#[must_use]
pub fn cursor_span_edges(grid: OutputGrid, span: CursorSpan) -> Option<(i64, i64, i64, i64)> {
    let left = grid.device_pixel(i64::from(span.dx));
    let top = grid.device_pixel(i64::from(span.dy));
    let right = grid.device_pixel(i64::from(span.dx) + i64::from(span.width));
    let bottom = grid.device_pixel(i64::from(span.dy) + i64::from(span.height));
    (left < right && top < bottom).then_some((left, top, right, bottom))
}

/// Place and clip one cursor span in grid's device pixels (None if off-output). Preserves caller's
/// per-span order for pairing with per-span render resources, unlike cursor_rects.
#[must_use]
pub fn cursor_rect(pointer: Point, grid: OutputGrid, span: CursorSpan) -> Option<CursorRect> {
    let (hotspot_x, hotspot_y) = cursor_hotspot(pointer, grid)?;
    let (left, top, right, bottom) = cursor_span_edges(grid, span)?;
    let right = (hotspot_x + right).min(i64::from(grid.device_width));
    let bottom = (hotspot_y + bottom).min(i64::from(grid.device_height));
    let x = (hotspot_x + left).max(0);
    let y = (hotspot_y + top).max(0);
    (x < right && y < bottom).then_some(CursorRect {
        x: x as i32,
        y: y as i32,
        width: (right - x) as i32,
        height: (bottom - y) as i32,
        rgba: span.rgba,
    })
}

/// A reference frame of the fallback appearance: the background color with the
/// default cursor composited over it at `pointer`.
#[must_use]
#[cfg(test)]
fn render_software(width: u32, height: u32, pointer: Point) -> Vec<u8> {
    let mut pixels = vec![0; width as usize * height as usize * 4];
    for pixel in pixels.as_chunks_mut::<4>().0 {
        *pixel = BACKGROUND_RGBA;
    }
    let output = OutputGrid::unscaled(Rect {
        x: 0,
        y: 0,
        width: i32::try_from(width).expect("test width fits i32"),
        height: i32::try_from(height).expect("test height fits i32"),
    });
    for rectangle in cursor_rects(pointer, output, &DesktopAppearance::default().cursor) {
        for y in rectangle.y..rectangle.y + rectangle.height {
            for x in rectangle.x..rectangle.x + rectangle.width {
                let offset = (y as usize * width as usize + x as usize) * 4;
                blend_premultiplied(&mut pixels[offset..offset + 4], rectangle.rgba);
            }
        }
    }
    pixels
}

/// Composites one premultiplied source over an opaque destination pixel.
#[cfg(test)]
fn blend_premultiplied(destination: &mut [u8], source: [u8; 4]) {
    let inverse = u16::from(255 - source[3]);
    for (channel, source) in destination.iter_mut().zip(source).take(3) {
        *channel = (u16::from(source) + (u16::from(*channel) * inverse + 127) / 255) as u8;
    }
    destination[3] = 255;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::{
        device_pixel_scene_units, MAX_DISPLAY_SCALE_PERCENT, MIN_DISPLAY_SCALE_PERCENT,
    };
    use proptest::prelude::*;
    use sha2::{Digest, Sha256};

    /// How coarsely these tests walk the render scale. The scale is continuous
    /// between its bounds, so a test samples it in quarter steps rather than
    /// checking every whole percent the broker would drive.
    const SCALE_SAMPLE_STEP: u32 = 25;

    #[test]
    fn exact_reference_frame_is_stable() {
        let frame = render_software(64, 48, Point { x: 10.0, y: 12.0 });
        let digest = crate::digest::hex(Sha256::digest(frame));
        assert_eq!(
            digest,
            "d01f23bb2d9511f7e1ec8763177c6126137aeecbc3d8df9f7569d354163ef147"
        );
    }

    #[test]
    fn moving_cursor_changes_frame() {
        assert_ne!(
            render_software(64, 48, Point { x: 10.0, y: 12.0 }),
            render_software(64, 48, Point { x: 11.0, y: 12.0 })
        );
    }

    #[test]
    fn background_is_dark_grey() {
        let frame = render_software(2, 2, Point { x: 20.0, y: 20.0 });
        assert!(frame
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == BACKGROUND_RGBA));
    }

    #[test]
    fn a_half_covered_cursor_span_blends_with_the_background() {
        let output = OutputGrid::unscaled(Rect {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        });
        let spans = [CursorSpan {
            dx: 0,
            dy: 0,
            width: SCENE_UNITS_PER_PIXEL,
            height: SCENE_UNITS_PER_PIXEL,
            // White at half coverage, premultiplied.
            rgba: [128, 128, 128, 128],
        }];
        let rectangle = cursor_rects(Point { x: 2.0, y: 3.0 }, output, &spans)[0];
        let mut pixel = BACKGROUND_RGBA;
        blend_premultiplied(&mut pixel, rectangle.rgba);
        assert!(
            pixel[..3]
                .iter()
                .all(|channel| (140..=150).contains(channel)),
            "a half-covered white span must land halfway to white, not on either side: {pixel:?}"
        );
    }

    /// Guards against scaled cursors drifting off their rasterized device-pixel grid across all
    /// broker render scales.
    #[test]
    fn a_device_pixel_survives_the_scene_grid_at_every_render_scale() {
        for scale_percent in (MIN_DISPLAY_SCALE_PERCENT..=MAX_DISPLAY_SCALE_PERCENT)
            .step_by(SCALE_SAMPLE_STEP as usize)
        {
            for device in -512i32..=512 {
                let units = device_pixel_scene_units(device, scale_percent);
                assert_eq!(
                    scene_device_pixel(i64::from(units), scale_percent),
                    i64::from(device),
                    "device pixel {device} at scale {scale_percent} left the scene grid"
                );
            }
        }
    }

    /// A run placed on device pixel `n` and one placed on `n + width` share an
    /// edge in device space, so anti-aliased art never opens a seam or paints
    /// a column twice.
    #[test]
    fn neighbouring_device_runs_stay_edge_to_edge() {
        for scale_percent in (MIN_DISPLAY_SCALE_PERCENT..=MAX_DISPLAY_SCALE_PERCENT)
            .step_by(SCALE_SAMPLE_STEP as usize)
        {
            let grid = OutputGrid {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                device_width: 1920,
                device_height: 1080,
                scale_percent,
            };
            for device in 0i32..256 {
                let left = i64::from(device_pixel_scene_units(device, scale_percent));
                let right = i64::from(device_pixel_scene_units(device + 1, scale_percent));
                assert_eq!(grid.device_pixel(left) + 1, grid.device_pixel(right));
            }
        }
    }

    seeddesk_proptest::proptest! {
        #[test]
        fn cursor_rectangles_never_escape_the_output(
            width in 1i32..4096,
            height in 1i32..2160,
            scale_step in 0u32..=12,
            x in -8192.0f64..8192.0,
            y in -8192.0f64..8192.0,
            dx in -262144i32..=262144,
            dy in -262144i32..=262144,
            span_width in 1i32..=262144,
            span_height in 1i32..=262144,
        ) {
            let scale_percent = MIN_DISPLAY_SCALE_PERCENT + scale_step * SCALE_SAMPLE_STEP;
            let output = OutputGrid {
                rectangle: Rect { x: 0, y: 0, width, height },
                device_width: width,
                device_height: height,
                scale_percent,
            };
            let spans = [CursorSpan {
                dx,
                dy,
                width: span_width,
                height: span_height,
                rgba: [242, 242, 242, 255],
            }];
            for rectangle in cursor_rects(Point { x, y }, output, &spans) {
                prop_assert!(rectangle.x >= 0);
                prop_assert!(rectangle.y >= 0);
                prop_assert!(rectangle.width > 0 && rectangle.height > 0);
                prop_assert!(rectangle.x + rectangle.width <= width);
                prop_assert!(rectangle.y + rectangle.height <= height);
            }
        }
    }
}
