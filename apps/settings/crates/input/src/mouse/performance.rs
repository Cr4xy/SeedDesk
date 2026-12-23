//! Opt-in CPU paint costs of the mouse page. These exclude Wayland
//! submission and presentation, and the window around the page.
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_ui::performance;

use super::{fixture, layout, paint};

fn measure(partial: bool) {
    // Scale 4 is a 3840x2160 buffer at 200% desktop scaling.
    let sides = (performance::scale() as f64).sqrt();
    let mut app = fixture::app(fixture::many_devices(5));
    app.resized((960.0 * sides) as i32, (540.0 * sides) as i32);
    app.text.set_scale(2);
    let (width, height) = (app.width * 2, app.height * 2);
    let mut bytes = vec![0; (width * height * 4) as usize];
    // The pad is the last of the settings, below what a box this low shows at first.
    app.scroll_settings(isize::MAX);
    let pad = layout::compute(&app).practice.pad;
    for step in 0..64 {
        app.pointer_moved(
            f64::from(pad.x + 10 + step * 3),
            f64::from(pad.y + 10 + step % 20),
            step as u32 * 8,
        );
    }
    let damage = app
        .motion_damage(f64::from(pad.x + 10), f64::from(pad.y + 10), 512)
        .box_in(layout::compute(&app).window)
        .unwrap();
    paint::frame(&mut Canvas::new(&mut bytes, width, height, 2), &app);
    performance::measure(
        || {
            let mut canvas = if partial {
                Canvas::damaged(&mut bytes, width, height, 2, damage)
            } else {
                Canvas::new(&mut bytes, width, height, 2)
            };
            paint::frame(&mut canvas, &app);
            u64::from(canvas.pixel(pad.x * 2, pad.y * 2))
        },
        (width * height) as usize,
    );
}

pub fn full_frame() {
    measure(false);
}

pub fn pointer_motion() {
    measure(true);
}
