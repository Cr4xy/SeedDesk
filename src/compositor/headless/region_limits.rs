//! What the broker does with a program that states more than any real one
//! would: a `wl_region` of thousands of rectangles, an opaque region the
//! renderer would have to cut into ever more pieces, a confinement region the
//! mouse thread would have to scan on every motion, and damage piled up over
//! commits that bring no new picture.
//!
//! Each limit keeps the work the dispatch thread and the mouse thread do for
//! one request bounded, so one program cannot stall the session. Past a limit
//! the request is ignored or answered with a safe fallback — no opaque region,
//! the previous input region, no hold on the pointer, the whole buffer redrawn
//! — and the program stays connected. Below it everything behaves as before.

use super::probe::*;
use super::*;
use crate::compositor::windows::POINTER_REGION_RECTS;
use ::wayland_client::protocol::{wl_region, wl_surface};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle as SmithayRectangle};
use smithay::wayland::compositor::{
    self, full_damage, RectangleKind, SurfaceAttributes, MAX_REGION_RECTS, MAX_SURFACE_DAMAGE_RECTS,
};
use smithay_client_toolkit::reexports::protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
    zwp_pointer_constraints_v1::Lifetime,
};
use std::sync::{Arc, Mutex};

const DESKTOP: (u16, u16) = (1280, 800);
const WINDOW: (i32, i32) = (400, 300);

/// How many requests a scenario sends between round trips, so that a region
/// of thousands of rectangles never fills the connection's buffers.
const BATCH: usize = 512;

fn start() -> HeadlessSession {
    HeadlessSession::start_single("Virtual-1", DESKTOP.0, DESKTOP.1)
}

struct ProbeRegion;

probe_dispatch!(wl_region::WlRegion, ProbeRegion => |_, _, _, _| {});

#[derive(Clone, Default)]
struct Confinement(Arc<Mutex<Vec<bool>>>);

impl Confinement {
    fn said(&self) -> Vec<bool> {
        self.0.lock().unwrap().clone()
    }
}

probe_dispatch!(ZwpConfinedPointerV1, Confinement => |_, _, event, confinement| {
    let held = match event {
        zwp_confined_pointer_v1::Event::Confined => true,
        zwp_confined_pointer_v1::Event::Unconfined => false,
        _ => return,
    };
    confinement.0.lock().unwrap().push(held);
});

fn build_region(
    session: &mut HeadlessSession,
    probe: &mut Probe,
    rectangles: impl IntoIterator<Item = (i32, i32, i32, i32)>,
) -> wl_region::WlRegion {
    let region = probe
        .wl_compositor()
        .create_region(&probe.handle(), ProbeRegion);
    for (index, (x, y, width, height)) in rectangles.into_iter().enumerate() {
        region.add(x, y, width, height);
        if index % BATCH == BATCH - 1 {
            session.roundtrip(probe);
        }
    }
    session.roundtrip(probe);
    region
}

/// `count` one-pixel rectangles two pixels apart along the window's rows, so
/// no two of them touch and none can be merged.
fn scattered(count: usize) -> impl Iterator<Item = (i32, i32, i32, i32)> {
    let per_row = usize::try_from(WINDOW.0 / 2).unwrap();
    (0..count).map(move |index| {
        let column = i32::try_from(index % per_row).unwrap();
        let row = i32::try_from(index / per_row).unwrap();
        (column * 2, row * 2, 1, 1)
    })
}

fn committed<T>(surface: &WlSurface, read: impl FnOnce(&mut SurfaceAttributes) -> T) -> T {
    compositor::with_states(surface, |states| {
        read(states.cached_state.get::<SurfaceAttributes>().current())
    })
}

fn pending<T>(surface: &WlSurface, read: impl FnOnce(&mut SurfaceAttributes) -> T) -> T {
    compositor::with_states(surface, |states| {
        read(states.cached_state.get::<SurfaceAttributes>().pending())
    })
}

fn input_rectangles(surface: &WlSurface) -> Option<Vec<(i32, i32, i32, i32)>> {
    committed(surface, |state| {
        state.input_region.as_ref().map(|region| {
            region
                .rects
                .iter()
                .map(|(kind, rectangle)| {
                    assert!(matches!(kind, RectangleKind::Add));
                    (
                        rectangle.loc.x,
                        rectangle.loc.y,
                        rectangle.size.w,
                        rectangle.size.h,
                    )
                })
                .collect()
        })
    })
}

