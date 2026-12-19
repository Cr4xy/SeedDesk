use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rehome_displays, AppearanceGuard,
};
use fit::Cell::{Hole, Joint, Stud};
use seeddesk_core::desktop_protocol::validate_migration;
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use theme_access::Operation::ReactToWindows;

fn area(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn spec() -> Inlay {
    theme::named("marquetry").unwrap().inlay.unwrap()
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("marquetry", |_| {})
    } else {
        AppearanceGuard::theme("marquetry", |_| {})
    };
    base.with_cleanup(|| {
        discard();
        retained_scene::reset_session();
        shown_text::reset();
        reset_portal_indicators();
        invalidate_scene_refresh_cache();
    })
}

fn grant(state: &mut DesktopState) {
    theme_access::grant_for_test(state, &[ReactToWindows]);
}

/// Count the best packing by deleting the first square on its own or
/// paired with each neighbour still present. Independent of colouring.
fn exact(mask: u32, w: usize) -> usize {
    if mask == 0 {
        return 0;
    }
    let i = mask.trailing_zeros() as usize;
    let rest = mask ^ (1 << i);
    let mut best = exact(rest, w);
    if i % w + 1 < w && rest & (1 << (i + 1)) != 0 {
        best = best.max(1 + exact(rest ^ (1 << (i + 1)), w));
    }
    if rest & (1 << (i + w)) != 0 {
        best = best.max(1 + exact(rest ^ (1 << (i + w)), w));
    }
    best
}

fn inventory(b: &Board, walls: &[Rect]) -> (usize, usize) {
    let mut pairs = 0;
    let mut studs = 0;
    let g = b.grid;
    let mut free = 0;
    for (i, &cell) in b.cells.iter().enumerate() {
        let r = g.cell(i);
        assert_eq!(
            cell == Hole,
            walls.iter().any(|w| w.x < r.right()
                && w.y < r.bottom()
                && w.right() > r.x
                && w.bottom() > r.y)
        );
        match cell {
            Hole => continue,
            Joint(j) => {
                assert_eq!(b.cells[j], Joint(i));
                assert_eq!(
                    (i / g.cols).abs_diff(j / g.cols) + (i % g.cols).abs_diff(j % g.cols),
                    1
                );
                pairs += usize::from(i < j);
            }
            Stud => studs += 1,
        }
        free += 1;
    }
    assert_eq!(free, 2 * pairs + studs);
    (pairs, studs)
}

#[test]
fn all_holes_in_small_boards_match_exhaustive_packings_even_after_edits() {
    for prefer in [Preference::Rows, Preference::Columns, Preference::Basket] {
        let s = Inlay { prefer, ..spec() };
        let g = Grid::new(area(-140, 30, 4 * 112 + 24, 3 * 112 + 24), s).unwrap();
        let mut board = Board::new(g, &[]);
        for n in 0..4096 {
            let mask = n ^ (n >> 1);
            let walls: Vec<_> = (0..12)
                .filter(|&i| mask & (1 << i) == 0)
                .map(|i| g.cell(i))
                .collect();
            let count = exact(mask, 4);
            assert_eq!(inventory(&Board::new(g, &walls), &walls).0, count);
            let now = u64::from(n) * 6_000_000;
            board.advance(now, &walls, s);
            board.advance(now + 4_800_000, &walls, s);
            assert!(board.current().is_none());
            assert_eq!(inventory(&board, &walls).0, count, "{prefer:?} {mask:b}");
        }
    }
}

fn bridge(s: Inlay) -> (Board, Vec<Rect>) {
    let g = Grid::new(
        area(0, 0, 14 * i32::from(s.cut) + 24, i32::from(s.cut) + 24),
        s,
    )
    .unwrap();
    let closed = vec![g.cell(5), g.cell(6)];
    let mut walls = closed.clone();
    walls.extend([g.cell(0), g.cell(13)]);
    let mut b = Board::new(g, &walls);
    b.advance(1, &closed, s);
    assert_eq!(inventory(&b, &closed), (5, 2));
    assert_eq!((b.cells[0], b.cells[13]), (Stud, Stud));
    (b, closed)
}

