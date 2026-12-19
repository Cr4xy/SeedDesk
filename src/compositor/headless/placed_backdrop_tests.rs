//! Retained and direct GLES witnesses for backdrops placed among the shell's
//! own art, and for placed boxes cut to their clip.
use super::*;
use crate::desktop_protocol::{
    composition_identity, BackdropBlur, BoxCorner, BoxShadow, BoxShape, SceneBackdrop, SceneBox,
    ScenePresentation,
};
use crate::generation_primitives::{builders, reference};
pub(super) const OUTPUT: &str = "Virtual-1";
const SIZE: [usize; 2] = [800, 600];

pub(super) fn logical(x: i32, y: i32, width: i32, height: i32) -> SceneRect {
    SceneRect::from_logical(Rect {
        x,
        y,
        width,
        height,
    })
}

pub(super) fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(799.0, 599.0));
    session
}

/// A program's window filled with horizontal bands, and where its content
/// stands.
fn banded_window(session: &mut HeadlessSession) -> Rect {
    banded_client(session).2
}

/// [`banded_window`], with the program that drew it and its window, to
/// draw it again.
pub(super) fn banded_client(session: &mut HeadlessSession) -> (super::probe::Probe, usize, Rect) {
    let (mut client, window) = session.open_window("Placed backdrop", (320, 240));
    let id = session.window_id("Placed backdrop");
    paint_bands(session, &mut client, window, 12);
    let content = session.client_rectangle(id);
    assert!(
        content.x >= 80 && content.y >= 20 && content.right() <= 700 && content.bottom() <= 520,
        "the fixture's art stands round the window, on the screen: {content:?}"
    );
    (client, window, content)
}

/// Fills `window` with horizontal bands, `period` rows to a pair.
fn paint_bands(
    session: &mut HeadlessSession,
    client: &mut super::probe::Probe,
    window: usize,
    period: i32,
) {
    let (width, height) = client.buffer_size(window);
    let mut pixels = vec![0; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let at = (y as usize * width as usize + x as usize) * 4;
            pixels[at..at + 4].copy_from_slice(if y % period < period / 2 {
                &[230, 200, 40, 255]
            } else {
                &[20, 70, 190, 255]
            });
        }
    }
    client.draw_rgba(session, window, &pixels);
}

/// Shell art: upright stripes over the window's left edge and beside it,
/// front to back.
fn stripes(content: Rect) -> Vec<SolidSceneElement> {
    (0..25)
        .map(|index| SolidSceneElement {
            rectangle: logical(content.x - 40 + index * 8, content.y + 60, 8, 120),
            rgba: if index % 2 == 0 {
                [200, 40, 40, 255]
            } else {
                [30, 160, 60, 255]
            },
            pointer_opaque: false,
        })
        .collect()
}

fn front(content: Rect) -> SolidSceneElement {
    SolidSceneElement {
        rectangle: logical(content.x + 20, content.y + 100, 50, 30),
        rgba: [250, 250, 250, 255],
        pointer_opaque: false,
    }
}

fn frost(content: Rect) -> BackdropBlur {
    builders::backdrop_blur(
        BoxShape {
            rectangle: logical(content.x - 20, content.y + 40, 240, 160),
            corners: [BoxCorner::Radius(12 * 1024); 4],
        },
        8 * 1024,
        [20, 20, 80, 90],
    )
}

fn scene_with_front(
    front: &SolidSceneElement,
    behind: &[SolidSceneElement],
) -> Vec<SolidSceneElement> {
    let mut scene = Vec::with_capacity(behind.len() + 1);
    scene.push(front.clone());
    scene.extend(behind.iter().cloned());
    scene
}

fn placed_backdrop(value: &BackdropBlur, clip: Vec<SceneRect>) -> SceneBackdrop {
    SceneBackdrop {
        solid_elements_before: 1,
        value: value.clone(),
        clip,
    }
}

