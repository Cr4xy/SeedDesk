use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rect, validated_wake, AppearanceGuard, MOD_ALT,
    MOD_NONE,
};
use theme_access::{
    grant_for_test,
    Operation::{ReactToWindows, ReadPointer},
};

fn open_book() -> DesktopState {
    shown_text::reset();
    let mut state = desk_state();
    state.windows[0].rectangle = rect(770, 12, 400, 1020);
    state.windows[1].rectangle = rect(790, 50, 310, 920);
    grant_for_test(&mut state, &[ReactToWindows]);
    refresh_scene(&mut state);
    assert!(state.background_rasters.len() > 50);
    state
}

fn blank(state: &DesktopState) {
    assert!(state.background_rasters.is_empty());
    assert!(HELD.with(|cache| cache.borrow().is_none()));
    assert_eq!(
        state.background_id,
        composition_identity(&state.background, &state.background_rasters)
    );
}

#[test]
fn visible_words_move_in_order_and_return_to_the_same_pixels() {
    let _restore = AppearanceGuard::theme("letterpress", |_| {});
    let mut state = open_book();
    let first = state.background_rasters.clone();
    let base_solids = first[0].solid_elements_before as usize;
    let first_id = state.background_id;
    assert_eq!(first_id, composition_identity(&state.background, &first));
    assert!(state.background.len() > base_solids);
    assert!(state.background[base_solids..]
        .iter()
        .all(|s| !s.pointer_opaque && s.rectangle.fits(state.outputs[0])));
    assert!(first
        .iter()
        .all(|r| !r.pointer_opaque && r.rectangle.fits(state.outputs[0])));
    assert!(!shown_text::shown()
        .lines()
        .iter()
        .any(|line| line.text.contains("Ferry")));
    assert!(state
        .scene_rasters
        .iter()
        .chain(&state.capture_scene_rasters)
        .all(|r| !first.iter().any(|f| Arc::ptr_eq(&r.image, &f.image))));
    let sheet = HELD.with(|c| c.borrow().as_ref().unwrap().pages[0].sheet);
    let [left, right] = sheet.page.columns;
    let font = ShellFont {
        face: theme::Face::DejavuSerif,
        size: sheet.page.size as f32,
        line_height: sheet.page.pitch,
    };
    let ink = theme::current().palette.shell.text.to_rgba();
    let words: Vec<_> = edition(Edition::NightFerry)
        .paragraphs
        .iter()
        .flat_map(|paragraph| paragraph.split_whitespace())
        .map(|word| {
            text_raster(font, word, ink, sheet.grid)
                .unwrap()
                .image
                .id
                .clone()
        })
        .collect();
    // The capital and its frame occupy two placements. Every subsequent
    // image is the actual shaped word at that source index.
    assert_eq!(first[2].image.id, words[1]);
    assert!(first[2].rectangle.intersects(left));
    assert!(first[2..=words.len()]
        .iter()
        .zip(&words[1..])
        .all(|(r, id)| r.image.id == *id));
    assert!(first[words.len()].rectangle.intersects(right));
    let held = HELD.with(|c| c.borrow().as_ref().unwrap().pages[0].images.as_ptr());
    state.windows[2].rectangle = rect(100, 100, 500, 750);

    state.windows[0].title = "Not part of the story".into();
    refresh_scene(&mut state);
    assert_eq!(
        held,
        HELD.with(|c| c.borrow().as_ref().unwrap().pages[0].images.as_ptr())
    );
    assert_eq!(
        state.background_id,
        composition_identity(&state.background, &state.background_rasters)
    );
    assert_eq!(first.len(), state.background_rasters.len());
    for (a, b) in first.iter().zip(&state.background_rasters) {
        assert_eq!(a.rectangle, b.rectangle);
        assert_eq!(a.image.id, b.image.id);
    }

    state.windows[1].rectangle = rect(200, 25, 510, 1040);
    refresh_scene(&mut state);
    assert_ne!(state.background_id, first_id);
    let narrow = &state.background_rasters;
    assert!(narrow[2].rectangle.intersects(right));
    assert!(narrow[2..22]
        .iter()
        .zip(&first[2..22])
        .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
    assert!(narrow[2..22]
        .iter()
        .all(|r| !r.rectangle.intersects(state.windows[0].rectangle)
            && !r.rectangle.intersects(state.windows[1].rectangle)));
    state.windows[1].rectangle = rect(790, 50, 310, 920);
    refresh_scene(&mut state);
    assert_eq!(state.background_id, first_id);

    // Feed presentation snapshots directly. An ordinary scene refresh
    // settles pointer ownership and desktop membership before composition.
    let ordinary = state.windows[1].clone();
    for kind in 0..5 {
        let mut excluded = ordinary.clone();
        excluded.rectangle = rect(200, 25, 510, 1040);
        match kind {
            0 => excluded.presentation.pointer_input = WindowPointerInput::Desktop,
            1 => excluded.presentation.minimized = true,
            2 => excluded.presentation.shown = false,
            3 => excluded.parent = Some(state.windows[0].id),
            _ => excluded.client_modal = true,
        }
        state.windows[1] = excluded;
        for x in [200, 240, 400] {
            state.windows[1].rectangle.x = x;
            state.background.truncate(base_solids);
            state.background_rasters.clear();
            lay_out(&mut state, false);
            assert_eq!(
                composition_identity(&state.background, &state.background_rasters),
                first_id,
                "excluded window kind {kind} at {x}"
            );
        }
    }
    state.windows[1] = ordinary;

    // Exercise the actual underlay with a moving exclusion. The timing
    // is diagnostic only. The contract is bounded work and shared pixels.
    let mut peak = (0, 0);
    let start = seeddesk_core::clock::measurement();
    for sample in 0..120 {
        state.windows[1].rectangle.x = 790 - sample * 5;
        state.background.truncate(base_solids);
        state.background_rasters.clear();
        lay_out(&mut state, false);
        let count = state.background_rasters.len();
        let bytes = state
            .background_rasters
            .iter()
            .map(|r| r.image.pixels.len())
            .sum::<usize>();
        peak = (peak.0.max(count), peak.1.max(bytes));
        assert!(count > 20 && bytes <= MAX_BYTES);
        std::hint::black_box(composition_identity(
            &state.background,
            &state.background_rasters,
        ));
    }
    eprintln!(
        "120 moving layouts and background hashes in {:?}, peak {} placements and {} bytes",
        seeddesk_core::clock::measured_since(start),
        peak.0,
        peak.1
    );
    state.windows[1].rectangle = rect(790, 50, 310, 920);
    state.background.truncate(base_solids);
    state.background_rasters.clear();
    lay_out(&mut state, false);
    assert_eq!(state.background_rasters, first);
    refresh_scene(&mut state);
    let idle = validated_wake(state, 1_000_000);
    assert_eq!(idle.wake_after_micros, None);
}

#[test]
fn the_page_is_absent_from_protected_frames_and_shared_capture() {
    for repository in [false, true] {
        let _restore = if repository {
            AppearanceGuard::repository_theme("letterpress", |_| {})
        } else {
            AppearanceGuard::theme("letterpress", |_| {})
        };
        for condition in 0..11 {
            let mut state = open_book();
            let _back = AppearanceGuard::capture();
            match condition {
                0 => grant_for_test(&mut state, &[]),
                1 => grant_for_test(&mut state, &[ReadPointer]),
                2 => state.target_geometry.caret_sensitive = true,
                3 => state.target_geometry.host_card_shown = true,
                4 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
                5 => {
                    attach_portal_monitor_share(
                        &mut state,
                        "/org/freedesktop/portal/desktop/session/1_2/share",
                        91,
                        1,
                    );
                    assert!(theme_access::allows(&state, ReactToWindows));
                }
                6 => {
                    Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                        Some("b".repeat(32))
                }
                _ => {
                    let mut snapshot = visual::current();
                    match condition {
                        7 => snapshot.preferences.high_contrast = true,
                        8 => snapshot.preferences.reduced_motion = true,
                        9 => snapshot.preferences.screen_effects = false,
                        _ => snapshot = visual::Snapshot::default(),
                    }
                    visual::adopt(snapshot);
                }
            }
            refresh_scene(&mut state);
            if !repository && matches!(condition, 2 | 3 | 5) {
                assert!(
                    !state.background_rasters.is_empty(),
                    "built-in letterpress stays visible for condition {condition}"
                );
            } else {
                blank(&state);
            }
            if condition == 5 {
                assert!(shown_text::private_input_shown(&state));
                let _trusted = visual::TrustedSurface::enter();
                let colour = portal_indicator_rgba();
                assert!(state.scene.iter().any(|s| s.rgba == colour));
                assert!(state.capture_scene.iter().all(|s| s.rgba != colour));
            }
        }
    }
}

#[test]
fn holding_shell_text_and_withdrawing_access_drop_the_page() {
    let _restore = AppearanceGuard::theme("letterpress", |_| {});
    let mut state = open_book();
    let shown = shown_text::shown();
    let bounds = shown
        .lines()
        .iter()
        .map(|line| line.bounds())
        .find(|b| b.width > 12 && shown.line_at(b.x as f32 + 1., b.y as f32 + 4.).is_some())
        .unwrap();
    state.pointer = Point {
        x: f64::from(bounds.x) + 1.,
        y: f64::from(bounds.y) + 4.,
    };
    HELD_MODIFIERS.with(|m| m.set(MOD_ALT));
    shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, true, None);
    HELD_MODIFIERS.with(|m| m.set(MOD_NONE));
    assert!(shown_text::holding());
    state.pointer.x += 10.;
    assert!(shown_text::motion(&state));
    refresh_scene(&mut state);
    blank(&state);
    grant_for_test(&mut state, &[]);
    refresh_scene(&mut state);
    blank(&state);
    assert!(shown_text::holding());
    shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, false, None);
    shown_text::reset();
}