#[test]
fn a_bridge_moves_remote_joints_in_order_and_interrupts_at_the_current_seat() {
    let s = spec();
    let (mut b, closed) = bridge(s);
    b.advance(10, &[], s);
    assert_eq!(b.path.len(), 7);
    for (i, movement) in b.path.iter().enumerate() {
        assert_eq!((movement.gap, movement.pin), (i * 2, i * 2 + 1));
    }
    let step = u64::from(s.step_ms) * 1000;
    let mut sparse = b.clone();
    for i in 1..=7 {
        b.advance(10 + i * step, &[], s);
        assert_eq!(inventory(&b, &[]), if i == 7 { (7, 0) } else { (6, 2) });
        if i < 7 {
            assert_eq!(b.cells[i as usize * 2], Stud);
        }
    }
    assert!(b.current().is_none());
    sparse.advance(10 + 7 * step, &[], s);
    assert_eq!(sparse.cells, b.cells);
    let seated = b.cells.clone();
    let clipped = vec![b.grid.cell(0)];
    b.advance(10 + 8 * step, &clipped, s);
    assert_eq!(inventory(&b, &clipped), (6, 1));
    assert_eq!(seated[2..], b.cells[2..]);
    let (mut fast, _) = bridge(s);
    let mut slow = fast.clone();
    fast.advance(10, &[], s);
    slow.advance(10, &[], s);
    let interruption = 10 + 2 * step + step * 3 / 4;
    for t in (10..interruption).step_by(6061) {
        fast.advance(t, &[], s);
    }
    for board in [&mut fast, &mut slow] {
        board.advance(interruption, &closed, s);
        inventory(board, &closed);
        board.advance(interruption + 5_000_000, &closed, s);
        assert!(board.current().is_none());
        assert_eq!(inventory(board, &closed), (5, 2));
    }
    assert_eq!(fast.cells, slow.cells);
    assert_eq!(fast.path, slow.path);
}

#[test]
fn two_recipes_cut_different_joints_and_change_the_material() {
    let a = spec();
    let mut b = Inlay {
        prefer: Preference::Basket,
        motif: Motif::Ribbon,
        step_ms: 100,
        cut: 64,
        ..a
    };
    b.materials.rotate_left(2);
    let output = OutputGrid {
        output: area(0, 0, 1024, 640),
        scale_percent: 125,
    };
    let first = Cabinet::new("Side", output, output.output, a, &[], None).unwrap();
    let second = Cabinet::new("Side", output, output.output, b, &[], None).unwrap();
    assert_ne!(first.board.grid.cols, second.board.grid.cols);
    for c in [&first, &second] {
        assert_eq!(inventory(&c.board, &[]).0, c.board.cells.len() / 2);
    }
    let (mut board, _) = bridge(b);
    board.advance(15, &[], b);
    assert_eq!(board.path.len(), 7);
    let still = second.stock.lay(&board);
    board.advance(115_015, &[], b);
    assert_eq!(board.index, 1);
    assert_ne!(still, second.stock.lay(&board));
    board.advance(700_015, &[], b);
    assert!(board.current().is_none());
    let changed = paint::Stock::new(
        output,
        second.board.grid,
        Inlay {
            motif: Motif::Compass,
            ..b
        },
        None,
    );
    assert_ne!(second.images, changed.lay(&second.board));
}
#[test]
fn only_granted_ordinary_extents_on_builtin_outputs_reach_the_cabinet() {
    let _guard = guard();
    let mut state = desk_state();
    let absent = || DESK.with(|g| g.borrow().is_none());
    for operations in [&[][..], &[theme_access::Operation::ReadPointer]] {
        theme_access::grant_for_test(&mut state, operations);
        advance(&state, false);
        assert!(absent());
        let _ground = backgrounds::GridGround::enter(&state, Some(0));
        assert!(print_ground().is_none());
    }
    grant(&mut state);
    state.windows[0].rectangle = area(105, 103, 450, 140);
    state.windows[1].client_modal = true;
    assert_eq!(
        cuts(&state, state.outputs[0]),
        Some(vec![window_extent(&state.windows[0])])
    );
    let windows = state.windows.clone();
    let cursor = state.pointer;
    advance(&state, false);
    assert!(!absent());
    assert_eq!(state.windows, windows);
    assert_eq!(state.pointer, cursor);
    {
        let _ground = backgrounds::GridGround::enter(&state, Some(0));
        assert!(print_ground().is_some());
    }
    state.power.preparing = true;
    advance(&state, false);
    assert!(absent());
    state.power.preparing = false;
    advance(&state, false);
    assert!(!absent());
    state.windows = vec![state.windows[0].clone(); MAX_WINDOWS + 1];
    advance(&state, false);
    assert!(absent());
    state.windows.clear();
    advance(&state, false);
    assert!(!absent());
    let mut settings = visual::current();
    settings.preferences.background = visual::Background::Solid { rgb: [11, 29, 49] };
    visual::adopt(settings);
    advance(&state, false);
    assert!(absent());
}