#[derive(Default)]
pub(super) struct ShellScene {
    scene: Vec<SolidSceneElement>,
    boxes: Vec<SceneBox>,
    backdrops: Vec<SceneBackdrop>,
    presentations: Option<Vec<ScenePresentation>>,
    capture_presentations: Option<Vec<ScenePresentation>>,
    window_effects: Option<Vec<String>>,
}

impl ShellScene {
    pub(super) fn new(scene: Vec<SolidSceneElement>) -> Self {
        Self {
            scene,
            ..Self::default()
        }
    }

    pub(super) fn boxes(mut self, boxes: Vec<SceneBox>) -> Self {
        self.boxes = boxes;
        self
    }

    pub(super) fn backdrops(mut self, backdrops: Vec<SceneBackdrop>) -> Self {
        self.backdrops = backdrops;
        self
    }

    pub(super) fn presentations(mut self, presentations: Vec<ScenePresentation>) -> Self {
        self.presentations = Some(presentations);
        self
    }

    pub(super) fn capture_presentations(
        mut self,
        capture_presentations: Vec<ScenePresentation>,
    ) -> Self {
        self.capture_presentations = Some(capture_presentations);
        self
    }

    pub(super) fn both_presentations(mut self, presentations: Vec<ScenePresentation>) -> Self {
        self.presentations = Some(presentations.clone());
        self.capture_presentations = Some(presentations);
        self
    }

    pub(super) fn window_effects(mut self, window_effects: Vec<String>) -> Self {
        self.window_effects = Some(window_effects);
        self
    }

    pub(super) fn install(self, session: &mut HeadlessSession) -> Result<()> {
        let before = session.runtime.wayland.desktop_snapshot();
        let mut after = before.clone();
        after.appearance.background_rgba = [40, 40, 40, 255];
        after.appearance.foreground.clear();
        after.background.clear();
        after.background_rasters.clear();
        after.background_id = composition_identity(&[], &[]);
        after.scene = self.scene;
        after.scene_rasters.clear();
        after.scene_id = composition_identity(&after.scene, &after.scene_rasters);
        after.capture_scene = after.scene.clone();
        after.capture_scene_rasters.clear();
        after.capture_scene_id = after.scene_id;
        after.appearance.gpu_scene.scene_boxes = self.boxes.clone();
        after.appearance.gpu_scene.capture_boxes = self.boxes;
        after.appearance.gpu_scene.scene_backdrops = self.backdrops.clone();
        after.appearance.gpu_scene.capture_backdrops = self.backdrops;
        if let Some(presentations) = self.presentations {
            after.appearance.gpu_scene.scene_presentations = presentations;
        }
        if let Some(capture_presentations) = self.capture_presentations {
            after.appearance.gpu_scene.capture_presentations = capture_presentations;
        }
        if let Some(window_effects) = self.window_effects {
            after.appearance.gpu_scene.window_effects = window_effects;
        }
        let after = session.runtime.prepare_gpu_migration(&before, after)?;
        session.runtime.apply_desktop_state(&after);
        Ok(())
    }
}

pub(super) fn canvas(pixels: &mut [u8]) -> reference::RgbaCanvas<'_> {
    reference::RgbaCanvas {
        pixels,
        size: [SIZE[0] as u32, SIZE[1] as u32],
        viewport: logical(0, 0, SIZE[0] as i32, SIZE[1] as i32),
        scale_percent: 100,
    }
}

/// `drawn` where one of `clip` holds the pixel, `under` elsewhere.
fn kept(under: &[u8], drawn: &[u8], clip: &[SceneRect]) -> Vec<u8> {
    let mut pixels = under.to_vec();
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            let point = point(x as f64 + 0.5, y as f64 + 0.5);
            if clip.is_empty() || clip.iter().any(|rectangle| rectangle.contains(point)) {
                let at = (y * SIZE[0] + x) * 4;
                pixels[at..at + 4].copy_from_slice(&drawn[at..at + 4]);
            }
        }
    }
    pixels
}

