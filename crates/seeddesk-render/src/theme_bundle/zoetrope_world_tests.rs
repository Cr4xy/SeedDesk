//! Zoetrope's world module: the barrier print it draws in the room beside a window's name, which
//! pose shows where a window stands, that it never wakes, what it costs however many windows are
//! open, and that it is an ordinary theme's module in every respect.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{
    named, AssetDecodeBudgets, BundleChromeSlotKind, RequiredBuiltInPermissions,
    RequiredBundlePermissions, RequiredDesktopOperations,
};
use seeddesk_scene::{
    ColorRgba, FillRule, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    StrokeJoin, TileCacheHint, Transform3D, VectorFill, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    AnonymizedWindowRect, ChromeSlot, ChromeSlotKind, DecorationLayer, HostProtectedZones,
    OutputSnapshot, ProtectedZoneKind, SandboxPlanePolicy, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_CHROME_SLOTS,
    MAX_CHROME_SLOT_CLIPS, MAX_SANDBOX_NODES, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
    MAX_SANDBOX_VECTOR_PATHS_PER_FRAME, SANDBOX_FRAME_FILL_OUTPUTS,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

/// Logical pixels between two poses, and how many there are.
const PITCH: f32 = 8.0;
const CYCLE: f32 = PITCH * 12.0;
/// The plates a print is drawn in, each one path.
const PLATES: usize = 16;
/// What one print costs: its group, the paper and its plates; and its paths' commands.
const PRINT_NODES: usize = 2 + PLATES;
const PRINT_COMMANDS: usize = 332;
/// The prints one picture holds at most, within half of every budget a frame has.
const MOST_PRINTS: usize = 6;
/// The most fuel a picture takes, the interpreter's translating of the module included.
const MOST_RENDER_FUEL: u64 = 450_000;
/// The paper's ink, the hills' and the cat's.
const PAPER: [u8; 3] = [0x13, 0x23, 0x43];
const HILLS: [u8; 3] = [0x40, 0x49, 0x73];
const ORANGE: [u8; 3] = [0xff, 0x70, 0x2a];
const DISPLAY: [f32; 4] = [0.0, 0.0, 1_920.0, 1_080.0];
/// A title bar's room as the desktop measures it: four times as wide as it is high.
const ROOM: [f32; 2] = [144.0, 36.0];

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap()
}

fn renderer(tier: RenderTier) -> SceneRenderer {
    let config = SceneRendererConfig {
        allow_software_vulkan: true,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    };
    SceneRenderer::with_tier(tier, config).unwrap()
}

fn prepared() -> PreparedThemeBundle {
    prepare_shipped_bundle("zoetrope", &worker(), &mut renderer(RenderTier::Cpu)).unwrap()
}

fn built_in() -> WorldVmFactory {
    let prepared = prepared();
    assert!(prepared.module.is_none());
    assert!(prepared.materials.is_empty());
    prepared.world_module.expect("Zoetrope's module is a world")
}

/// The same files as an external asset repository's theme under `name`, approved by its digest.
fn prepared_from_a_repository(name: &str) -> PreparedThemeBundle {
    let compiled = shipped_theme_wasm("zoetrope").unwrap();
    let mut theme = named("zoetrope").unwrap();
    theme.name = name.to_owned();
    let wasm = theme
        .bundle
        .as_mut()
        .and_then(|bundle| bundle.wasm.as_mut())
        .unwrap();
    wasm.sha256 = compiled.sha256.to_owned();
    wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: true,
    };
    let source = shipped_bundle_source("zoetrope").unwrap();
    let probe = &mut renderer(RenderTier::Cpu);
    let prepared = ThemeBundleLoader::prepare(theme, trust, &source, &worker(), probe).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared
}

const NORMAL: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

fn policy(accessibility: AccessibilityOverrides) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

/// The room beside the name of window `id`, whose top left corner stands at `window` in the
/// session, `room` its place in the session too, as handed to the display at `origin`, showing
/// whole.
fn title(id: u64, origin: [f32; 2], window: [f32; 2], room: [f32; 4]) -> ChromeSlot {
    let bounds = RectF::new(room[0] - origin[0], room[1] - origin[1], room[2], room[3]);
    ChromeSlot {
        slot_id: (2 << 48) | id,
        kind: ChromeSlotKind::WindowTitleSpare,
        edge_flags: 0,
        bounds,
        anchor: [window[0] - origin[0], window[1] - origin[1], 0.0, 0.0],
        visible_clips: vec![bounds],
        linked_controls: Vec::new(),
        active_control_index: None,
        anonymized_target_id: id,
    }
}

/// A window `id` at `x`, `y` in the session with its room at the usual place in its title bar.
fn titled(id: u64, origin: [f32; 2], x: f32, y: f32) -> ChromeSlot {
    title(id, origin, [x, y], [x + 180.0, y + 4.0, ROOM[0], ROOM[1]])
}

/// The room of a window whose left edge stands at `x` in the session, wherever that is, shown at
/// one place on the display at `origin`: only where the window stands chooses the pose.
fn posed(id: u64, origin: [f32; 2], x: f32) -> ChromeSlot {
    let room = [origin[0] + 300.0, origin[1] + 300.0, ROOM[0], ROOM[1]];
    title(id, origin, [x, origin[1] + 296.0], room)
}

