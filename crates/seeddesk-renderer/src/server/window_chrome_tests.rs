//! A window's title bar is drawn where its window is: moved, faded and bent
//! with it, in one sheet, and never over a window in front.

use seeddesk_core::renderer_protocol::{
    window_chrome_group, CompositedSurfaceLayer, RendererMessage, ScenePlaneKind, SurfaceDeform,
    SurfaceDeformLattice, SurfaceWindowChrome, WindowChromePart, WireWindowLatticeMode,
    WireWindowLatticeRequest,
};
use seeddesk_render::RenderTier;
use seeddesk_scene::{
    BoxFill, BoxShadow, ColorRgba, CornerSpec, NodeId, NodeKind, RectF, SceneDelta, SceneNode,
    SolidRun,
};

use super::test_support::*;
use super::world_vm_tests::{lattice_world, register_client_rect};
use super::*;

const TIERS: [RenderTier; 3] = [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan];

const SIZE: [f32; 2] = [240.0, 180.0];
const BACKGROUND: [f32; 4] = [0.05, 0.08, 0.35, 1.0];
const CLIENT: [u8; 4] = [120, 128, 140, 255];
const BAR: [u8; 4] = [200, 20, 20, 255];
const RING: [u8; 4] = [230, 200, 30, 255];
const OTHER_CLIENT: [u8; 4] = [20, 140, 60, 255];
const OTHER_BAR: [u8; 4] = [20, 190, 200, 255];

/// The window that is moved and bent: a bar 20 pixels high over its content.
const FRAME: [f32; 4] = [40.0, 40.0, 100.0, 80.0];
const CONTENT: [f32; 4] = [40.0, 60.0, 100.0, 60.0];
/// A window under it, standing out to its right.
const OTHER_FRAME: [f32; 4] = [100.0, 30.0, 100.0, 100.0];
const OTHER_CONTENT: [f32; 4] = [100.0, 60.0, 100.0, 70.0];

const WINDOW: u64 = 7;
const OTHER: u64 = 3;

fn runs(id: u64, rects: &[([f32; 4], [u8; 4])]) -> SceneNode {
    let runs: Vec<SolidRun> = rects
        .iter()
        .map(|&([x, y, width, height], rgba)| SolidRun {
            rect: RectF::new(x, y, width, height),
            rgba,
        })
        .collect();
    let bounds = runs
        .iter()
        .map(|run| run.rect)
        .reduce(|all, rect| all.union(rect))
        .unwrap();
    SceneNode::new(NodeId(id), NodeKind::SolidRuns { bounds, runs })
}

fn group_of(window: u64, part: WindowChromePart) -> u64 {
    window_chrome_group(window, part).unwrap()
}

/// The desktop's scene with the chrome of both windows, the lower one's bar cut
/// where the upper window stands, both `down` pixels lower than composed.
fn desktop(sequence: u64, down: f32, barred: bool) -> SceneDeltaBatch {
    let [x, y, width, _] = FRAME;
    let y = y + down;
    let mut deltas = vec![
        SceneDelta::Reset {
            scene_id: SceneId(1),
        },
        SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, SIZE[0], SIZE[1]], [0.0; 4])),
        SceneDelta::UpsertNode(group_node(3, vec![100])),
    ];
    let other = group_of(OTHER, WindowChromePart::Bar);
    deltas.push(SceneDelta::UpsertNode(runs(
        110,
        &[
            ([100.0, 30.0, 100.0, 10.0], OTHER_BAR),
            ([140.0, 40.0, 60.0, 20.0], OTHER_BAR),
        ],
    )));
    deltas.push(SceneDelta::UpsertNode(group_node(other, vec![110])));
    let mut layer = vec![other];
    if barred {
        let bar = group_of(WINDOW, WindowChromePart::Bar);
        deltas.push(SceneDelta::UpsertNode(runs(
            111,
            &[([x, y, width, 20.0], BAR)],
        )));
        deltas.push(SceneDelta::UpsertNode(group_node(bar, vec![111])));
        layer.push(bar);
        // The ring stands three pixels outside the window.
        let ring = group_of(WINDOW, WindowChromePart::Ring);
        deltas.push(SceneDelta::UpsertNode(runs(
            112,
            &[
                ([x - 3.0, y - 3.0, width + 6.0, 3.0], RING),
                ([x - 3.0, y, 3.0, 80.0], RING),
                ([x + width, y, 3.0, 80.0], RING),
                ([x - 3.0, y + 80.0, width + 6.0, 3.0], RING),
            ],
        )));
        deltas.push(SceneDelta::UpsertNode(group_node(ring, vec![112])));
        layer.push(ring);
    }
    deltas.push(SceneDelta::UpsertNode(group_node(5, layer)));
    deltas.push(SceneDelta::UpsertNode(group_node(
        DESKTOP_ROOT_ID.0,
        vec![3, 5],
    )));
    deltas.push(SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)));
    scene_batch(1, sequence, deltas)
}