fn fronted(mut pixels: Vec<u8>, front: &SolidSceneElement) -> Vec<u8> {
    let r = front.rectangle;
    let unit = SCENE_UNITS_PER_PIXEL;
    for y in r.y / unit..(r.y + r.height) / unit {
        for x in r.x / unit..(r.x + r.width) / unit {
            let at = (y as usize * SIZE[0] + x as usize) * 4;
            pixels[at..at + 4].copy_from_slice(&front.rgba);
        }
    }
    pixels
}

/// What a frame holds with `blur` placed behind `front` over `under`, the
/// frame without either, kept inside `clip`.
fn frosted(
    under: &[u8],
    blur: &BackdropBlur,
    clip: &[SceneRect],
    front: &SolidSceneElement,
) -> Vec<u8> {
    let mut blurred = under.to_vec();
    reference::draw_backdrop_blur_linear(&mut canvas(&mut blurred), blur).unwrap();
    fronted(kept(under, &blurred, clip), front)
}

/// Every pixel away from the pointer's corner within `tolerance` of the
/// reference.
#[track_caller]
pub(super) fn matches(actual: &[u8], wanted: &[u8], tolerance: u8, context: &str) {
    for y in 0..SIZE[1] - 40 {
        for x in 0..SIZE[0] - 40 {
            let at = (y * SIZE[0] + x) * 4;
            assert!(
                actual[at..at + 4]
                    .iter()
                    .zip(&wanted[at..at + 4])
                    .all(|(a, b)| a.abs_diff(*b) <= tolerance),
                "{context}: pixel at {x},{y} is {:?}, the reference {:?}",
                &actual[at..at + 4],
                &wanted[at..at + 4]
            );
        }
    }
}

pub(super) fn render_whole(session: &mut HeadlessSession) -> Vec<u8> {
    let token = session.submit_render_with_age(OUTPUT, Some(0));
    session.complete_render(token).pixels
}

fn render_direct_shell(session: &mut HeadlessSession) -> Vec<u8> {
    session
        .runtime
        .software_rendering
        .as_mut()
        .unwrap()
        .force_direct_shell = true;
    let pixels = render_whole(session);
    session
        .runtime
        .software_rendering
        .as_mut()
        .unwrap()
        .force_direct_shell = false;
    pixels
}

#[track_caller]
fn assert_frames_match(
    session: &mut HeadlessSession,
    count: usize,
    wanted: &[u8],
    tolerance: u8,
    prefix: &str,
) {
    for frame in 0..count {
        matches(
            &session.render_output(OUTPUT).pixels,
            wanted,
            tolerance,
            &format!("{prefix} {frame}"),
        );
    }
}

#[track_caller]
fn assert_reblurred_matches_capture(
    session: &mut HeadlessSession,
    blur_msg: &str,
    label: &str,
) -> Vec<u8> {
    let frame = session.render_output(OUTPUT).pixels;
    assert_eq!(blurs(), (1, 0), "{blur_msg}");
    matches(&frame, &capture(session, false), 0, label);
    let _ = blurs();
    frame
}

pub(super) fn capture(session: &mut HeadlessSession, public: bool) -> Vec<u8> {
    session
        .runtime
        .test_desktop_capture_pixels(
            Rect {
                x: 0,
                y: 0,
                width: SIZE[0] as i32,
                height: SIZE[1] as i32,
            },
            public,
        )
        .unwrap()
        .2
}