/// The same slot showing in `pieces` pieces, as where other windows stand over its title bar.
fn in_pieces(mut slot: ChromeSlot, pieces: usize) -> ChromeSlot {
    let bounds = slot.bounds;
    let width = bounds.width / pieces as f32;
    slot.visible_clips = (0..pieces)
        .map(|piece| {
            RectF::new(
                bounds.x + width * piece as f32,
                bounds.y,
                width - 1.0,
                bounds.height,
            )
        })
        .collect();
    slot
}

fn window(id: u64, rect: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect,
        focused: id == 1,
    }
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
}

impl Desk {
    fn new(factory: WorldVmFactory) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(policy(NORMAL));
        runner.install(Some(factory));
        let mut desk = Self {
            runner,
            now: 1_000.0,
        };
        desk.open(&[window(1, [100.0, 100.0, 600.0, 400.0])]);
        desk
    }

    /// Has these windows open, telling the world of each.
    fn open(&mut self, windows: &[AnonymizedWindowRect]) {
        for open in windows {
            self.runner.push_event(WorldEvent::WindowMoved {
                window_id: open.id,
                rect: open.rect,
                velocity: [0.0; 2],
                timestamp_ms: self.now,
            });
        }
        self.runner.set_window_rects(windows);
        self.tick(16.0);
    }

    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    /// The picture of output `output_id` at `display`, its title text a host zone, with these
    /// slots, whatever was left out of it.
    fn drawn_on(
        &self,
        output_id: u32,
        display: [f32; 4],
        scale: f32,
        slots: Vec<ChromeSlot>,
    ) -> Arc<OutputSnapshot> {
        self.requested(output_id, display, scale, slots)
            .expect("a picture")
    }

    /// The same, or none where the host asks the world for no picture at all.
    fn requested(
        &self,
        output_id: u32,
        display: [f32; 4],
        scale: f32,
        slots: Vec<ChromeSlot>,
    ) -> Option<Arc<OutputSnapshot>> {
        let [x, y, width, height] = display;
        let mut protected = HostProtectedZones::default();
        protected.push(
            ProtectedZoneKind::HostText,
            RectF::new(0.0, 0.0, width, height),
        );
        protected.set_chrome_slots(slots);
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport: RectF::new(x, y, width, height),
                scale_factor: scale,
                protected,
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.runner.latest_snapshot(output_id)
    }

    /// The same, where everything drawn must have been kept.
    fn picture_on(
        &self,
        output_id: u32,
        display: [f32; 4],
        scale: f32,
        slots: Vec<ChromeSlot>,
    ) -> Arc<OutputSnapshot> {
        let picture = self.drawn_on(output_id, display, scale, slots);
        let stats = &picture.stats;
        let what = format!("{display:?} at {scale}: {stats:?}");
        assert_eq!(stats.stripped_spoof_overlap, 0, "{what}");
        assert_eq!(stats.stripped_over_budget, 0, "{what}");
        assert_eq!(stats.stripped_disallowed_layer, 0, "{what}");
        assert_eq!(stats.stripped_forbidden_kind, 0, "{what}");
        assert_eq!(stats.stripped_offscreen, 0, "{what}");
        assert!(picture.fuel_used <= MOST_RENDER_FUEL, "{what}");
        picture
    }

    fn picture(&self, slots: Vec<ChromeSlot>) -> Arc<OutputSnapshot> {
        self.picture_on(1, DISPLAY, 1.0, slots)
    }
}

/// One plate as drawn: its ink and its polygons' vertices.
#[derive(Clone, Debug, PartialEq)]
struct Plate {
    ink: [u8; 3],
    polygons: Vec<Vec<[f32; 2]>>,
}

fn ink(fill: Option<VectorFill>) -> [u8; 3] {
    let Some(VectorFill::Solid(ColorRgba([r, g, b, a]))) = fill else {
        panic!("a plate is one solid ink: {fill:?}");
    };
    assert_eq!(a, 1.0);
    [r, g, b].map(|channel| (channel * 255.0).round() as u8)
}

fn polygons(commands: &[VectorPathCommand]) -> Vec<Vec<[f32; 2]>> {
    let mut polygons: Vec<Vec<[f32; 2]>> = Vec::new();
    for command in commands {
        match *command {
            VectorPathCommand::MoveTo { x, y } => polygons.push(vec![[x, y]]),
            VectorPathCommand::LineTo { x, y } => polygons.last_mut().unwrap().push([x, y]),
            VectorPathCommand::Close => {}
            ref other => panic!("a print has only straight edges: {other:?}"),
        }
    }
    polygons
}