fn chrome(window: u64, frame: [f32; 4]) -> SurfaceWindowChrome {
    SurfaceWindowChrome {
        window,
        frame,
        scale: [1.0, 1.0],
        pivot: [0.0, 0.0],
        translation: [0.0, 0.0],
        clip: None,
        opacity: None,
    }
}

/// Both windows, the upper one shown as `shown` says.
fn windows(shown: SurfaceWindowChrome, opacity: f32) -> Vec<CompositedSurfacePlacement> {
    let mut lower = surface_placement(
        501,
        11,
        OTHER_CONTENT,
        CompositedSurfaceLayer::Window,
        false,
    );
    lower.chrome = Some(chrome(OTHER, OTHER_FRAME));
    let mut upper = surface_placement(
        500,
        10,
        shown.shown(CONTENT),
        CompositedSurfaceLayer::Window,
        false,
    );
    upper.opacity = opacity;
    upper.chrome = Some(shown);
    vec![lower, upper]
}

fn bend(surface_id: u64, asked: bool) -> RendererMessage {
    RendererMessage::WorldStepInput {
        now_ms: None,
        events: Vec::new(),
        windows: Vec::new(),
        lattice_requests: asked
            .then_some(WireWindowLatticeRequest {
                surface_id,
                window_id_hash: 1,
                mode: WireWindowLatticeMode::Drag,
                progress: 0.5,
                lattice: [2, 2],
                toward: None,
            })
            .into_iter()
            .collect(),
        audio_enabled: false,
        allow_window_geometry: true,
        allow_window_deform: true,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: false,
        allow_window_title_slots: false,
    }
}

/// A daemon showing both windows, whose world shears a window `lean` pixels to
/// the right at its top and not at all at its bottom.
fn shearing(tier: RenderTier, lean: f32, scene: SceneDeltaBatch) -> RendererTestHarness {
    let offsets = [[lean, 0.0], [lean, 0.0], [0.0; 2], [0.0; 2]];
    let mut harness = RendererTestHarness::new(tier, &[(1, SIZE[0] as u32, SIZE[1] as u32)]);
    harness.server.world_vm_draws_its_own_frame = true;
    harness
        .server
        .stage_prepared_theme_bundle(lattice_world("shearing", &offsets));
    register_client_rect(&mut harness, 10, 500, [100, 60], CLIENT);
    register_client_rect(&mut harness, 11, 501, [100, 70], OTHER_CLIENT);
    harness.surfaces(
        1,
        ScenePlaneKind::Normal,
        false,
        windows(chrome(WINDOW, FRAME), 1.0),
    );
    harness.post(bend(500, false));
    let slice = harness.write_batch(&scene);
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice)
            .background(BACKGROUND),
    );
    harness
}

fn next(harness: &mut RendererTestHarness, frame: u64) {
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000 + frame * 16_000_000)
            .background(BACKGROUND),
    );
}

#[track_caller]
fn shows(harness: &RendererTestHarness, at: (u32, u32), color: [u8; 4], what: &str) {
    let pixel = harness.pixel(1, at.0, at.1);
    let near = pixel[..3]
        .iter()
        .zip(color)
        .all(|(shown, wanted)| shown.abs_diff(wanted) <= 4);
    assert!(near, "{what} at {at:?}: {pixel:?}, not {color:?}");
}

const GROUND: [u8; 4] = [13, 20, 89, 255];

#[test]
fn a_bent_window_and_its_title_bar_are_one_sheet() {
    for tier in TIERS {
        let mut harness = shearing(tier, 40.0, desktop(1, 0.0, true));
        shows(&harness, (42, 50), BAR, "the bar where it was composed");
        shows(&harness, (150, 50), OTHER_BAR, "the lower window's bar");

        harness.post(bend(500, true));
        next(&mut harness, 1);
        assert!(harness.server.window_chrome.picture_count() > 0);
        // The sheet leans by 40 pixels at the top, by 30 where the bar meets
        // the content, by 20 half way down, and by nothing at the bottom.
        shows(
            &harness,
            (50, 50),
            GROUND,
            "nothing is left of the flat bar",
        );
        shows(&harness, (72, 58), BAR, "the bar's left end");
        shows(&harness, (72, 62), CLIENT, "the content right under it");
        shows(&harness, (66, 58), GROUND, "left of the bar");
        shows(&harness, (63, 62), GROUND, "left of the ring");
        for x in 74..166 {
            // Two rows apart, the bar gives way to the content, and nothing
            // that stands behind the window shows between them.
            shows(&harness, (x, 58), BAR, "the bar along the seam");
            shows(&harness, (x, 61), CLIENT, "the content along the seam");
            let seam = harness.pixel(1, x, 60);
            let of = |color: [u8; 4]| (0..3).all(|c| seam[c].abs_diff(color[c]) <= 4);
            assert!(of(BAR) || of(CLIENT), "{tier:?}: a seam at {x}: {seam:?}");
        }
        // The ring bends along, outside the window's own edge.
        shows(&harness, (53, 82), GROUND, "outside the ring");
        shows(&harness, (59, 80), RING, "the ring's left side");
        shows(&harness, (91, 121), RING, "the ring's lower side");

        // The lower window's bar was composed over all windows. Where the bent
        // one now stands, that is what shows.
        shows(&harness, (150, 55), BAR, "over the lower window's bar");
        shows(&harness, (190, 50), OTHER_BAR, "beside the bent window");

        harness.post(bend(500, false));
        next(&mut harness, 2);
        shows(&harness, (42, 50), BAR, "the bar stands again");
        shows(&harness, (150, 50), OTHER_BAR, "as does the lower one's");
        assert_eq!(harness.server.window_chrome.picture_count(), 0);
    }
}