fn inspect(state: &DesktopState, trees: &mut [Option<SceneTree>; 2], ids: &[u64], expected: bool) {
    let gpu = &state.appearance.gpu_scene;
    for (tree, payload) in trees
        .iter_mut()
        .zip([&gpu.retained_scene, &gpu.capture_retained_scene])
    {
        let payload = payload.as_ref().unwrap();
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        if payload.is_full_reset {
            *tree = Some(SceneTree::new(batch.scene_id));
        }
        let tree = tree.as_mut().unwrap();
        tree.apply_batch(batch).unwrap();
        for id in ids {
            assert_eq!(tree.nodes().values().any(|node|
                matches!(&node.kind,NodeKind::Image{resource_id,..} if resource_id.0==*id)
            ),expected);
        }
    }
}

#[test]
fn retire_both_trees_and_history_on_privacy_changes_or_a_held_selection() {
    for mode in 0..13 {
        let _guard = guard_for(matches!(mode, 1..=3));
        let mut state = desk_state();
        state.windows.retain(|w| w.id == 1);
        state.windows[0].decoration = WindowDecoration::Server;
        state.windows[0].title = "Cinnabar".into();
        state.focused_window = Some(1);
        let mut state = migrate_state(state);
        grant(&mut state);
        refresh_scene(&mut state);
        let _ = advance_motion(&mut state, 135_000);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let mut trees = [None, None];
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        assert!(ids.len() > 4);
        inspect(&state, &mut trees, &ids, true);
        if mode == 12 {
            let title = shown_text::shown()
                .lines()
                .iter()
                .find(|line| &*line.text == "Cinnabar")
                .unwrap()
                .bounds();
            state.pointer = Point {
                x: f64::from(title.x + 2),
                y: f64::from(title.y + title.height / 2),
            };
            let mut modifiers = held_modifiers();
            modifiers.alt = true;
            let previous = HELD_MODIFIERS.with(|v| v.replace(modifiers));
            shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, true, None);
            HELD_MODIFIERS.with(|v| v.set(previous));
            state.pointer.x += 23.;
            assert!(shown_text::motion(&state));
            let before = state.background_id;
            state.windows[0].title = "New title".into();
            assert!(retiring());
            let _ = advance_motion(&mut state, 20_000);
            refresh_scene(&mut state);
            assert_ne!(before, state.background_id);
            assert!(shown_text::holding());
        } else {
            let before = state.background_id;
            let mut settings = visual::current();
            match mode {
                0 => theme_access::grant_for_test(&mut state, &[]),
                1 => state.target_geometry.caret_sensitive = true,
                2 => state.target_geometry.host_card_shown = true,
                3 => attach_portal_monitor_share(
                    &mut state,
                    "/org/freedesktop/portal/desktop/session/1_2/share",
                    91,
                    1,
                ),
                4 => state.appearance.scene_plane = ScenePlane::Exclusive,
                5 => settings.preferences.high_contrast = true,
                6 => settings.preferences.reduced_motion = true,
                7 => settings.preferences.screen_effects = false,
                8 => settings.preferences.theme = theme::ThemeName::new("original").unwrap(),
                9 => Arc::make_mut(state.theme_access.as_mut().unwrap()).identity[0] ^= 1,
                10 => {
                    Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                        Some("a".repeat(32))
                }
                _ => update_generation_state(&mut state, |generation| {
                    generation.lock = Some(Lock::default())
                }),
            }
            visual::adopt(settings);
            let old = state.clone();
            if mode == 4 {
                // The plane is an output of refresh, an input of composition.
                compose_desktop(&mut state, None);
            } else {
                refresh_scene(&mut state);
            }
            if mode != 4 {
                validate_migration(&old, &state).unwrap();
            }
            assert_ne!(before, state.background_id);
        }
        assert!(DESK.with(|t| t.borrow().is_none()), "{mode}");
        assert!(state.background_rasters.is_empty(), "{mode}");
        inspect(&state, &mut trees, &ids, false);
    }
}