/// What a picture prints, slot by slot in the order drawn: the paper's place and the plates.
fn prints(picture: &OutputSnapshot) -> Vec<(u64, RectF, Vec<Plate>)> {
    let mut prints: Vec<(u64, RectF, Vec<Plate>)> = Vec::new();
    for drawn in &picture.decorations {
        let Some(slot) = drawn.chrome_slot else {
            panic!("nothing is drawn outside a slot: {drawn:?}");
        };
        assert_eq!(drawn.layer, DecorationLayer::WindowChromeDecoration);
        match &drawn.node.kind {
            NodeKind::Group { .. } => {
                assert!(drawn.parent_id.is_none());
                prints.push((slot, RectF::new(0.0, 0.0, 0.0, 0.0), Vec::new()));
            }
            NodeKind::SdfBox { bounds, .. } => {
                let print = prints.last_mut().unwrap();
                assert_eq!(print.0, slot);
                print.1 = *bounds;
            }
            NodeKind::VectorPath {
                commands,
                fill,
                stroke,
                fill_rule,
                ..
            } => {
                assert_eq!(*fill_rule, FillRule::NonZero);
                assert!(stroke.is_none_or(|stroke| stroke.join == StrokeJoin::Bevel));
                let print = prints.last_mut().unwrap();
                assert_eq!(print.0, slot);
                print.2.push(Plate {
                    ink: ink(*fill),
                    polygons: polygons(commands),
                });
            }
            other => panic!("a print is paper and plates: {other:?}"),
        }
    }
    prints
}

/// The plates of the only print of `picture`, in the room's own coordinates.
fn plates(picture: &OutputSnapshot) -> Vec<Plate> {
    let mut prints = prints(picture);
    assert_eq!(prints.len(), 1);
    let (_, paper, plates) = prints.remove(0);
    plates
        .into_iter()
        .map(|plate| Plate {
            ink: plate.ink,
            polygons: plate
                .polygons
                .into_iter()
                .map(|polygon| {
                    polygon
                        .into_iter()
                        .map(|[x, y]| [x - paper.x, y - paper.y])
                        .collect()
                })
                .collect(),
        })
        .collect()
}

fn assert_alike(a: &[Plate], b: &[Plate], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}");
    for (a, b) in a.iter().zip(b) {
        assert_eq!(a.ink, b.ink, "{what}");
        assert_eq!(a.polygons.len(), b.polygons.len(), "{what}");
        for (a, b) in a.polygons.iter().zip(&b.polygons) {
            assert_eq!(a.len(), b.len(), "{what}");
            for (a, b) in a.iter().zip(b) {
                let apart = (a[0] - b[0]).abs().max((a[1] - b[1]).abs());
                assert!(apart < 1e-3, "{what}: {a:?} {b:?}");
            }
        }
    }
}

/// The plates of a window at session `x`, its room on the main display.
fn at(desk: &Desk, x: f32) -> Vec<Plate> {
    plates(&desk.picture(vec![posed(1, [0.0; 2], x)]))
}

/// Every plate of `picture`, each print's moved back from its display at `origin` to the session.
fn session_plates(picture: &OutputSnapshot, origin: [f32; 2]) -> Vec<Plate> {
    prints(picture)
        .into_iter()
        .flat_map(|(_, _, plates)| plates)
        .map(|plate| Plate {
            ink: plate.ink,
            polygons: plate
                .polygons
                .into_iter()
                .map(|polygon| {
                    polygon
                        .into_iter()
                        .map(|[x, y]| [x + origin[0], y + origin[1]])
                        .collect()
                })
                .collect(),
        })
        .collect()
}

fn same_plate(a: &Plate, b: &Plate) -> bool {
    a.ink == b.ink
        && a.polygons.len() == b.polygons.len()
        && a.polygons.iter().zip(&b.polygons).all(|(a, b)| {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| (a[0] - b[0]).abs().max((a[1] - b[1]).abs()) < 1e-2)
        })
}

/// The signed area of a polygon, positive where it runs clockwise on a display (y down); counted
/// from its first vertex, which keeps the precision far from the display's origin.
fn signed_area(polygon: &[[f32; 2]]) -> f32 {
    let [x0, y0] = polygon[0];
    let local: Vec<[f32; 2]> = polygon.iter().map(|[x, y]| [x - x0, y - y0]).collect();
    let next = local.iter().cycle().skip(1);
    local
        .iter()
        .zip(next)
        .map(|(a, b)| a[0] * b[1] - b[0] * a[1])
        .sum::<f32>()
        / 2.0
}

#[test]
fn the_slit_shows_each_of_twelve_poses_in_turn_as_a_window_moves_by_its_pitch() {
    let desk = Desk::new(built_in());
    let start = 400.0;
    let poses: Vec<_> = (0..12)
        .map(|pose| at(&desk, start + PITCH * pose as f32))
        .collect();
    for (index, pose) in poses.iter().enumerate() {
        assert_eq!(pose.len(), PLATES);
        let commands: usize = pose
            .iter()
            .flat_map(|plate| &plate.polygons)
            .map(|polygon| polygon.len() + 1)
            .sum();
        assert_eq!(commands, PRINT_COMMANDS);
        // Each pose differs from every other: twelve of them.
        for other in &poses[..index] {
            assert_ne!(pose, other, "pose {index}");
        }
    }
    // The still plates stand where they are in every pose; the moving ones do not.
    let still = (0..PLATES)
        .filter(|plate| poses.iter().all(|pose| pose[*plate] == poses[0][*plate]))
        .count();
    assert!((4..PLATES).contains(&still), "{still}");
    // A full turn later, and a full turn before, the slit shows the same pose.
    for turns in [-3.0, -1.0, 1.0, 40.0] {
        assert_alike(
            &at(&desk, start + CYCLE * turns),
            &poses[0],
            &format!("{turns}"),
        );
    }
    // Between two registrations each vertex lies between its places in the two poses: a quarter
    // of the way after two pixels, halfway after four.
    for (pixels, share) in [(2.0, 0.25), (4.0, 0.5), (6.0, 0.75)] {
        for pose in [0, 7, 11] {
            let between = at(&desk, start + PITCH * pose as f32 + pixels);
            let [a, b] = [&poses[pose], &poses[(pose + 1) % 12]];
            let expected: Vec<Plate> = a
                .iter()
                .zip(b)
                .map(|(a, b)| Plate {
                    ink: a.ink,
                    polygons: a
                        .polygons
                        .iter()
                        .zip(&b.polygons)
                        .map(|(a, b)| {
                            a.iter()
                                .zip(b)
                                .map(|(a, b)| {
                                    [0, 1].map(|axis| a[axis] + (b[axis] - a[axis]) * share)
                                })
                                .collect()
                        })
                        .collect(),
                })
                .collect();
            assert_alike(&between, &expected, &format!("{pixels} past pose {pose}"));
        }
    }
}