#[test]
fn a_title_bar_is_pictured_once_however_far_its_window_goes() {
    let mut harness = shearing(RenderTier::Cpu, 20.0, desktop(1, 0.0, true));
    harness.post(bend(500, true));
    next(&mut harness, 1);
    let painted = harness.server.window_chrome.painted();
    assert!(painted > 0);
    for (frame, down) in [(2, 4.0), (3, 9.0)] {
        let moved = SurfaceWindowChrome {
            frame: [FRAME[0], FRAME[1] + down, FRAME[2], FRAME[3]],
            ..chrome(WINDOW, FRAME)
        };
        let mut shown = windows(moved, 1.0);
        shown[1].bounds[1] = CONTENT[1] + down;
        harness.surfaces(1, ScenePlaneKind::Normal, false, shown);
        let slice = harness.write_batch(&desktop(frame, down, true));
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000 + frame * 16_000_000)
                .slice(slice)
                .background(BACKGROUND),
        );
        shows(&harness, (62, 58 + down as u32), BAR, "the bar goes along");
        assert_eq!(harness.server.window_chrome.painted(), painted);
    }
}

#[test]
fn a_moved_and_faded_window_takes_its_title_bar_along() {
    for tier in TIERS {
        let mut harness = shearing(tier, 40.0, desktop(1, 0.0, true));
        let half = SurfaceWindowChrome {
            scale: [0.5, 0.5],
            pivot: [40.0, 40.0],
            translation: [-20.0, 60.0],
            ..chrome(WINDOW, FRAME)
        };
        harness.surfaces(1, ScenePlaneKind::Normal, false, windows(half, 1.0));
        next(&mut harness, 1);
        shows(&harness, (42, 50), GROUND, "it left its place");
        shows(&harness, (25, 104), BAR, "half as large, where it is now");
        shows(&harness, (25, 115), CLIENT, "right above its content");
        assert_eq!(
            harness.server.window_chrome.picture_count(),
            0,
            "nothing is painted for a bar that is not bent"
        );

        // Bent as it rests, then moved: the lean is halved with the window.
        harness.post(bend(500, true));
        next(&mut harness, 2);
        shows(&harness, (32, 105), GROUND, "left of the leaning bar");
        shows(&harness, (39, 105), BAR, "the leaning bar");
        shows(&harness, (39, 113), CLIENT, "the leaning content");

        harness.post(bend(500, false));
        harness.surfaces(1, ScenePlaneKind::Normal, false, windows(half, 0.0));
        next(&mut harness, 3);
        shows(&harness, (25, 104), GROUND, "faded away with its window");
        shows(&harness, (25, 115), GROUND, "faded away");
    }
}

#[test]
fn a_window_whose_title_bar_cannot_be_pictured_stays_flat() {
    let mut harness = shearing(RenderTier::Cpu, 40.0, desktop(1, 0.0, false));
    harness.post(bend(500, true));
    next(&mut harness, 1);
    shows(&harness, (42, 70), CLIENT, "its bar is not in the scene");
    assert!(harness.server.last_world_deformed_outputs.is_empty());

    // A window without a title bar needs none, and bends.
    let mut bare = windows(chrome(WINDOW, CONTENT), 1.0);
    harness.surfaces(1, ScenePlaneKind::Normal, false, bare.clone());
    next(&mut harness, 2);
    shows(&harness, (42, 70), GROUND, "it leans away");

    // Nor is any window bent that shows one of SeedDesk's cards.
    bare[1].shows_host_card = true;
    harness.surfaces(1, ScenePlaneKind::Normal, false, bare);
    next(&mut harness, 3);
    shows(&harness, (42, 70), CLIENT, "a card stays as it is");
}