#[test]
fn complete_pictures_keep_the_repair_but_session_and_rollback_clear_it() {
    use crate::desktop::tests::{pipe_round, restore_state, PipeExchange};
    let _guard = guard();
    let mut exchange = PipeExchange::restored(desk_state());
    let held = || {
        DESK.with(|slot| {
            slot.borrow().as_ref().map(|c| {
                (
                    c.cabinets[0].board.cells.clone(),
                    c.cabinets[0].images[0].image.clone(),
                )
            })
        })
    };
    let arrange = |state: &mut DesktopState| {
        grant(state);
        refresh_scene(state);
        let before = held().unwrap();
        state.appearance.gpu_scene.retained_scene = None;
        state.appearance.gpu_scene.capture_retained_scene = None;
        refresh_scene(state);
        let after = held().unwrap();
        assert_eq!(before.0, after.0);
        assert!(Arc::ptr_eq(&before.1, &after.1));
    };
    pipe_round(&mut exchange, DesktopChanges::default(), arrange);
    assert!(held().is_some());
    assert!(matches!(
        complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
        Completed::Discarded
    ));
    assert!(held().is_none());
    let mut state = migrate_state(desk_state());
    arrange(&mut state);
    // Restore immediately composes a new board under a valid grant.
    // A full picture of that same session reused its allocations above.
    let before = held().unwrap();
    let mut state = restore_state(state);
    let after = held().unwrap();
    assert!(!Arc::ptr_eq(&before.1, &after.1));
    theme_access::grant_for_test(&mut state, &[]);
    let restored = restore_state(state);
    assert!(restored.background_rasters.is_empty());
    assert!(held().is_none());
}

