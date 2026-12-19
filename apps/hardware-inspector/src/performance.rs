//! Offline, opt-in drawing workloads. Setup and glyph-cache warmup are outside
//! measurement. Scale multiplies device pixel area: 1/4/16 mean 100/200/400%.
//! Run with `python3 scripts/performance.py run --select hardware-inspector`.

use std::{hint::black_box, time::Instant};

use seeddesk_app_ui::performance;

use crate::{app, canvas::Canvas, geom::Rect, layout, paint};

fn render_scale() -> i32 {
    performance::scale().isqrt() as i32
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}

fn frame_workload(width: i32, height: i32) {
    let scale = render_scale();
    let (mut app, _scratch) = app::tests::app("performance-frame");
    app.resized(width, height);
    app.select(app.report.position("processor").expect("processor fixture"));
    let frame = layout::frame(&app);
    let targets = [frame.refresh, frame.gaps];
    let pixels = (width * height * scale * scale) as usize;
    let mut bytes = vec![0; pixels * 4];
    let mut next = 0;
    let mut draw = || {
        next ^= 1;
        let target = targets[next];
        assert!(app.pointer_moved(f64::from(target.x + 4), f64::from(target.centre_y())));
        paint::frame(
            &mut Canvas::new(&mut bytes, width * scale, height * scale, scale),
            &app,
        );
        // Exactly the raster stage used by Inspector::draw. A settled
        // appearance makes this a no-op, as it is for a steady-state live
        // hover.
        seeddesk_ui::appearance::dim_settling_pixels(&mut bytes);
        black_box(&bytes);
        u64::from(bytes[0])
    };
    draw();
    draw();
    performance::measure(&mut draw, pixels);

    // Keep individual deadline observations separate from the throughput
    // runner's batch averages. These are offline raster times, not presented
    // frames and not evidence of input-to-display latency.
    let budget_ns = 1_000_000_000_u64 / 144;
    let elapsed_ns: Vec<u64> = (0..256)
        .map(|_| {
            let start = Instant::now();
            black_box(draw());
            start.elapsed().as_nanos() as u64
        })
        .collect();
    let missed = elapsed_ns.iter().filter(|ns| **ns > budget_ns).count();
    let checksums = targets.map(|target| {
        app.pointer_moved(f64::from(target.x + 4), f64::from(target.centre_y()));
        paint::frame(
            &mut Canvas::new(&mut bytes, width * scale, height * scale, scale),
            &app,
        );
        checksum(&bytes)
    });
    println!(
        "HARDWARE_INSPECTOR_FRAMES {}",
        serde_json::json!({
            "logical_width": width, "logical_height": height, "scale": scale,
            "budget_ns": budget_ns, "frames": elapsed_ns.len(), "missed": missed,
            "elapsed_ns": elapsed_ns, "checksums": checksums,
        })
    );
    assert!(bytes.chunks_exact(4).all(|pixel| pixel[3] == 255));
}

#[test]
#[ignore = "opt-in performance workload"]
fn compact_frame() {
    frame_workload(960, 508);
}

#[test]
#[ignore = "opt-in performance workload"]
fn large_frame() {
    frame_workload(1920, 1016);
}

#[test]
#[ignore = "opt-in performance workload"]
fn fill() {
    let scale = render_scale();
    let (width, height) = (1920 * scale, 1016 * scale);
    let pixels = (width * height) as usize;
    let mut bytes = vec![0; pixels * 4];
    let mut colour = 0xff102030; // theme-ratchet: content
    performance::measure(
        || {
            colour ^= 0x00ffffff;
            let mut canvas = Canvas::new(&mut bytes, width, height, scale);
            canvas.clipped(Rect::new(1, 1, 1918, 1014), |canvas| {
                canvas.fill(Rect::new(-10, -10, 1940, 1036), colour);
            });
            black_box(&bytes);
            u64::from(colour)
        },
        (1918 * 1014 * scale * scale) as usize,
    );
    let canvas = Canvas::new(&mut bytes, width, height, scale);
    assert_eq!(canvas.pixel(0, 0), 0);
    assert_eq!(canvas.pixel(scale, scale), colour);
    assert_eq!(canvas.pixel(width - 1, height - 1), 0);
}