/// Every pixel of a bent window's chrome is the one the desktop's scene shows:
/// what is pictured in pieces, by several painters, has no seam and lacks no
/// shadow, and a gradient runs across the box it fills.
#[test]
fn chrome_shifted_as_a_sheet_is_the_chrome_that_was_composed() {
    const SHIFT: u32 = 20;
    let [x, y, width, height] = [60.0, 60.0, 480.0, 280.0];
    let bar_box = SceneNode::new(
        NodeId(120),
        NodeKind::SdfBox {
            bounds: RectF::new(x, y, width, 24.0),
            corners: [CornerSpec::Radius(8.0); 4],
            fill: BoxFill::LinearGradient {
                start: [0.0, 0.0],
                end: [1.0, 0.0],
                from: ColorRgba([0.9, 0.1, 0.1, 1.0]),
                to: ColorRgba([0.1, 0.2, 0.9, 1.0]),
            },
            border_width: 1.0,
            border_color: ColorRgba([0.8, 0.8, 0.8, 1.0]),
            // It reaches further into the content than chrome mostly does.
            shadow: Some(BoxShadow {
                offset: [0.0, 6.0],
                blur_radius: 24.0,
                spread: 0.0,
                color: ColorRgba([0.0, 0.0, 0.0, 0.6]),
            }),
        },
    );
    let ring_box = SceneNode::new(
        NodeId(121),
        NodeKind::SdfBox {
            bounds: RectF::new(x - 3.0, y - 3.0, width + 6.0, height + 6.0),
            corners: [CornerSpec::Radius(10.0); 4],
            fill: BoxFill::Solid(ColorRgba::TRANSPARENT),
            border_width: 3.0,
            border_color: ColorRgba([0.9, 0.8, 0.1, 1.0]),
            shadow: None,
        },
    );
    let [bar, ring] =
        [WindowChromePart::Bar, WindowChromePart::Ring].map(|part| group_of(WINDOW, part));
    let scene = scene_batch(
        1,
        1,
        vec![
            SceneDelta::Reset {
                scene_id: SceneId(1),
            },
            SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, 640.0, 400.0], [0.0; 4])),
            SceneDelta::UpsertNode(group_node(3, vec![100])),
            SceneDelta::UpsertNode(bar_box),
            SceneDelta::UpsertNode(ring_box),
            SceneDelta::UpsertNode(group_node(bar, vec![120])),
            SceneDelta::UpsertNode(group_node(ring, vec![121])),
            SceneDelta::UpsertNode(group_node(5, vec![bar, ring])),
            SceneDelta::UpsertNode(group_node(DESKTOP_ROOT_ID.0, vec![3, 5])),
            SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)),
        ],
    );
    for tier in TIERS {
        let mut harness = RendererTestHarness::new(tier, &[(1, 640, 400)]);
        harness.server.world_vm_draws_its_own_frame = true;
        harness
            .server
            .stage_prepared_theme_bundle(lattice_world("shifting", &[[SHIFT as f32, 0.0]; 4]));
        register_client_rect(&mut harness, 10, 500, [480, 256], CLIENT);
        let mut window = surface_placement(
            500,
            10,
            [x, y + 24.0, width, height - 24.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        window.chrome = Some(chrome(WINDOW, [x, y, width, height]));
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![window]);
        harness.post(bend(500, false));
        let slice = harness.write_batch(&scene);
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(BACKGROUND),
        );
        let picture = |harness: &RendererTestHarness| -> Vec<Vec<[u8; 4]>> {
            (0..400)
                .map(|row| {
                    (0..640)
                        .map(|column| harness.pixel(1, column, row))
                        .collect()
                })
                .collect()
        };
        let resting = picture(&harness);
        assert_ne!(resting[72][70], resting[72][530], "the gradient");

        harness.post(bend(500, true));
        next(&mut harness, 1);
        let shifted = picture(&harness);
        assert_ne!(shifted, resting);
        for (row, (before, after)) in resting.iter().zip(&shifted).enumerate() {
            for (column, was) in before[..640 - SHIFT as usize].iter().enumerate() {
                let is = after[column + SHIFT as usize];
                assert!(
                    was.iter().zip(is).all(|(was, is)| was.abs_diff(is) <= 3),
                    "{tier:?} ({column}, {row}) was {was:?} and is {is:?}"
                );
            }
        }
    }
}