#[test]
fn the_print_is_the_drawing_s_own_scaled_into_the_room() {
    let desk = Desk::new(built_in());
    // The paper first, over all of the room, then the hills along its foot in their ink.
    let slot = posed(1, [0.0; 2], 0.0);
    let picture = desk.picture(vec![slot.clone()]);
    let [(id, paper, plates)] = &prints(&picture)[..] else {
        panic!("one print");
    };
    assert_eq!(*id, slot.slot_id);
    assert_eq!(*paper, slot.bounds);
    let paper_ink = picture
        .decorations
        .iter()
        .find_map(|drawn| match drawn.node.kind {
            NodeKind::SdfBox {
                fill: seeddesk_scene::BoxFill::Solid(ColorRgba([r, g, b, _])),
                ..
            } => Some([r, g, b].map(|channel| (channel * 255.0).round() as u8)),
            _ => None,
        });
    assert_eq!(paper_ink, Some(PAPER));
    let scale = ROOM[0] / 512.0;
    let hills: Vec<[f32; 2]> = [
        [0, 86],
        [32, 60],
        [55, 75],
        [95, 67],
        [146, 93],
        [192, 83],
        [270, 96],
        [383, 87],
        [419, 70],
        [434, 77],
        [487, 43],
        [512, 55],
        [512, 128],
        [0, 128],
    ]
    .iter()
    .map(|[x, y]| [x, y].map(|v| *v as f32 * scale))
    .collect();
    let drawn = plates.first().unwrap();
    assert_eq!(drawn.ink, HILLS);
    let room = |polygon: &Vec<[f32; 2]>| -> Vec<[f32; 2]> {
        polygon
            .iter()
            .map(|[x, y]| [x - paper.x, y - paper.y])
            .collect()
    };
    assert_alike(
        &[Plate {
            ink: HILLS,
            polygons: vec![room(&drawn.polygons[0])],
        }],
        &[Plate {
            ink: HILLS,
            polygons: vec![hills],
        }],
        "the hills",
    );
    // A moving part, the last drawn, in its first two poses and halfway between them: a window at
    // 0 shows pose 1 one pitch later.
    let part = |x: f32| at(&desk, x).last().unwrap().polygons[0].clone();
    let drawing = |points: [[u16; 2]; 3]| -> Vec<[f32; 2]> {
        points
            .iter()
            .map(|[x, y]| [f32::from(*x) * scale, f32::from(*y) * scale])
            .collect()
    };
    for (x, expected) in [
        (0.0, drawing([[318, 5], [336, 20], [325, 27]])),
        (8.0, drawing([[318, 9], [336, 24], [325, 31]])),
        (88.0, drawing([[318, 2], [336, 17], [325, 24]])),
        (-4.0, {
            let mut halfway = drawing([[318, 2], [336, 17], [325, 24]]);
            for (point, first) in halfway
                .iter_mut()
                .zip(drawing([[318, 5], [336, 20], [325, 27]]))
            {
                *point = [0, 1].map(|axis| (point[axis] + first[axis]) / 2.0);
            }
            halfway
        }),
    ] {
        let ink = at(&desk, x).last().unwrap().ink;
        assert_eq!(ink, PAPER, "the cat's eyes are cut from the paper");
        assert_alike(
            &[Plate {
                ink,
                polygons: vec![part(x)],
            }],
            &[Plate {
                ink,
                polygons: vec![expected],
            }],
            &format!("at {x}"),
        );
    }
}

/// Four displays beside and above one another.
const DISPLAYS: [[f32; 4]; 4] = [
    [-1_920.0, 0.0, 1_920.0, 1_080.0],
    [0.0, 0.0, 1_920.0, 1_080.0],
    [0.0, -1_440.0, 2_560.0, 1_440.0],
    [1_920.0, 0.0, 1_920.0, 1_080.0],
];