#[test]
fn placed_backdrops_blur_the_shell_art_and_clients_behind_them_like_the_reference() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let content = banded_window(&mut session);
    let behind = stripes(content);
    let front = front(content);
    ShellScene::new(behind.clone())
        .install(&mut session)
        .unwrap();
    let under = session.render_output(OUTPUT).pixels;
    let blur = frost(content);
    let scene = scene_with_front(&front, &behind);

    ShellScene::new(scene.clone())
        .backdrops(vec![placed_backdrop(&blur, Vec::new())])
        .install(&mut session)
        .unwrap();
    let wanted = frosted(&under, &blur, &[], &front);
    assert_frames_match(&mut session, 3, &wanted, 3, "retained frame");
    for public in [false, true] {
        matches(&capture(&mut session, public), &wanted, 3, "capture");
    }
    matches(
        &render_direct_shell(&mut session),
        &wanted,
        3,
        "direct GLES",
    );

    let half = logical(content.x - 20, content.y + 40, 120, 160);
    ShellScene::new(scene.clone())
        .backdrops(vec![placed_backdrop(&blur, vec![half])])
        .install(&mut session)
        .unwrap();
    matches(
        &session.render_output(OUTPUT).pixels,
        &frosted(&under, &blur, &[half], &front),
        3,
        "clipped",
    );

    // Taken away, the layers it cut fold back into one composition, and
    // the partial repaint that follows is the whole frame's.
    ShellScene::new(scene.clone())
        .install(&mut session)
        .unwrap();
    let partial = session.render_output(OUTPUT).pixels;
    matches(&partial, &fronted(under.clone(), &front), 0, "gone");
    assert_eq!(partial, render_whole(&mut session));

    let refused = |session: &mut HeadlessSession, placement: SceneBackdrop| {
        ShellScene::new(scene.clone())
            .backdrops(vec![placement])
            .install(session)
            .is_err()
    };
    let mut past = placed_backdrop(&blur, Vec::new());
    past.solid_elements_before = scene.len() as u32 + 1;
    assert!(
        refused(&mut session, past),
        "an insertion point past the scene"
    );
    assert!(
        refused(
            &mut session,
            placed_backdrop(
                &blur,
                vec![half, logical(content.x, content.y + 40, 120, 160)]
            )
        ),
        "overlapping clip rectangles"
    );
    assert!(
        refused(
            &mut session,
            placed_backdrop(&blur, vec![logical(790, 0, 20, 20)])
        ),
        "a clip off every output"
    );
}

#[test]
fn placed_boxes_draw_only_inside_their_clip_and_may_reach_past_the_screen() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let content = banded_window(&mut session);
    let behind = stripes(content);
    ShellScene::new(behind.clone())
        .install(&mut session)
        .unwrap();
    let under = session.render_output(OUTPUT).pixels;
    let plate = |rectangle: SceneRect| {
        let mut value = builders::shaped_box(rectangle, [140, 30, 180, 230]);
        value.shape.corners = [BoxCorner::Radius(16 * 1024); 4];
        value.border_width = 2 * 1024;
        value.border_rgba = [30, 160, 200, 255];
        value.shadow = Some(BoxShadow {
            rgba: [0, 0, 0, 150],
            blur_radius: 8 * 1024,
            offset: [4 * 1024, 3 * 1024],
        });
        value
    };
    // One cut round what stands right of it, and one hanging off the
    // screen's left edge whose glow alone reaches onto it.
    let inside = plate(logical(content.x - 30, content.y + 30, 110, 90));
    let inside_clip = vec![
        logical(content.x - 70, content.y - 10, 90, 170),
        logical(content.x + 20, content.y - 10, 80, 40),
    ];
    let hanging = plate(logical(-100, 400, 104, 80));
    let hanging_clip = vec![logical(0, 360, 60, 160)];
    let boxes = vec![
        SceneBox {
            solid_elements_before: 0,
            value: inside.clone(),
            clip: inside_clip.clone(),
        },
        SceneBox {
            solid_elements_before: 0,
            value: hanging.clone(),
            clip: hanging_clip.clone(),
        },
    ];
    let mut wanted = under.clone();
    for (value, clip) in [(&hanging, &hanging_clip), (&inside, &inside_clip)] {
        let mut drawn = wanted.clone();
        reference::draw_shaped_box_linear(&mut canvas(&mut drawn), value).unwrap();
        wanted = kept(&wanted, &drawn, clip);
    }
    ShellScene::new(behind.clone())
        .boxes(boxes.clone())
        .install(&mut session)
        .unwrap();
    assert_frames_match(&mut session, 2, &wanted, 2, "retained frame");
    matches(
        &render_direct_shell(&mut session),
        &wanted,
        2,
        "direct GLES",
    );
    matches(&capture(&mut session, true), &wanted, 2, "capture");

    let whole = vec![SceneBox {
        clip: Vec::new(),
        ..boxes[1].clone()
    }];
    assert!(
        ShellScene::new(behind.clone())
            .boxes(whole)
            .install(&mut session)
            .is_err(),
        "a box drawn whole stays on one output"
    );
    let too_many = vec![SceneBox {
        clip: (0..=crate::desktop_protocol::MAX_PLACEMENT_CLIPS as i32)
            .map(|index| logical(index * 2, 0, 1, 1))
            .collect(),
        ..boxes[0].clone()
    }];
    assert!(ShellScene::new(behind)
        .boxes(too_many)
        .install(&mut session)
        .is_err());
}