/// The bend the desktop itself sends for the upper window: it leans by `lean`
/// pixels at its top.
fn sent_bent(
    harness: &mut RendererTestHarness,
    mut shown: Vec<CompositedSurfacePlacement>,
    lean: f32,
) {
    let chrome = shown[1].chrome.expect("the upper window's");
    shown[1].deform = Some(SurfaceDeform {
        lattice_index: 0,
        unbent_bounds: CONTENT,
        scale: chrome.scale,
        pivot: chrome.pivot,
        translation: chrome.translation,
    });
    let lattice = SurfaceDeformLattice {
        lattice: [2, 2],
        frame: chrome.frame,
        smooth: false,
        offsets: vec![[lean, 0.0], [lean, 0.0], [0.0; 2], [0.0; 2]],
        shade: Vec::new(),
    };
    harness.surfaces_with_lattices(1, ScenePlaneKind::Normal, false, shown, vec![lattice]);
}

/// Who asks for the bend makes no difference to the title bar, and what was
/// pictured for an earlier bend is never shown for a later one.
#[test]
fn a_bend_the_desktop_sends_takes_the_title_bar_along_or_leaves_the_window_flat() {
    for tier in TIERS {
        let mut harness = shearing(tier, 20.0, desktop(1, 0.0, true));
        harness.post(bend(500, true));
        next(&mut harness, 1);
        shows(&harness, (56, 58), BAR, "bent by the world");
        harness.post(bend(500, false));

        let resting = || windows(chrome(WINDOW, FRAME), 1.0);
        sent_bent(&mut harness, resting(), 40.0);
        next(&mut harness, 2);
        shows(
            &harness,
            (50, 50),
            GROUND,
            "nothing is left of the flat bar",
        );
        shows(&harness, (72, 58), BAR, "bent by the desktop");
        shows(&harness, (72, 62), CLIENT, "with the content");
        let bent = harness.server.window_chrome.picture_count();
        assert!(bent > 0);

        // Another picture of the bar replaces the one that was bent before.
        let mut repainted = desktop(2, 0.0, true);
        for delta in &mut repainted.deltas {
            if let SceneDelta::UpsertNode(node) = delta {
                if node.id == NodeId(111) {
                    *node = runs(111, &[([FRAME[0], FRAME[1], FRAME[2], 20.0], OTHER_BAR)]);
                }
            }
        }
        let slice = harness.write_batch(&repainted);
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_048_000_000)
                .slice(slice)
                .background(BACKGROUND),
        );
        shows(&harness, (72, 58), OTHER_BAR, "as it is drawn now");
        assert_eq!(harness.server.window_chrome.picture_count(), bent);

        // Without a bar to picture, all of the window stands as composed.
        let slice = harness.write_batch(&desktop(3, 0.0, false));
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_064_000_000)
                .slice(slice)
                .background(BACKGROUND),
        );
        shows(&harness, (42, 70), CLIENT, "flat, and not beside its bar");
        shows(&harness, (150, 62), OTHER_CLIENT, "nothing leans over it");
        assert_eq!(harness.server.window_chrome.picture_count(), 0);
    }
}

/// The content alone could still be drawn: a quarter of the way down, it moves
/// less than its title bar.
#[test]
fn a_bend_one_part_cannot_follow_leaves_the_whole_window_flat() {
    let threefold = SurfaceWindowChrome {
        scale: [3.0, 3.0],
        pivot: [FRAME[0], FRAME[1]],
        ..chrome(WINDOW, FRAME)
    };
    // Displaced by 8,400 pixels at the top and 6,300 where the content begins,
    // of the 8,192 a renderer takes.
    let mut harness = shearing(RenderTier::Cpu, 2_800.0, desktop(1, 0.0, true));
    harness.surfaces(1, ScenePlaneKind::Normal, false, windows(threefold, 1.0));
    for frame in 1..3 {
        harness.post(bend(500, true));
        next(&mut harness, frame);
        shows(&harness, (60, 80), BAR, "the bar where its window stands");
        shows(&harness, (60, 110), CLIENT, "and the content under it");
        assert!(harness.server.last_world_deformed_outputs.is_empty());
        assert_eq!(harness.server.window_chrome.picture_count(), 0);
        harness.post(bend(500, false));
        next(&mut harness, frame + 10);
    }
}

fn bends(surfaces: &[u64]) -> RendererMessage {
    let mut message = bend(0, false);
    if let RendererMessage::WorldStepInput {
        lattice_requests, ..
    } = &mut message
    {
        for &surface_id in surfaces {
            let RendererMessage::WorldStepInput {
                lattice_requests: asked,
                ..
            } = bend(surface_id, true)
            else {
                unreachable!()
            };
            lattice_requests.extend(asked);
        }
    }
    message
}