#[test]
fn a_window_shows_one_print_across_displays_and_moves_on_without_a_jump() {
    let desk = Desk::new(built_in());
    // The same window shows the same pose on any display, wherever the display stands, and left
    // of the session's origin it wraps as anywhere else.
    for x in [-1_000.0, -5.0, -1.0, 0.0, 3.0, 950.0, 1_919.0, 2_400.0] {
        let seen: Vec<_> = (1..)
            .zip(DISPLAYS)
            .map(|(output_id, display)| {
                let slot = posed(1, [display[0], display[1]], x);
                plates(&desk.picture_on(output_id, display, 1.0, vec![slot]))
            })
            .collect();
        for (index, plates) in seen.iter().enumerate() {
            assert_alike(plates, &seen[0], &format!("{x} on display {index}"));
        }
        assert_alike(
            &seen[0],
            &at(&desk, x + CYCLE * 30.0),
            &format!("{x} wraps"),
        );
    }
    // A window standing across the border of two displays shows one print on both: each draws
    // the whole room in the same place in the session, and keeps what shows on it.
    let room = [1_848.0, 200.0, ROOM[0], ROOM[1]];
    let whole = {
        let slot = title(1, [0.0; 2], [1_668.0, 196.0], room);
        let wide = [0.0, 0.0, 3_840.0, 1_080.0];
        session_plates(&desk.picture_on(9, wide, 1.0, vec![slot]), [0.0; 2])
    };
    assert_eq!(whole.len(), PLATES);
    let mut shown = vec![false; PLATES];
    for (output_id, display) in [(2, DISPLAYS[1]), (4, DISPLAYS[3])] {
        let origin = [display[0], display[1]];
        let slot = title(1, origin, [1_668.0, 196.0], room);
        let picture = desk.drawn_on(output_id, display, 1.0, vec![slot]);
        assert_eq!(picture.stats.stripped_spoof_overlap, 0);
        let kept = session_plates(&picture, origin);
        assert!(!kept.is_empty(), "{display:?}");
        for plate in kept {
            let Some(at) = whole.iter().position(|whole| same_plate(whole, &plate)) else {
                panic!("{display:?} shows a plate the whole print lacks: {plate:?}");
            };
            shown[at] = true;
        }
    }
    assert!(shown.iter().all(|shown| *shown), "{shown:?}");
    // Dragged one pixel at a time from one display onto the next, every step moves the print on
    // a little.
    let mut before = at(&desk, 1_900.0);
    for x in 1_901..1_940 {
        let (output_id, display) = if x < 1_920 {
            (2, DISPLAYS[1])
        } else {
            (4, DISPLAYS[3])
        };
        let slot = posed(1, [display[0], display[1]], x as f32);
        let now = plates(&desk.picture_on(output_id, display, 1.0, vec![slot]));
        let moved: f32 = now
            .iter()
            .zip(&before)
            .flat_map(|(a, b)| a.polygons.iter().flatten().zip(b.polygons.iter().flatten()))
            .map(|(a, b)| (a[0] - b[0]).abs().max((a[1] - b[1]).abs()))
            .fold(0.0, f32::max);
        assert!(moved > 0.0 && moved < 4.0, "{x}: {moved}");
        before = now;
    }
}

#[test]
fn rooms_too_small_for_a_print_and_other_slots_are_left_alone() {
    let desk = Desk::new(built_in());
    let room = |x, width, height| title(1, [0.0; 2], [x, 300.0], [x + 100.0, 304.0, width, height]);
    for (width, height) in [(15.0, 36.0), (144.0, 3.0), (2.0, 2.0)] {
        let picture = desk.drawn_on(1, DISPLAY, 1.0, vec![room(0.0, width, height)]);
        assert!(picture.decorations.is_empty(), "{width} by {height}");
    }
    // The panel bar's strip is not a title bar's room.
    let mut bar = titled(1, [0.0; 2], 0.0, 300.0);
    bar.kind = ChromeSlotKind::PanelBarSpare;
    assert!(desk
        .drawn_on(1, DISPLAY, 1.0, vec![bar.clone()])
        .decorations
        .is_empty());
    // Beside them, a room that fits is printed, its first pose wherever the others stand.
    let fitting = titled(2, [0.0; 2], 0.0, 600.0);
    let picture = desk.picture(vec![room(0.0, 10.0, 36.0), bar, fitting.clone()]);
    let drawn = prints(&picture);
    assert_eq!(drawn.len(), 1);
    assert_eq!(drawn[0].0, fitting.slot_id);
    // Without any slot nothing is drawn at all.
    assert!(desk
        .drawn_on(1, DISPLAY, 1.0, Vec::new())
        .decorations
        .is_empty());
}

#[test]
fn the_world_never_wakes() {
    let mut desk = Desk::new(built_in());
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let steps = desk.runner.call_counts().steps;
    for round in 0..20 {
        desk.tick(1_000.0 * f64::from(round));
        let x = 37.0 * round as f32;
        desk.picture(vec![titled(1, [0.0; 2], x, 300.0)]);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }
    // Nothing happened, so nothing ran.
    assert_eq!(desk.runner.call_counts().steps, steps);
    // Windows moving wake it once each to hear of them, and it goes back to sleep at once.
    for round in 0..10 {
        let x = 100.0 + 13.0 * round as f32;
        desk.open(&[
            window(1, [x, 100.0, 600.0, 400.0]),
            window(2, [x, 600.0, 300.0, 200.0]),
        ]);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }
    assert_eq!(desk.runner.call_counts().steps, steps + 10);
}

