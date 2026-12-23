//! A barrier print in the room a window's title bar leaves beside its name: a fixed slit over
//! interlaced poses, so a window dragged sideways shows the print moving.
//!
//! What shows depends only on where the window stands in the session, never on time, so the
//! world keeps no state and never wakes: the host draws again whenever a window moves or its
//! title bar changes. A window's place is its slot's anchor, the window's top left corner on the
//! output being drawn, plus the output's own place, so a window standing across two displays
//! shows one print on both, and dragging it from one to the other moves the print on without a
//! jump.
//!
//! Between two registrations the slit exposes parts of two neighbouring poses. Each vertex
//! corresponds across poses, so the print blends the two poses vertex by vertex, which keeps
//! every edge sharp even where a part moves many pixels from one pose to the next.

#![no_std]

mod print;

use print::{Plate, HEIGHT, INKS, PITCH, PLATES, POINTS, POLYGONS, POSES, WIDTH};
use seeddesk_theme_sdk::{
    accessibility, chrome_slot, chrome_slot_count, emit_rect, set_idle, unpack_rgba_u32,
    viewport_origin, window_count, ChromeSlot, ChromeSlotKind, Group, PathStyle, Rect,
    VectorPathBuilder, MAX_SANDBOX_NODES, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
    MAX_SANDBOX_VECTOR_PATHS_PER_FRAME, MAX_SANDBOX_VECTOR_PATH_COMMANDS,
};

seeddesk_theme_sdk::trap_on_panic!();

// Each polygon is drawn once or in every pose, and every pose of it lies within the table.
const _: () = {
    let mut at = 0;
    while at < POLYGONS.len() {
        let polygon = POLYGONS[at];
        let bands = polygon.bands as i32;
        assert!(bands == 1 || bands == POSES);
        assert!(polygon.vertices >= 3);
        let end = polygon.start as usize + polygon.bands as usize * polygon.vertices as usize;
        assert!(end * 2 <= POINTS.len());
        at += 1;
    }
};

/// Commands one plate's path holds: a vertex each and a close per polygon.
const fn plate_commands(plate: &Plate) -> usize {
    let mut commands = 0;
    let mut at = plate.first as usize;
    while at < plate.end as usize {
        commands += POLYGONS[at].vertices as usize + 1;
        at += 1;
    }
    commands
}

/// The longest plate's commands, which every path has room for.
const PATH_COMMANDS: usize = {
    let mut most = 0;
    let mut at = 0;
    while at < PLATES.len() {
        let commands = plate_commands(&PLATES[at]);
        if commands > most {
            most = commands;
        }
        at += 1;
    }
    most
};
const _: () = assert!(PATH_COMMANDS <= MAX_SANDBOX_VECTOR_PATH_COMMANDS);

/// What one print costs the frame: its slot's group, the paper and a path per plate.
const PRINT_NODES: usize = 2 + PLATES.len();
const PRINT_PATHS: usize = PLATES.len();
const PRINT_COMMANDS: usize = {
    let mut commands = 0;
    let mut at = 0;
    while at < PLATES.len() {
        commands += plate_commands(&PLATES[at]);
        at += 1;
    }
    commands
};

/// The most prints one picture holds. They take at most half of every budget a frame has, so
/// the host can still draw each of them in two pieces, where another window cuts a title bar
/// in two, within the same budgets.
const MOST_PRINTS: usize = {
    let by_nodes = MAX_SANDBOX_NODES / 2 / PRINT_NODES;
    let by_paths = MAX_SANDBOX_VECTOR_PATHS_PER_FRAME / 2 / PRINT_PATHS;
    let by_commands = MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME / 2 / PRINT_COMMANDS;
    let mut most = by_nodes;
    if by_paths < most {
        most = by_paths;
    }
    if by_commands < most {
        most = by_commands;
    }
    most
};
const _: () = assert!(MOST_PRINTS >= 1);

/// The smallest room a print is drawn in; a narrower or flatter one shows nothing of it.
const LEAST_WIDTH: f32 = 16.0;
const LEAST_HEIGHT: f32 = 4.0;