/// Pictures last no longer than the bend, the display, the scale and the theme
/// they were painted for.
#[test]
fn pictures_are_let_go_of_with_the_bend_the_scale_the_display_and_the_theme() {
    let mut harness = shearing(RenderTier::Cpu, 20.0, desktop(1, 0.0, true));
    let count = |harness: &RendererTestHarness| harness.server.window_chrome.picture_count();
    harness.post(bends(&[500]));
    next(&mut harness, 1);
    let of_upper = count(&harness);
    harness.post(bends(&[500, 501]));
    next(&mut harness, 2);
    let of_both = count(&harness);
    assert!(of_upper > 0 && of_both > of_upper);
    harness.post(bends(&[501]));
    next(&mut harness, 3);
    assert_eq!(count(&harness), of_both - of_upper, "one goes on bending");

    // Every scale has pictures of its own, and going back shows no older one.
    harness.post(bends(&[500]));
    let mut painted = Vec::new();
    for (frame, scale) in [(4, 100), (5, 200), (6, 100)] {
        harness.viewport(1, 0.0, scale);
        next(&mut harness, frame);
        assert_eq!(count(&harness), of_upper, "at {scale} percent");
        painted.push(harness.server.window_chrome.painted());
    }
    assert!(painted[0] < painted[1] && painted[1] < painted[2]);

    harness.post(RendererMessage::DropOutput { output_id: 1 });
    assert_eq!(count(&harness), 0, "its display is gone");

    let mut harness = shearing(RenderTier::Cpu, 20.0, desktop(1, 0.0, true));
    harness.post(bends(&[500]));
    next(&mut harness, 1);
    let first = harness.server.window_chrome.painted();
    harness
        .server
        .stage_prepared_theme_bundle(lattice_world("another", &[[20.0, 0.0]; 4]));
    harness.post(bends(&[500]));
    next(&mut harness, 2);
    next(&mut harness, 3);
    assert_eq!(count(&harness), of_upper);
    assert!(
        harness.server.window_chrome.painted() > first,
        "painted anew"
    );
}

/// Two displays of unlike scale show a window: each draws the picture of its
/// own, also after one display took the other's scale and gave it back.
#[test]
fn each_display_bends_the_picture_of_its_own_scale() {
    let mut tree = SceneTree::new(SceneId(1));
    tree.apply_batch(desktop(1, 0.0, true)).unwrap();
    let mut renderer =
        SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
    let mut pictures = WindowChromePictures::default();
    let window = windows(chrome(WINDOW, FRAME), 1.0).remove(1);
    let mut show = |pictures: &mut WindowChromePictures, output, scale| {
        assert!(pictures.prepare(&tree, &window, output, scale, false, &mut renderer));
        pictures.scale_on(WINDOW, output)
    };
    assert_eq!(show(&mut pictures, 1, 1.0), [1.0]);
    assert_eq!(show(&mut pictures, 2, 1.0), [1.0]);
    assert_eq!(show(&mut pictures, 1, 2.0), [2.0]);
    assert_eq!(show(&mut pictures, 1, 1.0), [1.0]);
    assert_eq!(show(&mut pictures, 1, 2.0), [2.0]);
    assert_eq!(pictures.scale_on(WINDOW, 2), [1.0]);
}

/// A bent window's ring stands outside of its frame: no decoration of the
/// theme's is drawn over it.
#[test]
fn a_bent_windows_ring_is_kept_clear_of_decorations() {
    let mut harness = shearing(RenderTier::Cpu, 40.0, desktop(1, 0.0, true));
    harness.post(bend(500, true));
    next(&mut harness, 1);
    let window = chrome(WINDOW, FRAME);
    let reach = harness.server.window_chrome.reach(&window, 1);
    assert_eq!(reach, Some(rect_of(FRAME).expand(3.0)));
    let deform = SurfaceDeform {
        lattice_index: 0,
        unbent_bounds: CONTENT,
        scale: [1.0; 2],
        pivot: [0.0; 2],
        translation: [0.0; 2],
    };
    let lattice = SurfaceDeformLattice {
        lattice: [2, 2],
        frame: FRAME,
        smooth: false,
        offsets: vec![[40.0, 0.0], [40.0, 0.0], [0.0; 2], [0.0; 2]],
        shade: Vec::new(),
    };
    let kept = chrome_bounds(&window, Some(&deform), &[lattice], reach);
    assert!(kept.y <= FRAME[1] - 3.0 && kept.bottom() >= FRAME[1] + FRAME[3] + 3.0);
    assert!(kept.right() >= FRAME[0] + FRAME[2] + 43.0 - 1.0, "{kept:?}");
    let at_rest = chrome_bounds(&window, None, &[], None);
    assert_eq!(at_rest, rect_of(FRAME));
}