#[test]
fn another_edition_honours_margins_cuts_and_cost_limits() {
    let _restore = AppearanceGuard::theme("letterpress", |_| {});
    let mut state = open_book();
    let spec = FlowPrint {
        edition: Edition::Orchard,
        size: 18,
        leading: 9,
        measure: 410,
        gutter: 13,
        illuminated: false,
    };
    spec.validate().unwrap();
    let output = shell_outputs(&state)[0];
    // An already supplied picture takes priority on this output, and
    // the protection path only drops the typesetter's private cache.
    let base_solids = state.background_rasters[0].solid_elements_before as usize;
    let art = state.background_rasters[0].clone();
    state.background.truncate(base_solids);
    state.background_rasters = vec![art.clone()];
    for private in [false, true] {
        lay_out(&mut state, private);
        assert_eq!(
            state.background_rasters.as_slice(),
            std::slice::from_ref(&art)
        );
        assert!(HELD.with(|c| c.borrow().is_none()));
    }
    state.background.truncate(base_solids);
    state.background_rasters.clear();
    let paper = sheet(&state, 0, output, spec).unwrap();
    let page = paper.page;
    assert!(page.columns[0].x >= work_area(output).x + DESKTOP_MARGIN + DESKTOP_TILE_WIDTH);
    let cuts = vec![
        rect(500, 300, 270, 180),
        rect(550, 370, 500, 44),
        rect(590, 380, 22, 110),
    ];
    let words: Vec<_> = (0..MAX_WORDS)
        .map(|i| Word {
            width: if i % 2 == 0 { 33 } else { 69 },
            paragraph_end: false,
        })
        .collect();
    let layout = flow(page, &cuts, &words, 6, false);
    let mut next = 0;
    for line in &layout.lines {
        assert_eq!(line.words.start, next);
        next = line.words.end;
        assert!(cuts
            .iter()
            .all(|&cut| !SceneRect::from_logical(line.area).intersects(cut)));
        assert!(line.area.width >= 9 * page.size);
        assert_eq!((line.area.y - page.columns[0].y) % page.pitch, 0);
    }
    assert!(next > 50);
    // This short phrase would fit on the right alone. The initial and
    // the first words must nevertheless start together below the cut.
    let [left, right] = page.columns;
    let tall = Rect {
        height: 20 * page.pitch,
        ..left
    };
    let phrase = &words[..20];
    let balanced = flow(page, &[tall], phrase, 6, true);
    let initial = balanced.initial.unwrap();
    let first = &balanced.lines[0];
    assert_eq!(initial.y, tall.bottom());
    assert_eq!(first.area.y, initial.y);
    assert_eq!(first.area.x, initial.right() + page.size / 2);
    assert_eq!(first.words.start, 1);
    assert_eq!(balanced.lines.last().unwrap().area.x, right.x);
    assert!(balanced
        .lines
        .iter()
        .flat_map(|line| line.words.clone())
        .eq(1..phrase.len()));

    let page =
        Impression::set(paper, cuts, spec, Rc::new(Forme::new(paper, spec).unwrap())).unwrap();
    assert!(page.images.len() > 50);
    assert!(!page.solids.is_empty());
    assert!(fits(&state, page.solids.len(), page.images.len(), 0));
    assert!(!fits(&state, 0, MAX_RASTER_SCENE_ELEMENTS + 1, 0));
    state.windows = vec![state.windows[0].clone(); MAX_CUTS + 1];
    assert!(exclusions(&state, paper).is_none());
    let _solid = AppearanceGuard::theme("letterpress", |s| {
        s.preferences.background = visual::Background::Solid { rgb: [1, 2, 3] }
    });
    assert!(sheet(&state, 0, output, spec).is_none());
}