fn opaque_pieces(surface: &WlSurface) -> Option<Vec<SmithayRectangle<i32, Logical>>> {
    with_renderer_surface_state(surface, |state| state.opaque_regions().map(<[_]>::to_vec))
        .flatten()
}

fn assert_connected(session: &mut HeadlessSession, probe: &mut Probe, title: &str) {
    // A round trip panics on a protocol error, and the window would be gone
    // with a disconnected client.
    session.roundtrip(probe);
    let _ = session.window_id(title);
}

/// Overflowed `wl_region` clears the opaque region to none, while `set_input_region` ignores it and
/// preserves the prior input region; at-limit regions stay intact.
#[test]
fn an_overflowed_region_is_neither_opaque_nor_an_input_region() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("shaped", 1));
    let window = probe.create_window(&mut session, "Shaped", WINDOW, None);
    let surface = probe.window_surface(window);
    let server = session.window_surface("Shaped");

    let input = build_region(&mut session, &mut probe, [(0, 0, 100, 100)]);
    let opaque = build_region(&mut session, &mut probe, [(0, 0, 50, 40)]);
    surface.set_input_region(Some(&input));
    surface.set_opaque_region(Some(&opaque));
    probe.draw(&mut session, window);
    assert_eq!(input_rectangles(&server), Some(vec![(0, 0, 100, 100)]));
    assert_eq!(
        opaque_pieces(&server),
        Some(vec![SmithayRectangle::new((0, 0).into(), (50, 40).into())]),
        "a small opaque region is not drawn as before"
    );

    let overflowed = build_region(&mut session, &mut probe, scattered(MAX_REGION_RECTS + 1));
    surface.set_opaque_region(Some(&overflowed));
    surface.set_input_region(Some(&overflowed));
    probe.draw(&mut session, window);
    assert_connected(&mut session, &mut probe, "Shaped");
    assert!(
        committed(&server, |state| state.opaque_region.is_none()),
        "an overflowed region became the opaque region"
    );
    assert_eq!(opaque_pieces(&server), None);
    assert_eq!(
        input_rectangles(&server),
        Some(vec![(0, 0, 100, 100)]),
        "an overflowed region replaced the input region"
    );

    let largest = build_region(&mut session, &mut probe, scattered(MAX_REGION_RECTS));
    surface.set_input_region(Some(&largest));
    probe.draw(&mut session, window);
    assert_eq!(
        input_rectangles(&server).map(|rectangles| rectangles.len()),
        Some(MAX_REGION_RECTS),
        "a region at the limit was not taken whole"
    );
    assert_connected(&mut session, &mut probe, "Shaped");
}

/// Guards both opaque-region fold limits: exceeding the input count or the post-fold disjoint piece
/// count leaves the surface non-opaque.
#[test]
fn an_opaque_region_past_the_fold_limit_is_not_opaque() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("folded", 1));
    let window = probe.create_window(&mut session, "Folded", WINDOW, None);
    let surface = probe.window_surface(window);
    let server = session.window_surface("Folded");
    // The renderer's fold limit, which is not public.
    let fold_limit = 256;

    let at_limit = build_region(&mut session, &mut probe, scattered(fold_limit));
    surface.set_opaque_region(Some(&at_limit));
    probe.draw(&mut session, window);
    assert_eq!(
        opaque_pieces(&server).map(|pieces| pieces.len()),
        Some(fold_limit),
        "a region at the fold limit is not folded as before"
    );

    let past_limit = build_region(&mut session, &mut probe, scattered(fold_limit + 1));
    surface.set_opaque_region(Some(&past_limit));
    probe.draw(&mut session, window);
    assert_eq!(
        committed(&server, |state| state
            .opaque_region
            .as_ref()
            .map(|r| r.rects.len())),
        Some(fold_limit + 1),
        "the region itself is within the wl_region limit and is kept"
    );
    assert_eq!(
        opaque_pieces(&server),
        None,
        "a region past the fold limit was folded"
    );

    // Few rectangles that cut each other into a grid: the whole window, then
    // thin strips taken out of it both ways.
    let grid = probe
        .wl_compositor()
        .create_region(&probe.handle(), ProbeRegion);
    grid.add(0, 0, WINDOW.0, WINDOW.1);
    for strip in 0..40 {
        grid.subtract(strip * 8 + 4, 0, 1, WINDOW.1);
        grid.subtract(0, strip * 6 + 3, WINDOW.0, 1);
    }
    surface.set_opaque_region(Some(&grid));
    probe.draw(&mut session, window);
    assert_eq!(
        opaque_pieces(&server),
        None,
        "a fold that cuts into more pieces than its limit was kept"
    );

    let whole = build_region(&mut session, &mut probe, [(0, 0, WINDOW.0, WINDOW.1)]);
    surface.set_opaque_region(Some(&whole));
    probe.draw(&mut session, window);
    assert_eq!(
        opaque_pieces(&server),
        Some(vec![SmithayRectangle::new((0, 0).into(), WINDOW.into())]),
        "an ordinary opaque region after a refused one is not folded as before"
    );
    assert_connected(&mut session, &mut probe, "Folded");
}