#[test]
fn a_scene_that_uses_the_ids_of_carried_title_bars_is_refused() {
    let mut tree = SceneTree::new(SceneId(1));
    tree.apply_batch(desktop(1, 0.0, true)).unwrap();
    let moved = SurfaceWindowChrome {
        translation: [5.0, 0.0],
        ..chrome(WINDOW, FRAME)
    };
    let shown = windows(moved, 1.0);
    let pictures = WindowChromePictures::default();
    let none = |_| [NodeId(1 << 40); 3];
    assert_eq!(
        pictures.carry(&mut tree.clone(), &shown, &[], 1, none),
        Ok(())
    );
    tree.upsert_node(runs(
        crate::window_chrome::NODE_BASE + 1,
        &[([0.0, 0.0, 4.0, 4.0], BAR)],
    ))
    .unwrap();
    assert!(pictures.carry(&mut tree, &shown, &[], 1, none).is_err());
}

#[test]
fn carried_chrome_honours_desktop_clip_and_opacity_override() {
    for tier in TIERS {
        let mut harness = shearing(tier, 0.0, desktop(1, 0.0, true));
        // Scale by 0.5 around top-left and shift to (20, 100); desktop bar spans [20..70, 100..110].
        // Clip to the left half [20..45, 100..140]: left half of bar shows, right half is clipped.
        let clipped = SurfaceWindowChrome {
            scale: [0.5, 0.5],
            pivot: [40.0, 40.0],
            translation: [-20.0, 60.0],
            clip: Some([20.0, 100.0, 25.0, 40.0]),
            opacity: None,
            ..chrome(WINDOW, FRAME)
        };
        harness.surfaces(1, ScenePlaneKind::Normal, false, windows(clipped, 1.0));
        next(&mut harness, 1);
        shows(&harness, (30, 105), BAR, "inside morph clip");
        shows(&harness, (55, 105), GROUND, "outside morph clip");
        let clipped_bounds = chrome_bounds(&clipped, None, &[], None);
        assert_eq!(clipped_bounds, RectF::new(20.0, 100.0, 25.0, 40.0));

        // Opacity override 0.0 hides chrome even while placement opacity stays 1.0 (morph hold).
        let hidden = SurfaceWindowChrome {
            opacity: Some(0.0),
            ..chrome(WINDOW, FRAME)
        };
        harness.surfaces(1, ScenePlaneKind::Normal, false, windows(hidden, 1.0));
        next(&mut harness, 2);
        shows(&harness, (60, 50), GROUND, "chrome hidden while holding");
        shows(&harness, (60, 80), CLIENT, "window content still visible");
    }
}

/// The upper window drawn through a window effect, measured over the whole window (`frame`) or
/// over its surface alone.
fn effected(shader: u64, frame: Option<[f32; 4]>) -> Vec<CompositedSurfacePlacement> {
    let mut shown = windows(chrome(WINDOW, FRAME), 1.0);
    shown[1].effect = Some(seeddesk_core::renderer_protocol::SurfaceWindowEffect {
        shader: seeddesk_core::renderer_protocol::SurfaceWindowEffectShader::Custom(shader),
        uniforms: [0.0; 16],
        progress: 0.5,
        time_ms: Some(100),
        margin: [0.0; 4],
        unscaled_size: None,
        morph_reach: None,
        reads_backdrop: false,
        quality_cost: 1,
        frame,
    });
    shown
}

/// Whether `pixel` is `color` with its red and blue swapped, as the test effect draws it.
#[track_caller]
fn swapped(harness: &RendererTestHarness, at: (u32, u32), color: [u8; 4], what: &str) {
    let pixel = harness.pixel(1, at.0, at.1);
    let near = |shown: u8, wanted: u8| shown.abs_diff(wanted) <= 16;
    assert!(
        near(pixel[0], color[2]) && near(pixel[2], color[0]),
        "{what} at {at:?}: {pixel:?}, not {color:?} with red and blue swapped"
    );
}