#[test]
fn scaled_repairs_validate_and_rest_without_wakes() {
    let _guard = guard();
    let mut state = desk_state();
    state.windows.clear();
    state.focused_window = None;
    state.outputs.push(area(-1640, -47, 1640, 729));
    rehome_displays(&mut state);
    for (index, scale) in [125, 200].into_iter().enumerate() {
        state.displays[index].scale_percent = scale;
        let grid = OutputGrid::of(&state, index);
        let display = &mut state.displays[index];
        display.mode.width = grid.device_offset(grid.output.width);
        display.mode.height = grid.device_offset(grid.output.height);
        display.modes = vec![display.mode];
    }
    let mut state = migrate_state(state);
    grant(&mut state);
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(
        state
            .background_rasters
            .iter()
            .filter(|r| r.image.width == 160 && r.image.height == 112)
            .count(),
        2
    );
    assert!(state.background_rasters.iter().all(|r| !r.pointer_opaque));
    let mut full = state.clone();
    full.background_rasters =
        vec![full.background_rasters[0].clone(); MAX_RASTER_SCENE_ELEMENTS - 1];
    append(&mut full);
    assert_eq!(full.background_rasters.len(), MAX_RASTER_SCENE_ELEMENTS - 1);
    let id = state.background_id;
    let images = state.background_rasters.clone();
    let _ = advance_motion(&mut state, 120_000_000);
    refresh_scene(&mut state);
    assert_eq!(id, state.background_id);
    assert_eq!(motion_wake(), None);
    assert!(images
        .iter()
        .zip(&state.background_rasters)
        .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
    let held = HeldComposition::of(&state);
    theme_access::grant_for_test(&mut state, &[]);
    refresh_scene_for_request(&mut state, held);
    assert!(state.background_rasters.is_empty());
}

#[test]
fn device_layouts_bound_thread_work_rasters_and_bytes() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    for (w, h, scale, cut) in [
        (1920, 1080, 100, 112),
        (3840, 2160, 100, 112),
        (8192, 720, 100, 180),
        (476, 2600, 150, 64),
        (1280, 720, 300, 180),
        (360, 240, 125, 64),
    ] {
        let s = Inlay { cut, ..spec() };
        let output = OutputGrid {
            output: area(-w, -37, w, h),
            scale_percent: scale,
        };
        let start = cpu();
        let mut c = Cabinet::new("Side", output, output.output, s, &[], None).unwrap();
        let cold = cpu().saturating_sub(start);
        let g = c.board.grid;
        assert!(g.count() <= 192 && g.rows.max(g.cols) <= 32);
        assert_eq!(inventory(&c.board, &[]).0, g.count() / 2);
        let bytes = |images: &[RasterSceneElement]| {
            images.iter().map(|r| r.image.pixels.len()).sum::<usize>()
        };
        let mut peak_bytes = bytes(&c.images);
        let mut count = c.images.len();
        let mut fresh = 0;
        let mut peak = std::time::Duration::ZERO;
        let mut total = peak;
        for n in 0..64 {
            let walls = (0..MAX_WINDOWS)
                .map(|i| g.cell((i * 13 + n * 7) % g.count()))
                .collect::<Vec<_>>();
            let old = c.images.clone();
            let start = cpu();
            c.advance(n as u64 * 28_000, s, &walls);
            let duration = cpu().saturating_sub(start);
            peak = peak.max(duration);
            total += duration;
            let changed = c
                .images
                .iter()
                .filter(|r| !old.iter().any(|o| Arc::ptr_eq(&r.image, &o.image)))
                .map(|r| r.image.pixels.len())
                .sum::<usize>();
            fresh = fresh.max(changed);
            count = count.max(c.images.len());
            peak_bytes = peak_bytes.max(bytes(&c.images));
            inventory(&c.board, &walls);
        }
        assert!(peak_bytes < MAX_DESKTOP_RASTER_BYTES / 2 && count < MAX_RASTER_SCENE_ELEMENTS / 2);
        c.advance(3_000_000, s, &[]);
        c.advance(8_000_000, s, &[]);
        let start = cpu();
        c.advance(12_000_000, s, &[]);
        let idle = cpu().saturating_sub(start);
        assert!(c.board.current().is_none());
        eprintln!("Marquetry {w}x{h} at {scale}%, {}x{} cells. Thread CPU cold {cold:?}, 24 cuts mean {:?}, max {peak:?}, idle {idle:?}. Peak {count} placements, {peak_bytes} RGBA bytes, {fresh} new placement bytes",g.cols,g.rows,total/64);
    }
}