/// Nothing to remember between steps, and nothing to wait for.
fn step() {
    set_idle();
}

fn render(_output_id: u32) {
    // A theme that may not see the windows is handed their title bars for nothing: every title
    // slot stands for a window it would be told of.
    if window_count() == 0 {
        return;
    }
    // The host leaves no print standing then, so drawing one would only spend fuel.
    let person = accessibility();
    if person.reduce_motion || person.high_contrast || person.screen_effects_off {
        return;
    }
    let origin = viewport_origin()[0];
    let mut path = VectorPathBuilder::<PATH_COMMANDS>::new();
    let mut drawn = 0;
    // The host hands slots in the order their chrome is composed, bottom to top: the titles
    // drawn last stand over the others, so they keep their prints first.
    for index in (0..chrome_slot_count()).rev() {
        if drawn == MOST_PRINTS {
            break;
        }
        let Ok(slot) = chrome_slot(index) else {
            continue;
        };
        if let Some(room) = room(&slot) {
            drawn += 1;
            if let Some(group) = slot.emit_group(1.0) {
                print(group, room, registration(origin, &slot), &mut path);
            }
        }
    }
}

/// The room of a title slot a print fits in.
fn room(slot: &ChromeSlot) -> Option<Rect> {
    let bounds = slot.bounds;
    let finite = [bounds.x, bounds.y, bounds.width, bounds.height]
        .iter()
        .all(|value| value.is_finite());
    (slot.kind == ChromeSlotKind::WindowTitleSpare
        && finite
        && bounds.width >= LEAST_WIDTH
        && bounds.height >= LEAST_HEIGHT)
        .then_some(bounds)
}

/// Where the window stands in the session, to the nearest logical pixel.
fn registration(origin: f32, slot: &ChromeSlot) -> i32 {
    let x = origin + slot.anchor.x;
    // Saturates far away, and is 0 for a number that is none.
    if x >= 0.0 {
        (x + 0.5) as i32
    } else {
        (x - 0.5) as i32
    }
}

/// The pose the slit shows most of at `registration`, the one it shows the rest of, and how
/// much of that one, for a polygon drawn in `bands` poses. It wraps at the cell boundary,
/// on displays left of the session's origin too.
fn poses(registration: i32, bands: u8) -> (usize, usize, f32) {
    let bands = i32::from(bands.max(1));
    let offset = registration.rem_euclid(PITCH * bands);
    let pose = offset / PITCH;
    let next = (pose + 1) % bands;
    let mix = (offset % PITCH) as f32 / PITCH as f32;
    (pose as usize, next as usize, mix)
}

/// Prints the paper and every plate in `group`, scaled from the drawing's field into `room`.
fn print(group: Group, room: Rect, registration: i32, path: &mut VectorPathBuilder<PATH_COMMANDS>) {
    if emit_rect(group, room, unpack_rgba_u32(INKS[0])).is_none() {
        return;
    }
    let scale = [room.width / WIDTH, room.height / HEIGHT];
    for plate in &PLATES {
        path.clear();
        for polygon in &POLYGONS[plate.first as usize..plate.end as usize] {
            let (pose, next, mix) = poses(registration, polygon.bands);
            let vertices = usize::from(polygon.vertices);
            let start = usize::from(polygon.start);
            for vertex in 0..vertices {
                let [a, b] = [pose, next].map(|pose| {
                    let at = (start + pose * vertices + vertex) * 2;
                    [f32::from(POINTS[at]), f32::from(POINTS[at + 1])]
                });
                let point = [
                    room.x + (a[0] + (b[0] - a[0]) * mix) * scale[0],
                    room.y + (a[1] + (b[1] - a[1]) * mix) * scale[1],
                ];
                if vertex == 0 {
                    path.move_to(point);
                } else {
                    path.line_to(point);
                }
            }
            path.close();
        }
        // Every polygon is clockwise and none crosses itself, so the non-zero rule fills each
        // exactly as the drawing does and those printed together as one.
        let style = PathStyle::filled(INKS[usize::from(plate.ink)]);
        if path.emit_in(group, &style).is_err() {
            return;
        }
    }
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