/// How often the broker composed and blurred a placed backdrop, and how
/// often it drew the blur it kept, since it was last asked.
fn blurs() -> (u64, u64) {
    let report = crate::performance::recorder().take().report();
    let count = |name: &str| report.counters.get(name).copied().unwrap_or(0);
    (count("backdrop_blurs"), count("backdrop_blurs_kept"))
}

/// Draws a frame into every render target, and answers whether the frame
/// after them repainted nothing.
fn settled(session: &mut HeadlessSession) -> bool {
    for _ in 0..3 {
        let _ = session.render_output(OUTPUT);
    }
    session.render_output(OUTPUT).damage.is_empty()
}

/// Cached blur is reused across front-art moves, clip changes, and full redraws (idle frames
/// repaint nothing); changes to windows/art behind the backdrop or its tint re-blur, and captures
/// always blur afresh.
#[test]
fn a_placed_backdrop_is_blurred_again_only_when_what_stands_behind_it_changes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window, content) = banded_client(&mut session);
    let behind = stripes(content);
    let front = front(content);
    ShellScene::new(behind.clone())
        .install(&mut session)
        .unwrap();
    let under = session.render_output(OUTPUT).pixels;
    let blur = frost(content);

    ShellScene::new(scene_with_front(&front, &behind))
        .backdrops(vec![placed_backdrop(&blur, Vec::new())])
        .install(&mut session)
        .unwrap();
    let _ = blurs();
    let wanted = frosted(&under, &blur, &[], &front);
    matches(
        &session.render_output(OUTPUT).pixels,
        &wanted,
        3,
        "first frame",
    );
    assert_eq!(blurs(), (1, 0), "the first frame blurs what stands behind");
    assert!(
        settled(&mut session),
        "a veil standing still repaints nothing"
    );
    matches(&render_whole(&mut session), &wanted, 3, "redrawn whole");
    assert_eq!(blurs(), (0, 5), "frames standing still draw the kept blur");
    let fresh = capture(&mut session, false);
    matches(
        &session.render_output(OUTPUT).pixels,
        &fresh,
        0,
        "the kept blur is what blurring afresh draws",
    );
    assert_eq!(blurs(), (1, 1), "a capture blurs afresh");

    let moved = SolidSceneElement {
        rectangle: logical(content.x + 120, content.y + 100, 50, 30),
        ..front.clone()
    };
    ShellScene::new(scene_with_front(&moved, &behind))
        .backdrops(vec![placed_backdrop(&blur, Vec::new())])
        .install(&mut session)
        .unwrap();
    let frame = session.render_output(OUTPUT);
    assert!(!frame.damage.is_empty(), "the art in front repaints");
    matches(
        &frame.pixels,
        &frosted(&under, &blur, &[], &moved),
        3,
        "art in front moved",
    );
    assert!(settled(&mut session));
    assert_eq!(blurs(), (0, 5), "art in front of the veil keeps its blur");

    let half = logical(content.x - 20, content.y + 40, 120, 160);
    ShellScene::new(scene_with_front(&moved, &behind))
        .backdrops(vec![placed_backdrop(&blur, vec![half])])
        .install(&mut session)
        .unwrap();
    let wanted = frosted(&under, &blur, &[half], &moved);
    assert_frames_match(&mut session, 3, &wanted, 3, "cut anew, frame");
    assert!(settled(&mut session));
    assert_eq!(blurs(), (0, 7), "a veil cut anew keeps its blur");

    paint_bands(&mut session, &mut client, window, 20);
    let frame = assert_reblurred_matches_capture(
        &mut session,
        "a program drawing behind is blurred again",
        "program drew",
    );
    assert_ne!(frame, wanted, "what the program drew shows through");

    let mut recoloured = behind.clone();
    recoloured[3].rgba = [250, 250, 30, 255];
    ShellScene::new(scene_with_front(&moved, &recoloured))
        .backdrops(vec![placed_backdrop(&blur, vec![half])])
        .install(&mut session)
        .unwrap();
    assert_reblurred_matches_capture(
        &mut session,
        "art behind the veil is blurred again",
        "art behind changed",
    );

    let mut tinted = blur.clone();
    tinted.tint = [80, 20, 20, 120];
    ShellScene::new(scene_with_front(&moved, &recoloured))
        .backdrops(vec![placed_backdrop(&tinted, vec![half])])
        .install(&mut session)
        .unwrap();
    assert_reblurred_matches_capture(&mut session, "a new tint is blurred again", "tint changed");
}