/// Guards bounded surface damage: flooding damage in one commit or across bufferless commits
/// collapses to full-buffer damage on the next buffer while keeping the list bounded.
#[test]
fn a_damage_flood_collapses_to_the_whole_buffer() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("painter", 1));
    let window = probe.create_window(&mut session, "Painter", WINDOW, None);
    let surface = probe.window_surface(window);
    let server = session.window_surface("Painter");
    let pixels = vec![0_u8; usize::try_from(WINDOW.0 * WINDOW.1 * 4).unwrap()];
    let renderer_commit = |surface: &WlSurface| {
        with_renderer_surface_state(surface, |state| state.current_commit()).unwrap()
    };
    let damage_since = |surface: &WlSurface, commit| {
        let mut damage = with_renderer_surface_state(surface, |state| {
            state
                .damage_since(Some(commit))
                .iter()
                .map(|rectangle| {
                    (
                        rectangle.loc.x,
                        rectangle.loc.y,
                        rectangle.size.w,
                        rectangle.size.h,
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap();
        damage.sort_unstable();
        damage
    };
    let whole_buffer = vec![(0, 0, WINDOW.0, WINDOW.1)];

    let before = renderer_commit(&server);
    probe.draw_rgba_damage(
        &mut session,
        window,
        &pixels,
        &[
            Rect {
                x: 1,
                y: 1,
                width: 10,
                height: 10,
            },
            Rect {
                x: 50,
                y: 60,
                width: 5,
                height: 5,
            },
        ],
    );
    assert_eq!(
        damage_since(&server, before),
        vec![(1, 1, 10, 10), (50, 60, 5, 5)],
        "ordinary damage is not kept as stated"
    );

    let redraw = |session: &mut HeadlessSession, probe: &mut Probe| {
        probe.draw_rgba_damage(
            session,
            window,
            &pixels,
            &[Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }],
        );
    };

    // Accumulates bufferless commits each below the limit until the combined committed damage list
    // crosses the limit and collapses.
    for round in 0..8 {
        for index in 0..200 {
            surface.damage_buffer(index, round, 1, 1);
        }
        surface.commit();
        session.roundtrip(&mut probe);
        let stored = committed(&server, |state| state.damage.len());
        if round == 0 {
            assert_eq!(stored, 200, "damage below the limit is not kept as stated");
        }
        assert!(
            stored <= MAX_SURFACE_DAMAGE_RECTS,
            "{stored} damage rectangles piled up over commits without a buffer"
        );
    }
    assert!(
        committed(&server, |state| state.damage == [full_damage()]),
        "damage piled up over commits did not collapse to the whole buffer"
    );
    let flooded = renderer_commit(&server);
    redraw(&mut session, &mut probe);
    assert_eq!(damage_since(&server, flooded), whole_buffer);
    assert!(
        committed(&server, |state| state.damage.is_empty()),
        "the buffer did not take the waiting damage"
    );

    for index in 0..MAX_SURFACE_DAMAGE_RECTS + 1 {
        let index = i32::try_from(index).unwrap();
        surface.damage_buffer(index % WINDOW.0, index / WINDOW.0, 1, 1);
    }
    surface.commit();
    session.roundtrip(&mut probe);
    assert!(
        committed(&server, |state| state.damage == [full_damage()]),
        "a damage flood in one commit did not collapse to the whole buffer"
    );
    let flooded = renderer_commit(&server);
    redraw(&mut session, &mut probe);
    assert_eq!(damage_since(&server, flooded), whole_buffer);

    let after = renderer_commit(&server);
    probe.draw_rgba_damage(
        &mut session,
        window,
        &pixels,
        &[Rect {
            x: 7,
            y: 8,
            width: 9,
            height: 10,
        }],
    );
    assert_eq!(damage_since(&server, after), vec![(7, 8, 9, 10)]);
    assert_connected(&mut session, &mut probe, "Painter");
}

/// DoS guard: `wl_surface.damage` and `damage_buffer` bound pending lists before any commit,
/// collapsing to full-buffer damage once exceeded.
#[test]
fn pending_damage_collapses_at_the_limit_before_any_commit() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("uncommitted", 1));
    let window = probe.create_window(&mut session, "Uncommitted", WINDOW, None);
    let surface = probe.window_surface(window);
    let server = session.window_surface("Uncommitted");

    for in_buffer_coordinates in [false, true] {
        let damage = |index: usize| {
            let index = i32::try_from(index).unwrap();
            let (x, y) = (index % WINDOW.0, index / WINDOW.0);
            if in_buffer_coordinates {
                surface.damage_buffer(x, y, 1, 1);
            } else {
                surface.damage(x, y, 1, 1);
            }
        };
        assert!(pending(&server, |state| state.damage.is_empty()));
        for index in 0..MAX_SURFACE_DAMAGE_RECTS {
            damage(index);
        }
        session.roundtrip(&mut probe);
        assert_eq!(
            pending(&server, |state| state.damage.len()),
            MAX_SURFACE_DAMAGE_RECTS,
            "damage up to the limit is not kept as stated"
        );
        damage(MAX_SURFACE_DAMAGE_RECTS);
        session.roundtrip(&mut probe);
        assert!(
            pending(&server, |state| state.damage == [full_damage()]),
            "uncommitted damage past the limit did not collapse to the whole buffer"
        );
        for index in 0..BATCH {
            damage(index);
        }
        session.roundtrip(&mut probe);
        assert!(
            pending(&server, |state| state.damage == [full_damage()]),
            "damage after the collapse was stored"
        );
        probe.draw(&mut session, window);
        assert_connected(&mut session, &mut probe, "Uncommitted");
    }
}

/// Lets the desktop settle who holds the pointer: the ask is delivered, and
/// the pointer moves within the window so the hold is worked out again.
fn settle_hold(session: &mut HeadlessSession, probe: &mut Probe) {
    session.roundtrip(probe);
    session.settle();
    session.move_pointer_by(1.0, 0.0);
    session.roundtrip(probe);
}

fn confine(
    session: &mut HeadlessSession,
    probe: &mut Probe,
    surface: &wl_surface::WlSurface,
    region: &wl_region::WlRegion,
) -> (ZwpConfinedPointerV1, Confinement) {
    let confinement = Confinement::default();
    let (constraints, pointer) = probe.pointer_constraints();
    let confined = constraints.confine_pointer(
        surface,
        pointer,
        Some(region),
        Lifetime::Persistent,
        &probe.handle(),
        confinement.clone(),
    );
    surface.commit();
    settle_hold(session, probe);
    (confined, confinement)
}

/// Guards both `wl_region` and mouse-thread scan limits on pointer confinement: oversized regions
/// are never granted, and updating an active confinement to one is ignored.
#[test]
fn a_confinement_on_an_oversized_region_is_never_granted() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("confining", 1));
    let window = probe.create_window(&mut session, "Confining", WINDOW, None);
    let surface = probe.window_surface(window);
    let rectangle = session.client_rectangle(session.window_id("Confining"));
    session.click(crate::model::Point {
        x: f64::from(rectangle.x) + 100.0,
        y: f64::from(rectangle.y) + 100.0,
    });
    session.roundtrip(&mut probe);

    // Each region starts with the whole window, so the pointer stands in it.
    let covering =
        |count: usize| std::iter::once((0, 0, WINDOW.0, WINDOW.1)).chain(scattered(count - 1));

    for count in [MAX_REGION_RECTS + 1, POINTER_REGION_RECTS + 1] {
        let region = build_region(&mut session, &mut probe, covering(count));
        let (confined, confinement) = confine(&mut session, &mut probe, &surface, &region);
        assert_eq!(
            confinement.said(),
            Vec::<bool>::new(),
            "a confinement on {count} rectangles was granted"
        );
        confined.destroy();
        region.destroy();
        assert_connected(&mut session, &mut probe, "Confining");
    }

    let region = build_region(&mut session, &mut probe, covering(1));
    let (confined, confinement) = confine(&mut session, &mut probe, &surface, &region);
    assert_eq!(
        confinement.said(),
        vec![true],
        "an ordinary confinement was not granted"
    );

    let overflowed = build_region(&mut session, &mut probe, covering(MAX_REGION_RECTS + 1));
    confined.set_region(Some(&overflowed));
    surface.commit();
    settle_hold(&mut session, &mut probe);
    assert_eq!(
        confinement.said(),
        vec![true],
        "changing a confinement to an overflowed region did not keep its region"
    );
    assert_connected(&mut session, &mut probe, "Confining");
}