#[test]
fn one_open_row_repairs_both_distant_fields_and_validates_every_turn() {
    let _guard = guard();
    let mut state = desk_state();
    state.outputs = vec![area(0, 0, 2048, 1152)];
    rehome_displays(&mut state);
    let display = &mut state.displays[0];
    display.scale_percent = 125;
    display.mode.width = 2560;
    display.mode.height = 1440;
    display.modes = vec![display.mode];
    state.windows[0].rectangle = area(618, 29, 812, 551);
    state.windows[1].rectangle = area(634, 652, 780, 427);
    for w in &mut state.windows {
        w.decoration = WindowDecoration::Server;
    }
    let mut state = migrate_state(state);
    grant(&mut state);
    refresh_scene(&mut state);
    let board = || DESK.with(|slot| slot.borrow().as_ref().unwrap().cabinets[0].board.clone());
    let g = board().grid;
    assert_eq!((g.cols, g.rows), (18, 9));
    assert_eq!(
        inventory(&board(), &cuts(&state, state.outputs[0]).unwrap()),
        (44, 2)
    );
    state.windows[0].rectangle.height -= 96;
    refresh_scene(&mut state);
    let opened = board();
    assert_eq!(
        inventory(&opened, &cuts(&state, state.outputs[0]).unwrap()),
        (48, 2)
    );
    eprintln!("Bridge {:?}", opened.path);
    assert!(opened.path.len() >= 7);
    let expected = opened.path.len();
    let mut seen = vec![false; expected];
    for _ in 0..64 {
        let before = state.clone();
        let _ = advance_motion(&mut state, 100_000);
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        let b = board();
        if b.current().is_none() {
            break;
        }
        seen[b.index] = true;
        assert!(motion_wake().is_some());
    }
    assert!(seen.iter().all(|&v| v));
    assert_eq!(
        inventory(&board(), &cuts(&state, state.outputs[0]).unwrap()),
        (49, 0)
    );
    assert_eq!(motion_wake(), None);
}