#[test]
fn a_window_effect_over_the_whole_window_reads_its_title_bar_and_draws_it_once() {
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, SIZE[0] as u32, SIZE[1] as u32)]);
        register_client_rect(&mut harness, 10, 500, [100, 60], CLIENT);
        register_client_rect(&mut harness, 11, 501, [100, 70], OTHER_CLIENT);
        let bundle = super::surface_effect_tests::prepare_bundle_with_role(
            "whole-window",
            seeddesk_render::theme_bundle::WasmTrustContext::BuiltInTheme,
            seeddesk_render::theme_bundle::BundleMaterialRole::WindowEffect,
        );
        let shader = bundle.materials[0].shader_id.0;
        harness.server.stage_prepared_theme_bundle(bundle);

        // Measured over its surface alone, the effect leaves the title bar as composed.
        harness.surfaces(1, ScenePlaneKind::Normal, false, effected(shader, None));
        let slice = harness.write_batch(&desktop(1, 0.0, true));
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(BACKGROUND),
        );
        shows(&harness, (90, 50), BAR, "the bar the effect does not read");
        swapped(&harness, (90, 90), CLIENT, "the surface the effect reads");
        assert_eq!(harness.server.window_chrome.window_image_count(), 0);

        // Measured over the whole window, the effect reads one picture of the surface and the
        // title bar together, and the bar is drawn nowhere else.
        harness.surfaces(
            1,
            ScenePlaneKind::Normal,
            false,
            effected(shader, Some(FRAME)),
        );
        next(&mut harness, 1);
        assert_eq!(
            harness.server.window_chrome.window_image_count(),
            1,
            "{tier:?}: one picture of the whole window"
        );
        swapped(&harness, (90, 50), BAR, "the bar, read by the effect");
        swapped(
            &harness,
            (90, 90),
            CLIENT,
            "the surface, read by the effect",
        );
        shows(
            &harness,
            (38, 80),
            GROUND,
            "the ring outside the window's frame, drawn nowhere else",
        );
        shows(&harness, (190, 50), OTHER_BAR, "the lower window's own bar");

        // The same window on the next frame draws the picture it holds.
        let painted = harness.server.window_chrome.painted();
        next(&mut harness, 2);
        assert_eq!(harness.server.window_chrome.painted(), painted);
        swapped(&harness, (90, 50), BAR, "the bar, still read by the effect");

        // Once the effect is over, the picture is let go of and the bar stands as composed.
        harness.surfaces(
            1,
            ScenePlaneKind::Normal,
            false,
            windows(chrome(WINDOW, FRAME), 1.0),
        );
        next(&mut harness, 3);
        assert_eq!(harness.server.window_chrome.window_image_count(), 0);
        shows(&harness, (90, 50), BAR, "the bar stands again");
        shows(&harness, (90, 90), CLIENT, "and the surface");
    }
}

#[test]
fn a_whole_window_whose_title_bar_cannot_be_pictured_takes_its_effect_on_the_surface_alone() {
    let mut harness =
        RendererTestHarness::new(RenderTier::Cpu, &[(1, SIZE[0] as u32, SIZE[1] as u32)]);
    register_client_rect(&mut harness, 10, 500, [100, 60], CLIENT);
    register_client_rect(&mut harness, 11, 501, [100, 70], OTHER_CLIENT);
    let bundle = super::surface_effect_tests::prepare_bundle_with_role(
        "whole-window",
        seeddesk_render::theme_bundle::WasmTrustContext::BuiltInTheme,
        seeddesk_render::theme_bundle::BundleMaterialRole::WindowEffect,
    );
    let shader = bundle.materials[0].shader_id.0;
    harness.server.stage_prepared_theme_bundle(bundle);
    harness.surfaces(
        1,
        ScenePlaneKind::Normal,
        false,
        effected(shader, Some(FRAME)),
    );
    // The desktop composed no title bar for it.
    let slice = harness.write_batch(&desktop(1, 0.0, false));
    let _ = harness.submit(
        FrameRequest::new(1)
            .at(1_000_000_000)
            .slice(slice)
            .background(BACKGROUND),
    );
    assert_eq!(harness.server.window_chrome.window_image_count(), 0);
    swapped(&harness, (90, 90), CLIENT, "the surface the effect reads");
    shows(&harness, (90, 50), GROUND, "no title bar is drawn for it");
}

#[test]
fn a_bent_window_effect_over_the_whole_window_bends_its_title_bar_inside_it() {
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, SIZE[0] as u32, SIZE[1] as u32)]);
        register_client_rect(&mut harness, 10, 500, [100, 60], CLIENT);
        register_client_rect(&mut harness, 11, 501, [100, 70], OTHER_CLIENT);
        let bundle = super::surface_effect_tests::prepare_bundle_with_role(
            "whole-window",
            seeddesk_render::theme_bundle::WasmTrustContext::BuiltInTheme,
            seeddesk_render::theme_bundle::BundleMaterialRole::WindowEffect,
        );
        let shader = bundle.materials[0].shader_id.0;
        harness.server.stage_prepared_theme_bundle(bundle);
        sent_bent(&mut harness, effected(shader, Some(FRAME)), 40.0);
        let slice = harness.write_batch(&desktop(1, 0.0, true));
        let _ = harness.submit(
            FrameRequest::new(1)
                .at(1_000_000_000)
                .slice(slice)
                .background(BACKGROUND),
        );
        assert_eq!(harness.server.window_chrome.window_image_count(), 1);
        // The sheet leans by 40 pixels at the top and by 30 where the bar meets the content.
        shows(
            &harness,
            (50, 50),
            GROUND,
            "nothing is left of the flat bar",
        );
        swapped(&harness, (72, 58), BAR, "the bent bar, read by the effect");
        swapped(
            &harness,
            (72, 63),
            CLIENT,
            "the bent content, read by the effect",
        );
        shows(&harness, (66, 58), GROUND, "left of the bent bar");
    }
}