/// `count` windows on the display at `origin`, each room in up to every piece a slot holds.
fn crowd(origin: [f32; 2], count: u64) -> Vec<ChromeSlot> {
    (1..=count)
        .map(|id| {
            let x = origin[0] + 40.0 + 53.0 * (id % 30) as f32;
            let y = origin[1] + 20.0 + (31 * id % 1_000) as f32;
            in_pieces(
                titled(id, origin, x, y),
                1 + (id as usize) % MAX_CHROME_SLOT_CLIPS,
            )
        })
        .collect()
}

#[test]
fn many_windows_in_pieces_stay_within_every_budget_with_room_for_their_copies() {
    let granted = named("zoetrope")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let mut most = 0;
    for count in [1, 5, 6, 7, 16, 32, MAX_CHROME_SLOTS as u64] {
        // A fresh world each time: the interpreter translates the module at its first picture.
        let mut desk = Desk::new(built_in());
        let windows: Vec<_> = (1..=count)
            .map(|id| window(id, [40.0 * id as f32, 30.0 * id as f32, 500.0, 300.0]))
            .collect();
        desk.open(&windows);
        for (output_id, display) in (1..).zip(DISPLAYS) {
            let slots = crowd([display[0], display[1]], count);
            let picture = desk.drawn_on(output_id, display, 1.0, slots.clone());
            let what = format!("{count} windows on {display:?}: {:?}", picture.stats);
            assert_eq!(picture.stats.stripped_over_budget, 0, "{what}");
            assert_eq!(picture.stats.stripped_spoof_overlap, 0, "{what}");
            most = most.max(picture.fuel_used);
            // The topmost titles keep their prints, up to what a picture holds.
            let drawn: Vec<u64> = prints(&picture).iter().map(|print| print.0).collect();
            let expected: Vec<u64> = slots
                .iter()
                .rev()
                .take(MOST_PRINTS)
                .map(|slot| slot.slot_id)
                .collect();
            assert_eq!(drawn, expected, "{what}");
            // What the module drew takes at most half of every budget, as the module emitted
            // it, before pieces cut it.
            let paths = picture.vector_paths();
            let commands: usize = paths.iter().map(|path| path.commands.len()).sum();
            let shown = drawn.len();
            assert!(picture.decorations.len() <= shown * PRINT_NODES, "{what}");
            assert!(shown * PRINT_NODES * 2 <= MAX_SANDBOX_NODES, "{what}");
            assert!(
                shown * PLATES * 2 <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
                "{what}"
            );
            assert!(
                shown * PRINT_COMMANDS * 2 <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
                "{what}"
            );
            assert!(commands <= shown * PRINT_COMMANDS, "{what}");
            // The host draws a slot once a piece, charging each further copy and a placing group
            // a piece against the same budgets: every print drawn in two pieces still fits.
            let pieces = 2;
            assert!(
                shown * (PRINT_NODES + 1) * pieces <= MAX_SANDBOX_NODES,
                "{what}"
            );
            assert!(shown * PLATES * pieces <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME);
            assert!(shown * PRINT_COMMANDS * pieces <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME);
        }
    }
    println!("zoetrope's fuel for a picture at most: {most} of {granted}");
    assert!(most <= MOST_RENDER_FUEL, "{most}");
    assert!(MOST_RENDER_FUEL * 4 <= granted * 3);
}

/// A path too large for its tile is drawn smaller and stretched, which blurs it.
#[test]
fn every_display_density_keeps_each_path_whole_in_its_tile_clockwise_and_unmitred() {
    for size in [
        [1_920.0, 1_080.0],
        [2_560.0, 1_440.0],
        [5_120.0, 1_440.0],
        [7_680.0, 2_160.0],
    ] {
        let display = [0.0, 0.0, size[0], size[1]];
        let desk = Desk::new(built_in());
        for (output_id, scale) in [(1, 1.0), (2, 1.25), (3, 1.5), (4, 2.0), (5, 3.0)] {
            // Rooms of every height the desktop measures, at both ends of the display.
            let slots: Vec<_> = (0..MOST_PRINTS as u64)
                .map(|id| {
                    let height = 20.0 + 4.0 * (id % 5) as f32;
                    let x = if id % 2 == 0 {
                        3.0
                    } else {
                        size[0] - 4.0 * height - 3.0
                    };
                    let y = 40.0 + 300.0 * id as f32 % (size[1] - 80.0);
                    title(
                        id + 1,
                        [0.0; 2],
                        [x - 180.0, y - 4.0],
                        [x, y, 4.0 * height, height],
                    )
                })
                .collect();
            let picture = desk.picture_on(output_id, display, scale, slots);
            let what = format!("{size:?} at {scale}");
            let paths = picture.vector_paths();
            assert_eq!(paths.len(), MOST_PRINTS * PLATES, "{what}");
            for path in paths {
                assert_eq!(path.fill_rule, FillRule::NonZero, "{what}");
                assert!(path.stroke.is_none(), "{what}");
                let request = VectorRasterRequest {
                    commands: path.commands,
                    fill: path.fill,
                    stroke: path.stroke,
                    fill_rule: path.fill_rule,
                    scale,
                };
                let tile = vector_tile_layout(&request).unwrap();
                let side = tile.width.max(tile.height);
                assert!(side <= MAX_VECTOR_TILE_DIMENSION, "{what}: {side}");
                assert_eq!(tile.scale, scale, "{what}: {side}");
            }
            for (_, paper, plates) in prints(&picture) {
                // Clockwise, and as large in the drawing as its smallest star: never a sliver.
                let drawing = paper.width / 512.0 * paper.height / 128.0;
                for polygon in plates.iter().flat_map(|plate| &plate.polygons) {
                    assert!(polygon.len() >= 3, "{what}");
                    assert!(polygon.iter().flatten().all(|v| v.is_finite()), "{what}");
                    let area = signed_area(polygon) / drawing;
                    assert!(area > 12.0, "{what}: {area} {polygon:?}");
                }
            }
            // All of it covers a sliver of the display.
            let covered: f32 = picture
                .decorations
                .iter()
                .filter_map(|drawn| drawn.node.kind.local_bounds())
                .map(|bounds| bounds.width * bounds.height)
                .sum();
            assert!(covered < size[0] * size[1] * SANDBOX_FRAME_FILL_OUTPUTS as f32 / 20.0);
        }
    }
}