#[test]
fn two_displays_share_only_stock_and_repair_together() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    for scale in [100, 200] {
        let _guard = guard();
        let s = spec();
        let mut state = desk_state();
        state.outputs = vec![
            area(-3840, 0, 3840, 2160),
            area(0, 0, 384000 / scale, 216000 / scale),
        ];
        rehome_displays(&mut state);
        let display = &mut state.displays[1];
        display.scale_percent = scale as u32;
        display.mode.width = 3840;
        display.mode.height = 2160;
        display.modes = vec![display.mode];
        let mut state = migrate_state(state);
        let mut window = state.windows[0].clone();
        window.decoration = WindowDecoration::Client;
        state.windows.clear();
        let mut openings = Vec::new();
        for output in shell_outputs(&state) {
            let g = Grid::new(work_area(output), s).unwrap();
            let cols = g.cols & !1;
            let rows = 9;
            assert!(g.rows >= rows && cols > 10);
            // Trim the spare row and column, leaving two odd fields
            // and a gate at the middle row on each display.
            openings.push((state.windows.len(), g.pitch));
            let mut cut = |x: usize, y: usize, w: usize, h: usize| {
                let r = g.cell(y * g.cols + x);
                window.rectangle = area(r.x, r.y, w as i32 * g.pitch, h as i32 * g.pitch);
                window.id = 1 + state.windows.len() as u64;
                state.windows.push(window.clone());
            };
            cut(5, 0, cols - 10, 5);
            cut(5, 5, cols - 10, rows - 5);
            if g.rows > rows {
                cut(0, rows, g.cols, g.rows - rows);
            }
            if g.cols > cols {
                cut(cols, 0, g.cols - cols, g.rows);
            }
        }
        grant(&mut state);
        let frame = |state: &mut DesktopState| {
            let start = cpu();
            state.background_rasters.clear();
            advance(state, false);
            append(state);
            state.background_id =
                composition_identity(&state.background, &state.background_rasters);
            cpu().saturating_sub(start)
        };
        let cold = frame(&mut state);
        let common_stud = DESK.with(|slot| {
            let desk = slot.borrow();
            let cabinets = &desk.as_ref().unwrap().cabinets;
            assert_eq!(cabinets.len(), 2);
            for c in cabinets {
                let walls = cuts(&state, c.area).unwrap();
                assert_eq!(inventory(&c.board, &walls), (44, 2));
                // With or without the peer, every placement and its
                // image identity must match from the first frame.
                let alone = Cabinet::new(&c.display, c.output, c.area, s, &walls, None).unwrap();
                assert_eq!(alone.images, c.images);
            }
            for a in &cabinets[0].images {
                let shared = cabinets[1]
                    .images
                    .iter()
                    .any(|b| Arc::ptr_eq(&a.image, &b.image));
                let pearl = a.image.width == a.image.height;
                let ground = a.image.width == 160 && a.image.height == 112;
                assert_eq!(shared, pearl || (!ground && scale == 100));
            }
            let stud = cabinets[0]
                .images
                .iter()
                .find(|r| r.image.width == r.image.height)
                .unwrap();
            assert!(cabinets[1]
                .images
                .iter()
                .any(|r| Arc::ptr_eq(&r.image, &stud.image)));
            Arc::downgrade(&stud.image)
        });
        for &(i, pitch) in &openings {
            state.windows[i].rectangle.height -= pitch;
        }
        let replan = frame(&mut state);
        DESK.with(|slot| {
            assert!(slot
                .borrow()
                .as_ref()
                .unwrap()
                .cabinets
                .iter()
                .all(|c| c.board.path.len() >= 7))
        });
        let mut peak = std::time::Duration::ZERO;
        let mut sum = peak;
        let (mut placements, mut bytes, mut fresh) = (0, 0, 0);
        for _ in 0..216 {
            let old = state.background_rasters.clone();
            let _ = advance_motion(&mut state, 16_667);
            let dt = frame(&mut state);
            sum += dt;
            peak = peak.max(dt);
            let rasters = &state.background_rasters;
            let allocated = rasters
                .iter()
                .filter(|r| !old.iter().any(|o| Arc::ptr_eq(&r.image, &o.image)));
            fresh = fresh.max(allocated.map(|r| r.image.pixels.len()).sum::<usize>());
            placements = placements.max(rasters.len());
            bytes = bytes.max(rasters.iter().map(|r| r.image.pixels.len()).sum::<usize>());
        }
        assert!(
            fresh > 0 && bytes < MAX_DESKTOP_RASTER_BYTES && placements < MAX_RASTER_SCENE_ELEMENTS
        );
        DESK.with(|slot| {
            for c in &slot.borrow().as_ref().unwrap().cabinets {
                assert!(c.board.current().is_none());
                assert_eq!(inventory(&c.board, &cuts(&state, c.area).unwrap()).1, 0);
            }
        });
        let id = state.background_id;
        let idle = frame(&mut state);
        assert_eq!(state.background_id, id);

        // Close just the first opening. Sharing the raw materials must
        // never couple the two matchings or disturb a settled neighbour.
        let (edited, untouched, placements_before) = DESK.with(|slot| {
            let desk = slot.borrow();
            let cabinets = &desk.as_ref().unwrap().cabinets;
            (
                cabinets[0].board.cells.clone(),
                cabinets[1].board.cells.clone(),
                cabinets[1].images.clone(),
            )
        });
        let (i, pitch) = openings[0];
        state.windows[i].rectangle.height += pitch;
        frame(&mut state);
        assert_ne!(id, state.background_id);
        DESK.with(|slot| {
            let desk = slot.borrow();
            let cabinets = &desk.as_ref().unwrap().cabinets;
            let (first, second) = (&cabinets[0], &cabinets[1]);
            assert_ne!(first.board.cells, edited);
            assert_eq!(
                inventory(&first.board, &cuts(&state, first.area).unwrap()),
                (44, 2)
            );
            assert_eq!(second.board.cells, untouched);
            assert!(second.board.current().is_none());
            assert_eq!(second.images, placements_before);
            assert!(second
                .images
                .iter()
                .zip(&placements_before)
                .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
        });
        drop(placements_before);
        assert!(common_stud.upgrade().is_some());
        let weak = Arc::downgrade(&state.background_rasters[0].image);
        theme_access::grant_for_test(&mut state, &[]);
        frame(&mut state);
        assert!(state.background_rasters.is_empty() && weak.upgrade().is_none());
        assert!(common_stud.upgrade().is_none());
        assert!(DESK.with(|slot| slot.borrow().is_none()));
        eprintln!("Marquetry two 3840x2160 outputs, 100% and {scale}%. Thread CPU cold {cold:?}, simultaneous replan {replan:?}, 216 frames at 60 Hz mean {:?}, peak {peak:?}, idle {idle:?}. Peak {placements} placements, {bytes} RGBA bytes, {fresh} new placement bytes",sum/216);
    }
}