#[test]
fn multi_display_hidpi_spread_fits_all_pages_and_prioritises_primary() {
    use crate::desktop::tests::rehome_displays;
    use seeddesk_core::desktop_protocol::{validate_migration, DisplayMode};
    use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};

    let _restore = AppearanceGuard::theme("letterpress", |_| {});
    shown_text::reset();

    // Mixed three-display HiDPI desktop with primary on the middle 4K output
    // and no ordinary windows open.
    let mut state = desk_state();
    state.windows.clear();
    state.focused_window = None;
    state.outputs = vec![
        rect(-1966, 127, 1966, 823),
        rect(0, 0, 1920, 1080),
        rect(1920, 0, 1920, 1080),
    ];
    rehome_displays(&mut state);
    for (index, (display, (width, height, refresh_mhz, scale))) in state
        .displays
        .iter_mut()
        .zip([
            (3440, 1440, 165_000, 175),
            (3840, 2160, 144_000, 200),
            (1920, 1080, 60_000, 100),
        ])
        .enumerate()
    {
        display.primary = index == 1;
        display.scale_percent = scale;
        display.mode = DisplayMode {
            width,
            height,
            refresh_mhz,
        };
        display.modes = vec![display.mode];
    }
    state.pointer = Point { x: 960., y: 540. };
    state = migrate_state(state);
    grant_for_test(&mut state, &[ReactToWindows]);
    let before = state.clone();
    retained_scene::reset_session();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();

    let total_bytes: usize = state
        .background_rasters
        .iter()
        .map(|r| r.image.pixels.len())
        .sum();
    eprintln!(
        "3-display HiDPI (175%/200%/100%): {} rasters, {} bytes, {} bg solids",
        state.background_rasters.len(),
        total_bytes,
        state.background.len(),
    );
    assert!(
        total_bytes <= MAX_BYTES,
        "bytes {total_bytes} > {MAX_BYTES}"
    );
    assert!(
        state.background_rasters.len() <= retained_scene::MAX_BACKGROUND_RASTERS,
        "rasters {} > {}",
        state.background_rasters.len(),
        retained_scene::MAX_BACKGROUND_RASTERS
    );
    HELD.with(|held| {
        let cache = held.borrow();
        let pages = &cache.as_ref().unwrap().pages;
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0].sheet.grid.output, state.outputs[1]);
    });
    for &output in &state.outputs {
        let on_output = state
            .background_rasters
            .iter()
            .filter(|r| r.rectangle.intersects(output))
            .count();
        assert!(on_output > 100, "output {output:?} got {on_output} rasters");
    }
    let ids: Vec<u64> = state
        .background_rasters
        .iter()
        .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
        .collect();
    let gpu = &state.appearance.gpu_scene;
    for payload in [&gpu.retained_scene, &gpu.capture_retained_scene] {
        let payload = payload.as_ref().unwrap();
        assert!(payload.is_full_reset);
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        let mut tree = SceneTree::new(batch.scene_id);
        tree.apply_batch(batch).unwrap();
        for &id in &ids {
            assert!(tree.nodes().values().any(|node| matches!(
                &node.kind,
                NodeKind::Image { resource_id, .. } if resource_id.0 == id
            )));
        }
    }

    // Four 4K outputs at 200% scale must all fit within MAX_PAGES, MAX_BYTES,
    // and MAX_BACKGROUND_RASTERS.
    let mut quad = desk_state();
    quad.windows.clear();
    quad.focused_window = None;
    quad.outputs = (0..4)
        .map(|index| rect(index * 1920, 0, 1920, 1080))
        .collect();
    rehome_displays(&mut quad);
    for display in &mut quad.displays {
        display.scale_percent = 200;
        display.mode = DisplayMode {
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
        };
        display.modes = vec![display.mode];
    }
    quad = migrate_state(quad);
    grant_for_test(&mut quad, &[ReactToWindows]);
    let before_quad = quad.clone();
    retained_scene::reset_session();
    refresh_scene(&mut quad);
    validate_migration(&before_quad, &quad).unwrap();
    let quad_bytes: usize = quad
        .background_rasters
        .iter()
        .map(|r| r.image.pixels.len())
        .sum();
    eprintln!(
        "4x 4K@200%: {} rasters, {} bytes, {} bg solids",
        quad.background_rasters.len(),
        quad_bytes,
        quad.background.len(),
    );
    HELD.with(|held| assert_eq!(held.borrow().as_ref().unwrap().pages.len(), MAX_PAGES));
    for &output in &quad.outputs {
        assert!(
            quad.background_rasters
                .iter()
                .filter(|r| r.rectangle.intersects(output))
                .count()
                > 100,
            "4K output {output:?} missing page"
        );
    }

    // With more than MAX_PAGES outputs, the primary display is placed first
    // and never dropped even when it is past index MAX_PAGES - 1.
    let mut five = desk_state();
    five.windows.clear();
    five.focused_window = None;
    five.outputs = (0..5)
        .map(|index| rect(index * 1920, 0, 1920, 1080))
        .collect();
    rehome_displays(&mut five);
    for (index, display) in five.displays.iter_mut().enumerate() {
        display.primary = index == 4;
    }
    five = migrate_state(five);
    grant_for_test(&mut five, &[ReactToWindows]);
    refresh_scene(&mut five);
    HELD.with(|held| {
        let cache = held.borrow();
        let pages = &cache.as_ref().unwrap().pages;
        assert_eq!(pages.len(), MAX_PAGES);
        assert_eq!(pages[0].sheet.grid.output, five.outputs[4]);
    });
}
