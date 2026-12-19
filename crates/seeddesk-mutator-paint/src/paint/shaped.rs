//! Draws shaped boxes (per-corner radii/cuts, gradients, inner borders, shadows/glows) for
//! non-Original skins using shared seeddesk_ui::appearance::skin::geometry math across both CPU
//! pixels and the GPU shader.

use super::gpu_scene;
use super::{
    blend_pixel, call, fill_device_span, Canvas, CanvasWork, Color, DeviceRect, Signature,
};
use seeddesk_ui::appearance::skin::geometry::Bounds;
use seeddesk_ui::appearance::skin::{Corner, Fill, Point, Shaped};
use seeddesk_ui::appearance::theme::Color as ThemeColor;
use seeddesk_ui::appearance::Ink;

pub fn draw_shaped(canvas: &mut Canvas<'_>, shaped: &Shaped, clip_top: i32, clip_bottom: i32) {
    canvas.with_default_ink(Ink::Fill, |canvas| {
        let scale = canvas.scale.max(f32::MIN_POSITIVE);
        let pixel = 1.0 / scale;
        let reach = shaped.reach(pixel);
        let (row_top, row_bottom) = (canvas.device(clip_top), canvas.device(clip_bottom));
        let bounds = DeviceRect::new(
            (reach.left * scale).floor() as i32,
            ((reach.top * scale).floor() as i32).max(row_top),
            (reach.right * scale).ceil() as i32,
            ((reach.bottom * scale).ceil() as i32).min(row_bottom),
        );
        if shaped
            .fill
            .solid()
            .is_some_and(|color| color.alpha() == u8::MAX)
        {
            let area = shaped.area;
            canvas.covers(DeviceRect::new(
                canvas.device(area.x),
                canvas.device(area.y).max(row_top),
                canvas.device(area.x + area.width),
                canvas.device(area.y + area.height).min(row_bottom),
            ));
        }
        if canvas.skip(bounds, signature(shaped, row_top, row_bottom)) {
            return;
        }
        let ink = canvas.ink_of(bounds);
        let clip = DeviceRect::new(0, row_top, canvas.device_width, row_bottom);
        let clip = clip.clamped(canvas.bounds());
        if let CanvasWork::Gpu(scene) = &mut canvas.work {
            scene.shape(device_shape(shaped, scale, bounds, clip, ink));
            return;
        }
        let bounds = bounds.clamped(canvas.bounds());
        let solid = solid_interior(shaped, scale);
        for y in bounds.top..bounds.bottom {
            let (mut x, end) = (bounds.left, bounds.right);
            // The rows inside the box's straight sides, far enough from every
            // corner and inside the edge, are its opaque fill alone: one span
            // each, as the window's own rounded rectangles lay theirs down.
            let interior = solid.filter(|(rect, _)| y >= rect.top && y < rect.bottom);
            while x < end {
                if let Some((rect, color)) = interior {
                    if x >= rect.left && x < rect.right {
                        fill_device_span(canvas, y, x, rect.right.min(end), color);
                        x = rect.right;
                        continue;
                    }
                }
                if canvas.paints(x, y) {
                    let point = Point::new((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
                    let [red, green, blue, alpha] = shaped.at(point, pixel);
                    let alpha = channel(alpha);
                    if alpha > 0 {
                        blend_pixel(
                            canvas,
                            x,
                            y,
                            Color(channel(red), channel(green), channel(blue)),
                            alpha,
                        );
                    }
                }
                x += 1;
            }
        }
    });
}

fn channel(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Returns the opaque solid-fill interior inset past all corners, border, and 1px smoothing margin;
/// returns None for gradients or translucent fills requiring per-pixel evaluation.
fn solid_interior(shaped: &Shaped, scale: f32) -> Option<(DeviceRect, Color)> {
    let color = shaped
        .fill
        .solid()
        .filter(|color| color.alpha() == u8::MAX)?;
    let corner = shaped
        .corners
        .0
        .iter()
        .map(|corner| corner.size())
        .fold(0.0_f32, f32::max);
    let edge = shaped.edge.map_or(0.0, |edge| edge.width.max(0.0));
    let inset = corner.max(edge) + 1.0;
    let bounds = Bounds::of(shaped.area);
    let rect = DeviceRect::new(
        ((bounds.left + inset) * scale).ceil() as i32,
        ((bounds.top + inset) * scale).ceil() as i32,
        ((bounds.right - inset) * scale).floor() as i32,
        ((bounds.bottom - inset) * scale).floor() as i32,
    );
    (!rect.is_empty()).then(|| (rect, Color::from_theme(color)))
}

fn hashed(signature: Signature, color: ThemeColor) -> Signature {
    signature.bytes(&color.to_rgba())
}

fn signature(shaped: &Shaped, row_top: i32, row_bottom: i32) -> u64 {
    let mut signature = Signature::of(call::SHAPED)
        .area(super::Area {
            x: shaped.area.x,
            y: shaped.area.y,
            width: shaped.area.width,
            height: shaped.area.height,
        })
        .i32(row_top)
        .i32(row_bottom)
        .bool(seeddesk_ui::appearance::high_contrast());
    for corner in shaped.corners.0 {
        signature = match corner {
            Corner::Square => signature.byte(0),
            Corner::Round(size) => signature.byte(1).f32(size),
            Corner::Cut(size) => signature.byte(2).f32(size),
            Corner::Scoop(size) => signature.byte(3).f32(size),
        };
    }
    signature = match shaped.fill {
        Fill::Solid(color) => hashed(signature.byte(0), color),
        Fill::Linear { from, to, colors } => hashed(
            hashed(signature.byte(1).f32s(&from).f32s(&to), colors[0]),
            colors[1],
        ),
        Fill::Radial {
            center,
            radius,
            colors,
        } => hashed(
            hashed(signature.byte(2).f32s(&center).f32(radius), colors[0]),
            colors[1],
        ),
    };
    signature = match shaped.edge {
        Some(edge) => hashed(signature.byte(1).f32(edge.width), edge.color),
        None => signature.byte(0),
    };
    signature = match shaped.glow {
        Some(glow) => hashed(
            signature
                .byte(1)
                .f32s(&glow.offset)
                .f32(glow.blur)
                .f32(glow.spread),
            glow.color,
        ),
        None => signature.byte(0),
    };
    signature.value()
}

/// A theme colour as the graphics card blends it: straight, after high
/// contrast moved it as `ink`.
fn device_color(color: ThemeColor, ink: Ink) -> [f32; 4] {
    let [red, green, blue] = color.rgb_channels();
    let shown = Color(red, green, blue).presented(ink);
    [
        f32::from(shown.0) / 255.0,
        f32::from(shown.1) / 255.0,
        f32::from(shown.2) / 255.0,
        f32::from(color.alpha()) / 255.0,
    ]
}

/// `shaped` in the device pixels the graphics card measures in: the same
/// measures at `scale` times the size, with one device pixel to smooth over.
fn device_shape(
    shaped: &Shaped,
    scale: f32,
    rect: DeviceRect,
    clip: DeviceRect,
    ink: Ink,
) -> gpu_scene::Shape {
    let bounds = Bounds::of(shaped.area);
    let corners = shaped.corners.0.map(|corner| match corner {
        Corner::Square => 0.0,
        Corner::Round(size) => size.max(0.0) * scale,
        Corner::Cut(size) => -size.max(0.0) * scale,
        Corner::Scoop(size) if size > 0.0 => -(size * scale + 65536.0),
        Corner::Scoop(_) => 0.0,
    });
    let (kind, colors, geometry) = match shaped.fill {
        Fill::Solid(color) => (0.0, [color, color], [0.0; 4]),
        Fill::Linear { from, to, colors } => (1.0, colors, [from[0], from[1], to[0], to[1]]),
        Fill::Radial {
            center,
            radius,
            colors,
        } => (2.0, colors, [center[0], center[1], radius, 0.0]),
    };
    let (edge, edge_width) = shaped.edge.map_or(([0.0; 4], 0.0), |edge| {
        (device_color(edge.color, ink), edge.width.max(0.0) * scale)
    });
    let (glow, glow_geometry) = shaped.glow.map_or(([0.0; 4], [0.0; 4]), |glow| {
        (
            device_color(glow.color, ink),
            [
                glow.offset[0] * scale,
                glow.offset[1] * scale,
                glow.blur.max(0.0) * scale,
                glow.spread * scale,
            ],
        )
    });
    gpu_scene::Shape {
        rect,
        clip,
        bounds: [
            bounds.left * scale,
            bounds.top * scale,
            bounds.right * scale,
            bounds.bottom * scale,
        ],
        corners,
        fill: [device_color(colors[0], ink), device_color(colors[1], ink)],
        gradient: geometry,
        options: [kind, edge_width, 0.0, 0.0],
        edge,
        glow,
        glow_geometry,
    }
}