#[test]
fn every_pose_runs_clockwise_without_crossing_itself() {
    let desk = Desk::new(built_in());
    for x in 0..CYCLE as i32 {
        for plate in at(&desk, x as f32) {
            for polygon in &plate.polygons {
                assert!(signed_area(polygon) > 0.0, "{x}: {polygon:?}");
                let edges: Vec<_> = (0..polygon.len())
                    .map(|i| (polygon[i], polygon[(i + 1) % polygon.len()]))
                    .collect();
                let side = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| {
                    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
                };
                for i in 0..edges.len() {
                    for j in i + 2..edges.len() {
                        if i == 0 && j == edges.len() - 1 {
                            continue;
                        }
                        let ((a, b), (c, d)) = (edges[i], edges[j]);
                        let crosses = side(c, d, a) * side(c, d, b) < 0.0
                            && side(a, b, c) * side(a, b, d) < 0.0;
                        assert!(!crosses, "{x}: edges {i} and {j} of {polygon:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_repository_s_copy_under_any_name_draws_and_costs_exactly_what_the_built_in_theme_does() {
    let compiled = shipped_theme_wasm("zoetrope").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    let mut imports = interface.imports.iter();
    assert!(imports.all(|(module, _)| module == HOST_MODULE));
    assert!(interface.memory_pages <= 4, "{}", interface.memory_pages);
    assert!(compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);
    assert!(compiled.bytes.len() < 32 * 1024, "{}", compiled.bytes.len());
    // It names no theme.
    let text = String::from_utf8_lossy(compiled.bytes).to_lowercase();
    assert!(!text.contains("zoetrope") && !text.contains("kinegram"));

    let theme = named("zoetrope").unwrap();
    assert_eq!(
        theme.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations {
                react_to_windows: true,
                ..Default::default()
            },
            bundle: RequiredBundlePermissions {
                run_module: true,
                react_to_windows: true,
                ..Default::default()
            },
        }
    );
    let bundle = theme.bundle.unwrap();
    assert!(bundle.assets.is_empty() && bundle.materials.is_empty());
    let wasm = bundle.wasm.unwrap();
    assert!(wasm.sha256.is_empty());
    assert_eq!(wasm.origin, WasmOriginPolicy::BuiltIn);
    assert_eq!(wasm.chrome_slots, [BundleChromeSlotKind::WindowTitleSpare]);
    assert!(wasm.allowed_layers.is_empty());
    assert!(!wasm.uses_pointer && !wasm.deforms_windows && !wasm.links_controls);
    assert!(wasm.max_memory_bytes <= 262_144);
    assert!(interface.memory_pages * 65_536 <= wasm.max_memory_bytes as usize);

    let ours = prepared();
    assert_eq!(ours.trust, WasmTrustContext::BuiltInTheme);
    let theirs = [
        prepared_from_a_repository("zoetrope"),
        prepared_from_a_repository("x9-q"),
        prepared_from_a_repository("an-ordinary-theme-name"),
    ];
    let mut desks: Vec<Desk> = std::iter::once(ours)
        .chain(theirs)
        .map(|prepared| Desk::new(prepared.world_module.expect("a world")))
        .collect();
    let drawn = |picture: &OutputSnapshot| {
        picture
            .decorations
            .iter()
            .map(|drawn| (drawn.layer, drawn.chrome_slot, drawn.node.kind.clone()))
            .collect::<Vec<_>>()
    };
    for turn in 0..24_u64 {
        let windows: Vec<_> = (1..=turn % 9 + 1)
            .map(|id| {
                window(
                    id,
                    [17.0 * (turn + id) as f32, 40.0 * id as f32, 400.0, 200.0],
                )
            })
            .collect();
        let answers: Vec<_> = desks
            .iter_mut()
            .map(|desk| {
                desk.open(&windows);
                let (output_id, display) = (turn as u32 % 4 + 1, DISPLAYS[turn as usize % 4]);
                let slots = crowd([display[0], display[1]], turn % 9 + 1);
                let picture = desk.drawn_on(output_id, display, 1.0, slots);
                (
                    drawn(&picture),
                    picture.stats,
                    picture.fuel_used,
                    desk.wake(),
                    desk.runner.step_fuel_used(),
                )
            })
            .collect();
        for answer in &answers[1..] {
            assert_eq!(answer, &answers[0], "turn {turn}");
        }
    }
}

#[test]
fn it_shows_nothing_where_the_person_wants_none_or_the_theme_may_not_see_windows() {
    let mut desk = Desk::new(built_in());
    let slots = || vec![titled(1, [0.0; 2], 0.0, 300.0)];
    let printed = desk.picture(slots());
    assert_eq!(prints(&printed).len(), 1);
    let normal = policy(NORMAL);
    for quiet in [
        policy(AccessibilityOverrides {
            reduce_motion: true,
            ..NORMAL
        }),
        policy(AccessibilityOverrides {
            high_contrast: true,
            ..NORMAL
        }),
        policy(AccessibilityOverrides {
            screen_effects_off: true,
            ..NORMAL
        }),
        WorldPolicy {
            plane_policy: SandboxPlanePolicy::ExclusiveLock,
            ..normal
        },
        // A theme that may not see the windows prints nothing of theirs, though handed their
        // title bars.
        WorldPolicy {
            allow_window_geometry: false,
            ..normal
        },
        // Nor while a host card hides them.
        WorldPolicy {
            host_card_shown: true,
            ..normal
        },
    ] {
        desk.runner.set_policy(quiet);
        desk.tick(16.0);
        let shown = desk.requested(1, DISPLAY, 1.0, slots());
        assert!(
            shown.is_none_or(|picture| picture.decorations.is_empty()),
            "{quiet:?}"
        );
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{quiet:?}");
        desk.runner.set_policy(normal);
        desk.tick(16.0);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{quiet:?}");
        let again = desk.picture(slots());
        assert_eq!(
            again.decorations.len(),
            printed.decorations.len(),
            "{quiet:?}"
        );
        assert_eq!(plates(&again), plates(&printed), "{quiet:?}");
    }
}

/// The colour at `x`, `y` of `pixels`, `width` wide.
fn pixel(pixels: &[u8], width: usize, x: usize, y: usize) -> [u8; 3] {
    let at = (y * width + x) * 4;
    [pixels[at], pixels[at + 1], pixels[at + 2]]
}

#[test]
fn the_print_shows_alike_on_every_tier() {
    let desk = Desk::new(built_in());
    let size = [640_u32, 200];
    let display = [0.0, 0.0, size[0] as f32, size[1] as f32];
    // Two windows a few poses apart.
    let slots = vec![
        title(1, [0.0; 2], [20.0, 20.0], [40.0, 30.0, 288.0, 72.0]),
        title(2, [0.0; 2], [324.0, 20.0], [340.0, 110.0, 288.0, 72.0]),
    ];
    let picture = desk.picture_on(1, display, 1.0, slots);
    let mut tree = SceneTree::new(SceneId(7));
    let root = NodeId(1);
    let roots = picture
        .decorations
        .iter()
        .filter(|drawn| drawn.parent_id.is_none())
        .map(|drawn| drawn.node.id);
    // A group after the nodes it holds.
    let (groups, leaves): (Vec<_>, Vec<_>) = picture
        .decorations
        .iter()
        .partition(|drawn| matches!(drawn.node.kind, NodeKind::Group { .. }));
    for drawn in leaves.into_iter().chain(groups) {
        tree.upsert_node(drawn.node.clone()).unwrap();
    }
    let group = NodeKind::Group {
        transform: Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children: roots.collect(),
    };
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    let pictures: Vec<(RenderTier, Vec<u8>)> =
        [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan]
            .into_iter()
            .map(|tier| {
                let pixels = renderer(tier)
                    .render_scene(&tree, &FrameEvalContext::default(), size)
                    .unwrap()
                    .pixels
                    .to_vec();
                (tier, pixels)
            })
            .collect();
    let width = size[0] as usize;
    let near = |seen: [u8; 3], ink: [u8; 3]| seen.iter().zip(ink).all(|(a, b)| a.abs_diff(b) <= 3);
    for (tier, pixels) in &pictures {
        // The night sky in the paper's ink, the hills on the right and the cat in its orange,
        // wherever each window's pose has it.
        for ((x, y), ink) in [
            ((42, 32), PAPER),
            ((342, 112), PAPER),
            ((321, 62), HILLS),
            ((621, 142), HILLS),
            ((165, 52), ORANGE),
            ((480, 128), ORANGE),
        ] {
            let seen = pixel(pixels, width, x, y);
            assert!(near(seen, ink), "{tier:?} at {x}, {y}: {seen:?}");
        }
        // Nothing outside the rooms.
        assert_eq!(pixel(pixels, width, 10, 10), [0, 0, 0], "{tier:?}");
        // Every tier draws the same picture, but for its edges' antialiasing.
        let (_, reference) = &pictures[0];
        let differing = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(reference.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 48))
            .count();
        let room_pixels = 2 * 288 * 72;
        assert!(differing * 50 <= room_pixels, "{tier:?}: {differing}");
        // Many inks show, as a print of its eight would.
        let mut inks: Vec<[u8; 3]> = Vec::new();
        for y in (30..102).step_by(3) {
            for x in (40..328).step_by(3) {
                let seen = pixel(pixels, width, x, y);
                if !inks.contains(&seen) {
                    inks.push(seen);
                }
            }
        }
        assert!(inks.len() >= 8, "{tier:?}: {}", inks.len());
    }
}
