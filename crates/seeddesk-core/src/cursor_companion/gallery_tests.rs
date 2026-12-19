//! Every look the companion is drawn in stays inside the reach its drawing
//! is cut to. With `SEEDDESK_APP_FRAME_DIR` set, the looks are also kept as a
//! picture, at their real size and four times enlarged without smoothing.

use super::art::{self, Density, Look, REACH};
use super::raster::{Canvas, DeviceRun, Shape};

/// SeedDesk's default arrow, in logical pixels from its tip, as the desktop
/// draws it; only for the picture.
const ARROW: [[f64; 2]; 7] = [
    [0.0, 0.0],
    [12.6, 12.6],
    [7.6, 13.4],
    [11.4, 21.8],
    [8.2, 23.3],
    [4.4, 15.0],
    [0.0, 19.0],
];

fn looks() -> Vec<(&'static str, Look)> {
    vec![
        ("neutral", Look::neutral()),
        ("happy", Look::happy()),
        ("chase", Look::chase()),
        ("curious", Look::curious()),
        ("sleepy", Look::sleepy()),
        ("asleep", Look::asleep()),
        ("lie", Look::lie()),
        ("dizzy", Look::dizzy()),
        ("pounce", Look::pounce()),
        ("hop", Look::hop()),
    ]
}

fn side_looks() -> Vec<(&'static str, Look)> {
    vec![
        ("sit", Look::sit()),
        ("sit_land", Look::sit_land()),
        ("sit_look", Look::sit_look()),
        ("sit_swing", Look::sit_swing()),
        ("sit_doze", Look::sit_doze()),
    ]
}

fn reaches(runs: &[DeviceRun], density: Density) -> bool {
    let device = |logical: i32| (f64::from(logical) * density.factor).round() as i32;
    runs.iter().all(|run| {
        run.x >= device(REACH[0])
            && run.x + run.width <= device(REACH[2])
            && run.y >= device(REACH[1])
            && run.y < device(REACH[3])
    })
}

#[test]
fn every_look_is_drawn_inside_its_reach() {
    for (size, scale) in [(100, 100), (150, 100), (100, 200), (150, 125)] {
        let density = Density::of(size, scale);
        for (name, look) in looks() {
            for mirror in [false, true] {
                let runs = art::draw(&look, density, mirror);
                assert!(!runs.is_empty(), "{name}");
                assert!(reaches(&runs, density), "{name} at {size}/{scale}");
            }
        }
        for (name, look) in side_looks() {
            let (behind, front) = art::draw_side(&look, density);
            assert!(!behind.is_empty() && !front.is_empty(), "{name}");
            assert!(
                reaches(&behind, density) && reaches(&front, density),
                "{name}"
            );
        }
    }
    keep_gallery();
}

/// One cell of the picture: its runs drawn over a background at `origin`.
fn lay(pixels: &mut [u8], width: usize, origin: [i32; 2], runs: &[DeviceRun]) {
    for run in runs {
        let y = origin[1] + run.y;
        for x in origin[0] + run.x..origin[0] + run.x + run.width {
            if x < 0 || y < 0 || x as usize >= width || y as usize >= pixels.len() / 4 / width {
                continue;
            }
            let index = (y as usize * width + x as usize) * 4;
            let keep = 255 - u32::from(run.rgba[3]);
            for channel in 0..3 {
                pixels[index + channel] = (u32::from(run.rgba[channel])
                    + u32::from(pixels[index + channel]) * keep / 255)
                    as u8;
            }
        }
    }
}

fn arrow_runs(density: Density) -> Vec<DeviceRun> {
    let mut canvas = Canvas::new(-4, -4, 40, 40);
    let factor = density.factor;
    let points = ARROW
        .iter()
        .map(|point| [point[0] * factor, point[1] * factor])
        .collect::<Vec<_>>();
    canvas.paint_group(
        &[(Shape::Polygon(points), [0, 0, 0, 255])],
        [242, 242, 242, 255],
        1.25 * factor,
    );
    canvas.runs(false)
}

fn keep_gallery() {
    if let Some(directory) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") {
        write_gallery(std::path::Path::new(&directory));
    }
}

fn write_gallery(directory: &std::path::Path) {
    std::fs::create_dir_all(directory).unwrap();
    for (label, size, scale) in [
        ("companion-100", 100, 100),
        ("companion-150", 150, 100),
        ("companion-hidpi", 100, 200),
    ] {
        let density = Density::of(size, scale);
        let cell = (f64::from(80) * density.factor) as usize;
        let columns = looks().len() + side_looks().len();
        let (width, height) = (cell * columns, cell * 2);
        let mut pixels = Vec::with_capacity(width * height * 4);
        for row in 0..height {
            let shade = if row < cell {
                [0x1f, 0x1f, 0x1f, 255]
            } else {
                [0xff, 0xff, 0xff, 255]
            };
            for _ in 0..width {
                pixels.extend_from_slice(&shade);
            }
        }
        let feet = |column: usize, band: usize| {
            [
                (column * cell + cell / 2) as i32,
                (band * cell) as i32 + (f64::from(56) * density.factor) as i32,
            ]
        };
        for band in 0..2 {
            for (column, (_, look)) in looks().into_iter().enumerate() {
                lay(
                    &mut pixels,
                    width,
                    feet(column, band),
                    &art::draw(&look, density, false),
                );
            }
            for (index, (_, look)) in side_looks().into_iter().enumerate() {
                let column = looks().len() + index;
                let tip = [
                    (column * cell) as i32 + (f64::from(20) * density.factor) as i32,
                    (band * cell) as i32 + (f64::from(40) * density.factor) as i32,
                ];
                let seat = [
                    tip[0] + (12.0 * density.factor).round() as i32,
                    tip[1] + (10.0 * density.factor).round() as i32,
                ];
                let (behind, front) = art::draw_side(&look, density);
                lay(&mut pixels, width, seat, &behind);
                lay(&mut pixels, width, tip, &arrow_runs(density));
                lay(&mut pixels, width, seat, &front);
            }
        }
        let png = crate::png::encode_rgba(width as u32, height as u32, &pixels).unwrap();
        seeddesk_atomic_file::write(directory.join(format!("{label}.png")), png).unwrap();
        let zoom = 4;
        let mut large = Vec::with_capacity(pixels.len() * zoom * zoom);
        for row in 0..height * zoom {
            for column in 0..width * zoom {
                let index = ((row / zoom) * width + column / zoom) * 4;
                large.extend_from_slice(&pixels[index..index + 4]);
            }
        }
        let png =
            crate::png::encode_rgba((width * zoom) as u32, (height * zoom) as u32, &large).unwrap();
        seeddesk_atomic_file::write(directory.join(format!("{label}-zoom.png")), png).unwrap();
    }
}