#[test]
fn a_backdrop_placed_over_a_held_picture_blurs_it_and_the_art_behind_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let _ = session.render_output(OUTPUT);
    // Print holds the desktop's picture and opens the snipping tool over it.
    session.tap(99);
    assert!(session
        .runtime
        .wayland
        .desktop_appearance
        .held_desktop_frame
        .is_some_and(|held| held.presented));
    let content = Rect {
        x: 200,
        y: 150,
        width: 320,
        height: 240,
    };
    let behind = stripes(content);
    let front = front(content);
    ShellScene::new(behind.clone())
        .install(&mut session)
        .unwrap();
    let under = session.render_output(OUTPUT).pixels;
    let blur = frost(content);
    ShellScene::new(scene_with_front(&front, &behind))
        .backdrops(vec![placed_backdrop(&blur, Vec::new())])
        .install(&mut session)
        .unwrap();
    assert!(session
        .runtime
        .wayland
        .desktop_appearance
        .held_desktop_frame
        .is_some());
    matches(
        &session.render_output(OUTPUT).pixels,
        &frosted(&under, &blur, &[], &front),
        3,
        "over the held picture",
    );
}

/// Admitting a candidate's shell textures composes none of its art, so a
/// request that draws nothing new reports no scene damage.
#[test]
fn admitting_a_candidates_shell_textures_reports_no_scene_damage() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let content = banded_window(&mut session);
    let blur = frost(content);
    ShellScene::new(scene_with_front(&front(content), &stripes(content)))
        .backdrops(vec![placed_backdrop(&blur, Vec::new())])
        .install(&mut session)
        .unwrap();
    let _ = session.render_output(OUTPUT);
    assert!(
        session
            .runtime
            .software_rendering
            .as_ref()
            .unwrap()
            .raster_textures
            .source_paths_ready(),
        "nothing is admitted until the native programs are ready"
    );
    let before = session.runtime.wayland.desktop_snapshot();
    let _ = crate::performance::recorder().take();
    session
        .runtime
        .prepare_gpu_migration(&before, before.clone())
        .unwrap();
    let report = crate::performance::recorder().take().report();
    assert!(
        report.phases.contains_key("gpu_program_prepare"),
        "the admission did not run"
    );
    for counter in [
        "scene_runs_changed",
        "scene_damage_rects",
        "scene_damage_pixels",
    ] {
        assert_eq!(
            report.counters.get(counter).copied().unwrap_or(0),
            0,
            "{counter}"
        );
    }
}
