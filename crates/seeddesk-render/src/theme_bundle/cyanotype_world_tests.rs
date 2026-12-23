//! Cyanotype's world module: the dragonfly stencil a carried window holds over the sheet, the
//! light it lets through for as long as it rests, the wash that brings the print out once the
//! window is let go, and that it is an ordinary theme's module in every respect.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets, WasmDecorationLayer};
use seeddesk_scene::{
    FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    TileCacheHint, Transform3D, VectorFill,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    measured_quality_cost, world_data_texture_resource_id, AnonymizedWindowRect, DecorationLayer,
    HostProtectedZones, OutputSnapshot, SandboxPlanePolicy, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_SANDBOX_NODES,
    MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
};
use crate::RenderTier;

const DISPLAY: [f32; 4] = [0.0, 0.0, 1_280.0, 720.0];
/// A step at 144 Hz.
const FRAME_MS: f64 = 1_000.0 / 144.0;
const LEFT_BUTTON: u32 = 0x110;
/// The coating on [`DISPLAY`]: right of the icons, three parts wide to two high.
const COAT: [f32; 4] = [410.0, 104.0, 1_178.0, 616.0];
/// The print's cells, and how wide a stencil is on [`DISPLAY`]: 120 of the 216 cells.
const COLUMNS: usize = 216;
const ROWS: usize = 144;
const STENCIL: f32 = 768.0 * 120.0 / 216.0;
/// How long the wash takes, and how long full light takes to half develop the print.
const WASH_MS: f64 = 3_200.0;
const HALF_DOSE_MS: f64 = 2_350.0;
/// A cell's level for six half doses or more, and for a whole second of full light.
const MOST_LEVEL: u32 = 1_023;
const SECOND_LEVEL: f64 = 1_000.0 / (6.0 * HALF_DOSE_MS) * 1_023.0;
/// The window carried in most tests, its stencil over the middle of the sheet.
const CARRIED: [f32; 4] = [150.0, 250.0, 300.0, 200.0];
/// The most fuel a step and a picture take, the interpreter's translating of the module at its
/// first call included.
const MOST_STEP_FUEL: u64 = 750_000;
const MOST_RENDER_FUEL: u64 = 400_000;
/// The stencil's body, by its colour.
const BODY: [f32; 4] = [1.0, 0xcf as f32 / 255.0, 0x86 as f32 / 255.0, 1.0];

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
    prepare_shipped_bundle("cyanotype", &worker(), &mut renderer(RenderTier::Cpu)).unwrap()
}

fn built_in() -> WorldVmFactory {
    let prepared = prepared();
    assert!(prepared.module.is_none());
    prepared
        .world_module
        .expect("Cyanotype's module is a world")
}

/// The same files as an external asset repository's theme, approved by its digest.
fn prepared_from_a_repository() -> PreparedThemeBundle {
    let compiled = shipped_theme_wasm("cyanotype").unwrap();
    let mut theme = named("cyanotype").unwrap();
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
    let source = shipped_bundle_source("cyanotype").unwrap();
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

fn policy(accessibility: AccessibilityOverrides, plane_policy: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        pointer_withheld: false,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

/// Window 1 has the focus.
fn window(id: u64, rect: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect,
        focused: id == 1,
    }
}

fn moved([x, y, width, height]: [f32; 4], dx: f32, dy: f32) -> [f32; 4] {
    [x + dx, y + dy, width, height]
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
    windows: Vec<AnonymizedWindowRect>,
}

impl Desk {
    fn new(factory: WorldVmFactory, windows: &[AnonymizedWindowRect]) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(policy(NORMAL, SandboxPlanePolicy::Normal));
        runner.install(Some(factory));
        let mut desk = Self {
            runner,
            now: 1_000.0,
            windows: Vec::new(),
        };
        desk.show(windows, 0.0);
        // The module learns where its sheet lies from a first picture.
        desk.picture();
        desk
    }

    /// Steps the world `ms` later.
    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    /// Has these windows open `ms` later, telling of all that moved at one moment, one by one, as
    /// the broker does, as far as the world may hear of it.
    fn show(&mut self, windows: &[AnonymizedWindowRect], ms: f64) {
        for moved in windows {
            let before = self.windows.iter().find(|before| before.id == moved.id);
            if before.is_some_and(|before| before.rect != moved.rect) {
                self.runner.push_event(WorldEvent::WindowMoved {
                    window_id: moved.id,
                    rect: moved.rect,
                    velocity: [0.0; 2],
                    timestamp_ms: self.now + ms,
                });
            }
        }
        for gone in &self.windows {
            if !windows.iter().any(|window| window.id == gone.id) {
                self.runner.push_event(WorldEvent::WindowClosed {
                    window_id: gone.id,
                    timestamp_ms: self.now + ms,
                });
            }
        }
        self.windows = windows.to_vec();
        self.runner.set_window_rects(windows);
        self.tick(ms);
    }

    /// Moves window 1 to `rect` `ms` later, the others staying where they are.
    fn carry(&mut self, rect: [f32; 4], ms: f64) {
        let mut windows = self.windows.clone();
        windows
            .iter_mut()
            .find(|window| window.id == 1)
            .unwrap()
            .rect = rect;
        self.show(&windows, ms);
    }

    /// Presses or lets go of the left button `ms` later, if the world may hear of it.
    fn button(&mut self, pressed: bool, ms: f64) {
        self.now += ms;
        self.runner.push_event(WorldEvent::PointerButton {
            button: LEFT_BUTTON,
            pressed,
            pos: [300.0, 240.0],
            timestamp_ms: self.now,
        });
        self.tick(0.0);
    }

    fn press(&mut self) {
        self.button(true, 0.0);
    }

    fn release(&mut self, ms: f64) {
        self.button(false, ms);
    }

    /// Takes every step the world asks for, when it asks, and answers how long that took.
    fn settle(&mut self) -> f64 {
        let began = self.now;
        let mut steps = 0;
        loop {
            match self.wake() {
                WorldWakeState::Idle => return self.now - began,
                WorldWakeState::Immediate => self.tick(FRAME_MS),
                WorldWakeState::AfterMs(ms) => self.tick(f64::from(ms)),
            }
            steps += 1;
            assert!(steps < 1_000, "the sheet never comes to rest");
        }
    }

    fn picture_on(&self, output_id: u32, display: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
        let [x, y, width, height] = display;
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport: RectF::new(x, y, width, height),
                scale_factor: scale,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        let picture = self.runner.latest_snapshot(output_id).unwrap();
        let stats = &picture.stats;
        let what = format!("{display:?} at {scale}");
        assert_eq!(stats.stripped_over_budget, 0, "{what}");
        assert_eq!(stats.stripped_disallowed_layer, 0, "{what}");
        assert_eq!(stats.stripped_forbidden_kind, 0, "{what}");
        assert_eq!(stats.stripped_offscreen, 0, "{what}");
        assert!(picture.decorations.len() * 2 <= MAX_SANDBOX_NODES, "{what}");
        assert!(picture.fuel_used <= MOST_RENDER_FUEL, "{what}");
        picture
    }

    fn picture(&self) -> Arc<OutputSnapshot> {
        self.picture_on(1, DISPLAY, 1.0)
    }

    /// How many decorations there are where nothing may be drawn, so there may be no picture.
    fn shown(&self) -> usize {
        let [x, y, width, height] = DISPLAY;
        self.runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(x, y, width, height),
                scale_factor: 1.0,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        let picture = self.runner.latest_snapshot(1);
        picture.map_or(0, |picture| picture.decorations.len())
    }

    /// Carries window 1 from [`CARRIED`] a little to the right, lets it rest `ms` and lets go;
    /// answers the print's cells.
    fn print_resting(&mut self, ms: f64) -> Vec<u32> {
        self.press();
        self.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
        self.tick(ms);
        self.release(0.0);
        levels(&self.picture(), 0).expect("a print")
    }
}

fn drawn(picture: &OutputSnapshot) -> Vec<(DecorationLayer, NodeKind)> {
    let nodes = picture.decorations.iter();
    nodes
        .map(|drawn| (drawn.layer, drawn.node.kind.clone()))
        .collect()
}

/// What the module tells the print's material: how far the wash ran, which texture, the
/// coating's width and whether a print shows; and where it is drawn.
fn print_pass(picture: &OutputSnapshot) -> ([f32; 4], RectF) {
    let mut passes = picture.decorations.iter().filter_map(|drawn| {
        let NodeKind::MaterialPass {
            uniforms, bounds, ..
        } = &drawn.node.kind
        else {
            return None;
        };
        assert_eq!(drawn.layer, DecorationLayer::Background);
        Some((
            [uniforms[0], uniforms[1], uniforms[2], uniforms[3]],
            *bounds,
        ))
    });
    let first = passes.next().expect("the print's pass");
    assert!(passes.next().is_none(), "one print pass");
    first
}

/// Whether a print shows, and how far down the coating the wash has run.
fn showing(picture: &OutputSnapshot) -> Option<f32> {
    let (state, _) = print_pass(picture);
    (state[3] == 1.0).then_some(state[0])
}

/// Where the stencil's body is drawn, if anywhere.
fn body(picture: &OutputSnapshot) -> Option<RectF> {
    let bodies = picture
        .vector_paths()
        .into_iter()
        .filter(|path| matches!(path.fill, Some(VectorFill::Solid(color)) if color.0 == BODY));
    bodies.map(|path| path.bounds).reduce(|a, b| a.union(b))
}

/// The print's cells, as the material reads them from texture `slot`.
fn levels(picture: &OutputSnapshot, slot: usize) -> Option<Vec<u32>> {
    let texture = picture.data_textures[slot].as_ref()?;
    assert_eq!((texture.width, texture.height), (27, ROWS as u32));
    let mut cells = vec![0; COLUMNS * ROWS];
    for (at, texel) in texture.texels.iter().enumerate() {
        for (channel, value) in texel.iter().enumerate() {
            let whole = *value as u32;
            assert_eq!(whole as f32, *value);
            assert!(whole < 1 << 20);
            let cell = at * 8 + channel * 2;
            cells[cell] = whole / 1_024;
            cells[cell + 1] = whole % 1_024;
        }
    }
    assert!(cells.iter().all(|level| *level <= MOST_LEVEL));
    Some(cells)
}

fn lit(cells: &[u32]) -> usize {
    cells.iter().filter(|level| **level > 0).count()
}

#[test]
fn a_carried_window_holds_the_dragonfly_beside_it_and_prints_once_let_go() {
    let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
    let blank = desk.picture();
    assert_eq!(body(&blank), None);
    let (state, bounds) = print_pass(&blank);
    assert_eq!(state[3], 0.0);
    assert_eq!([bounds.x, bounds.y, bounds.right(), bounds.bottom()], COAT);
    assert_eq!(state[2], COAT[2] - COAT[0]);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // A press alone holds nothing up: it may be a click.
    desk.press();
    assert_eq!(body(&desk.picture()), None);
    desk.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
    let held = desk.picture();
    let hung = body(&held).expect("the dragonfly hangs beside the window");
    // Twelve pixels right of the window, its middle level with the window's.
    let left = CARRIED[0] + CARRIED[2] + 10.0 + 12.0;
    let top = CARRIED[1] + CARRIED[3] * 0.5 - STENCIL / 3.0;
    let middle = hung.x + hung.width * 0.5;
    assert!((middle - (left + STENCIL * 0.5)).abs() < 1.0, "{hung:?}");
    assert!((hung.y - (top + STENCIL * 0.1705)).abs() < 2.0, "{hung:?}");
    // Nothing is printed while it hangs there, and it needs no frame to gather light.
    assert_eq!(showing(&held), None);
    assert!(held.data_textures.iter().all(Option::is_none));
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    desk.tick(2_000.0);
    assert_eq!(showing(&desk.picture()), None);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Let go, the stencil is lifted and the wash runs down the sheet.
    desk.release(0.0);
    let washing = desk.picture();
    assert_eq!(body(&washing), None);
    let front = showing(&washing).expect("the print shows");
    assert!((front + 14.0).abs() < 0.01, "{front}");
    assert_eq!(print_pass(&washing).0[1], 0.0);
    assert!(lit(&levels(&washing, 0).unwrap()) > 1_000);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    desk.tick(WASH_MS * 0.5);
    let half = showing(&desk.picture()).unwrap();
    let whole = (COAT[3] - COAT[1]) + 14.0 + 42.0;
    assert!((half - (whole * 0.5 - 14.0)).abs() < 0.5, "{half}");
    let took = desk.settle();
    assert!(
        (WASH_MS * 0.5..WASH_MS * 0.5 + 2.0 * FRAME_MS).contains(&took),
        "{took}"
    );
    let fixed = desk.picture();
    assert!(showing(&fixed).unwrap() > 10_000.0);
    // And there it stays.
    desk.tick(60_000.0);
    assert_eq!(drawn(&desk.picture()), drawn(&fixed));
}

#[test]
fn the_longer_the_dragonfly_rests_the_stronger_its_print() {
    let print = |ms| Desk::new(built_in(), &[window(1, CARRIED)]).print_resting(ms);
    let short = print(1_000.0);
    let long = print(4_000.0);
    // A cell that takes only a trace of light shows it only after the longer rest.
    assert!(lit(&long) >= lit(&short) && lit(&short) > 2_000);
    let brightest = |cells: &[u32]| cells.iter().copied().max().unwrap();
    assert_eq!(
        f64::from(brightest(&short)),
        SECOND_LEVEL.round(),
        "a second of full light"
    );
    assert!(brightest(&long) > brightest(&short) * 3);
    for (short, long) in short.iter().zip(&long) {
        assert!(long.abs_diff(short * 4) <= 3, "{short} {long}");
    }
    // Six half doses are as pale as it gets.
    let longest = print(20_000.0);
    assert_eq!(brightest(&longest), MOST_LEVEL);
    // Not a frame's length but the time decides: the same rest, stepped at any rate.
    let mut stepped = Desk::new(built_in(), &[window(1, CARRIED)]);
    stepped.press();
    stepped.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
    for _ in 0..250 {
        stepped.tick(4.0);
    }
    stepped.release(0.0);
    assert_eq!(levels(&stepped.picture(), 0).unwrap(), short);
}

#[test]
fn a_sweep_spreads_the_light_and_where_two_rests_overlap_both_count() {
    let at = moved(CARRIED, 10.0, 0.0);
    let then = moved(CARRIED, 70.0, 0.0);
    let rest = |rect| {
        let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
        desk.press();
        desk.carry(rect, FRAME_MS);
        desk.tick(1_000.0);
        desk.release(0.0);
        levels(&desk.picture(), 0).unwrap()
    };
    let (first, second) = (rest(at), rest(then));
    let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
    desk.press();
    desk.carry(at, FRAME_MS);
    desk.carry(then, 1_000.0);
    desk.tick(1_000.0);
    desk.release(0.0);
    let both = levels(&desk.picture(), 0).unwrap();
    let mut overlap = 0;
    for ((a, b), sum) in first.iter().zip(&second).zip(&both) {
        assert!(sum.abs_diff(a + b) <= 3, "{a} + {b} against {sum}");
        overlap += usize::from(*a > 3 && *b > 3);
    }
    assert!(overlap > 500, "{overlap}");

    // A quick sweep, a move told at every frame, leaves a trail between where it began and
    // ended, fainter than a rest.
    let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
    desk.press();
    desk.carry(at, FRAME_MS);
    for frame in 1..=30 {
        desk.carry(moved(at, 10.0 * frame as f32, 0.0), FRAME_MS);
    }
    desk.release(0.0);
    let swept = levels(&desk.picture(), 0).unwrap();
    let columns = |cells: &[u32]| {
        let lit: Vec<_> = (0..COLUMNS)
            .filter(|column| (0..ROWS).any(|row| cells[row * COLUMNS + column] > 0))
            .collect();
        (lit[0], *lit.last().unwrap())
    };
    // The light is laid down once a bin, so the trail begins and ends a little inside the way.
    let (from, to) = columns(&swept);
    let (began, ended) = (columns(&first).0, columns(&first).1 + 84);
    assert!(
        from <= began + 10 && to + 10 >= ended,
        "{from}..{to} for {began}..{ended}"
    );
    for column in from..=to {
        let lit = (0..ROWS).any(|row| swept[row * COLUMNS + column] > 0);
        assert!(lit, "a gap at {column}");
    }
    assert!(swept.iter().max() < first.iter().max());
}

#[test]
fn other_windows_keep_the_light_off_what_they_cover_from_when_they_do() {
    // Over the stencil's middle, from 700 to 850 across the display.
    let cover = window(2, [700.0, 100.0, 150.0, 520.0]);
    let aside = window(2, [1_190.0, 100.0, 80.0, 80.0]);
    let covered = |column: usize| (81..124).contains(&column);
    let print = |second: AnonymizedWindowRect, then: Option<AnonymizedWindowRect>| {
        let mut desk = Desk::new(built_in(), &[window(1, CARRIED), second]);
        desk.print_resting_with(then)
    };
    let open = print(aside, None);
    let shaded = print(cover, None);
    let (mut light, mut shade) = (0, 0);
    for (cell, (open, shaded)) in open.iter().zip(&shaded).enumerate() {
        if covered(cell % COLUMNS) {
            assert_eq!(*shaded, 0);
            shade += usize::from(*open > 0);
        } else {
            assert_eq!(shaded, open);
            light += usize::from(*open > 0);
        }
    }
    assert!(light > 1_000 && shade > 500, "{light} {shade}");

    // A window that comes over halfway keeps the second half's light off; one that leaves
    // halfway the first half's. Neither takes back light already received.
    let entering = print(aside, Some(cover));
    let leaving = print(cover, Some(aside));
    let halves = open.iter().zip(&entering).zip(&leaving);
    for (cell, ((open, entering), leaving)) in halves.enumerate() {
        if covered(cell % COLUMNS) {
            assert!(entering.abs_diff(open / 2) <= 1, "{open} {entering}");
            assert!(
                (entering + leaving).abs_diff(*open) <= 1,
                "{open} {entering} {leaving}"
            );
        } else {
            assert_eq!((entering, leaving), (open, open));
        }
    }
}

impl Desk {
    /// As [`Desk::print_resting`] for two seconds, window 2 going to `then` halfway.
    fn print_resting_with(&mut self, then: Option<AnonymizedWindowRect>) -> Vec<u32> {
        self.press();
        self.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
        if let Some(then) = then {
            let mut windows = self.windows.clone();
            windows[1] = then;
            self.show(&windows, 1_000.0);
            self.tick(1_000.0);
        } else {
            self.tick(2_000.0);
        }
        self.release(0.0);
        levels(&self.picture(), 0).expect("a print")
    }
}

#[test]
fn the_print_stays_until_the_next_carry_begins_a_fresh_sheet() {
    let other = window(2, [1_000.0, 450.0, 200.0, 150.0]);
    let mut desk = Desk::new(built_in(), &[window(1, CARRIED), other]);
    desk.print_resting(1_000.0);
    desk.settle();
    let fixed = desk.picture();
    let revision = desk.runner.data_textures()[0].as_ref().unwrap().revision;
    let unchanged = |desk: &Desk, what: &str| {
        let picture = desk.picture();
        assert_eq!(drawn(&picture), drawn(&fixed), "{what}");
        let now = desk.runner.data_textures()[0].as_ref().unwrap().revision;
        assert_eq!(now, revision, "{what}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{what}");
    };

    // A click is no carry.
    desk.press();
    desk.release(120.0);
    unchanged(&desk, "a click");
    // Nor is a window moved without the button down.
    desk.carry(moved(CARRIED, 10.0, 40.0), FRAME_MS);
    unchanged(&desk, "a move without the button");
    // Nor another window than the one with the focus.
    desk.press();
    desk.show(
        &[desk.windows[0], window(2, moved(other.rect, -30.0, 0.0))],
        FRAME_MS,
    );
    unchanged(&desk, "another window moved");
    // Nor a window changing its size.
    let mut grown = desk.windows[0].rect;
    grown[2] += 40.0;
    desk.carry(grown, FRAME_MS);
    unchanged(&desk, "a resize");
    desk.release(FRAME_MS);

    // The next carry begins a fresh sheet at once.
    desk.press();
    desk.carry(moved(grown, -60.0, 0.0), FRAME_MS);
    let fresh = desk.picture();
    assert_eq!(showing(&fresh), None);
    assert!(body(&fresh).is_some());
}

#[test]
fn a_carry_ends_when_its_window_changes_size_closes_or_the_pointer_is_withheld() {
    for end in ["resize", "close", "withheld", "elsewhere"] {
        let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
        desk.press();
        desk.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
        // A rest, and a little move the world hears of.
        desk.carry(moved(CARRIED, 12.0, 0.0), 500.0);
        match end {
            "resize" => desk.carry([160.0, 250.0, 280.0, 200.0], FRAME_MS),
            "close" => desk.show(&[], FRAME_MS),
            // The host lets go of the button at the next step, here one a move makes, at the time of
            // the step before: nothing that happened meanwhile shows.
            "withheld" => {
                desk.runner.set_policy(WorldPolicy {
                    pointer_withheld: true,
                    ..policy(NORMAL, SandboxPlanePolicy::Normal)
                });
                desk.carry(moved(CARRIED, 40.0, 0.0), FRAME_MS);
            }
            // A window carried off every sheet leaves the one it hung over blank.
            _ => desk.carry([1_400.0, 250.0, 300.0, 200.0], FRAME_MS),
        }
        let after = desk.picture();
        assert_eq!(body(&after), None, "{end}");
        if end == "elsewhere" {
            assert_eq!(showing(&after), None, "{end}");
            assert_eq!(desk.wake(), WorldWakeState::Idle, "{end}");
        } else {
            assert!(showing(&after).is_some(), "{end}");
            assert!(lit(&levels(&after, 0).unwrap()) > 1_000, "{end}");
            assert_eq!(desk.wake(), WorldWakeState::Immediate, "{end}");
        }
    }
}

const LEFT: [f32; 4] = [0.0, 0.0, 1_280.0, 720.0];
const RIGHT: [f32; 4] = [1_280.0, 0.0, 1_280.0, 720.0];

#[test]
fn up_to_two_displays_hold_a_sheet_and_a_print_of_their_own() {
    let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
    let sheets = |desk: &Desk| {
        [(1, LEFT), (2, RIGHT)].map(|(id, display)| desk.picture_on(id, display, 1.0))
    };
    sheets(&desk);
    // A third display beside them, one that mirrors the first and one too small hold none.
    for (id, display) in [
        (3, [2_560.0, 0.0, 1_280.0, 720.0]),
        (4, LEFT),
        (5, [0.0, 720.0, 639.0, 400.0]),
    ] {
        assert!(
            desk.picture_on(id, display, 1.0).decorations.is_empty(),
            "{id}"
        );
    }

    // A print on the right, in its own texture.
    desk.press();
    desk.carry(moved(CARRIED, 1_290.0, 0.0), FRAME_MS);
    let [left, right] = sheets(&desk);
    assert_eq!(body(&left), None);
    assert!(body(&right).is_some());
    desk.tick(1_000.0);
    desk.release(0.0);
    desk.settle();
    let [left, right] = sheets(&desk);
    assert_eq!(showing(&left), None);
    assert!(showing(&right).is_some());
    assert_eq!(print_pass(&right).0[1], 1.0);
    let on_right = levels(&right, 1).unwrap();
    assert!(right.data_textures[0].is_none());

    // One on the left leaves it be.
    desk.press();
    desk.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
    desk.tick(1_000.0);
    desk.release(0.0);
    desk.settle();
    let [left, right] = sheets(&desk);
    assert_eq!(print_pass(&left).0[1], 0.0);
    assert!(showing(&left).is_some() && showing(&right).is_some());
    assert_eq!(levels(&right, 1).unwrap(), on_right);
    // The same rest prints the same on either sheet.
    assert_eq!(levels(&left, 0).unwrap(), on_right);

    // A carry begun on the left starts that sheet afresh; going over to the right it leaves
    // the left blank and starts the right afresh.
    desk.press();
    desk.carry(moved(CARRIED, 20.0, 0.0), FRAME_MS);
    let [left, right] = sheets(&desk);
    assert_eq!(showing(&left), None);
    assert!(showing(&right).is_some());
    assert!(body(&left).is_some() && body(&right).is_none());
    desk.carry(moved(CARRIED, 1_290.0, 0.0), 300.0);
    let [left, right] = sheets(&desk);
    assert_eq!((showing(&left), showing(&right)), (None, None));
    assert!(body(&right).is_some() && body(&left).is_none());
    desk.release(500.0);
    let [left, right] = sheets(&desk);
    assert_eq!(showing(&left), None);
    assert!(showing(&right).is_some());
}

/// A sequence of numbers that is the same on every run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: u64) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % limit) as f32
    }
}

/// Window 1 and 63 others all over the sheet.
fn crowd(random: &mut Numbers) -> Vec<AnonymizedWindowRect> {
    let mut windows = vec![window(1, CARRIED)];
    for id in 2..=64 {
        let [x, y] = [random.below(1_200), random.below(650)];
        let [width, height] = [40.0 + random.below(300), 30.0 + random.below(240)];
        windows.push(window(id, [x, y, width, height]));
    }
    windows
}

#[test]
fn the_busiest_carries_leave_fuel_to_spare() {
    let granted = named("cyanotype")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    assert!(granted <= 2_000_000);

    let mut random = Numbers(7);
    let mut most = [0; 2];
    for round in 0..6 {
        let mut desk = Desk::new(built_in(), &[]);
        // The world's first step cuts the stencil, once.
        most[0] = most[0].max(desk.runner.step_fuel_used());
        desk.show(&crowd(&mut random), FRAME_MS);
        desk.press();
        desk.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
        most[0] = most[0].max(desk.runner.step_fuel_used());
        for turn in 0..40 {
            // Every other window moves at once, and the carried one sweeps far.
            let mut windows = desk.windows.clone();
            for window in &mut windows[1..] {
                window.rect[0] += random.below(80) - 40.0;
                window.rect[1] += random.below(80) - 40.0;
            }
            windows[0].rect = moved(CARRIED, random.below(500), random.below(300) - 150.0);
            desk.show(&windows, [FRAME_MS, 90.0, 400.0][(turn + round) % 3]);
            most[0] = most[0].max(desk.runner.step_fuel_used());
            most[1] = most[1].max(desk.picture().fuel_used);
        }
        desk.release(FRAME_MS);
        most[0] = most[0].max(desk.runner.step_fuel_used());
        most[1] = most[1].max(desk.picture().fuel_used);
        desk.settle();
    }
    println!("cyanotype's fuel at most: {most:?} for a step and a picture");
    assert!(most[0] <= MOST_STEP_FUEL, "{most:?}");
    assert!(MOST_STEP_FUEL.max(MOST_RENDER_FUEL) * 4 <= granted * 3);
}

/// How often everything drawn covers the display, as the host counts it.
fn fill(picture: &OutputSnapshot) -> f32 {
    let viewport = picture.request.viewport;
    let output = RectF::new(0.0, 0.0, viewport.width, viewport.height);
    let covered: f32 = picture
        .decorations
        .iter()
        .filter_map(|drawn| drawn.node.kind.local_bounds()?.intersect(output))
        .map(|seen| seen.width * seen.height)
        .sum();
    covered / (output.width * output.height)
}

#[test]
fn every_display_shows_a_whole_sheet_sharp_within_what_a_picture_may_cover() {
    for (size, scale) in [
        ([640.0, 360.0], 1.0),
        ([640.0, 360.0], 3.0),
        ([853.0, 480.0], 2.25),
        ([1_280.0, 720.0], 1.5),
        ([720.0, 1_280.0], 2.75),
        ([1_920.0, 1_080.0], 2.0),
        ([3_440.0, 1_440.0], 1.0),
        ([3_840.0, 2_160.0], 3.0),
        ([7_680.0, 4_320.0], 1.0),
    ] {
        let display = [0.0, 0.0, size[0], size[1]];
        // A window near the left edge, its stencil over the sheet.
        let mut desk = Desk::new(built_in(), &[]);
        desk.picture_on(1, display, scale);
        let carried = [10.0, size[1] * 0.3, size[0] * 0.25, size[1] * 0.4];
        desk.show(&[window(1, carried)], 0.0);
        desk.press();
        desk.carry(moved(carried, 4.0, 0.0), FRAME_MS);
        let picture = desk.picture_on(1, display, scale);
        let what = format!("{size:?} at {scale}");
        assert!(body(&picture).is_some(), "{what}");
        assert!(fill(&picture) <= 4.5, "{what}: {}", fill(&picture));
        let paths = picture.vector_paths();
        assert!(paths.len() * 2 <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME);
        let commands: usize = paths.iter().map(|path| path.commands.len()).sum();
        assert!(commands * 4 <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME * 3);
        // A path too large for its tile is drawn smaller and stretched, which blurs it.
        for path in paths {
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
            assert_eq!(tile.scale, scale, "{what}: {side} pixels");
        }
        // Right of the icons, three parts wide to two high, at most 960 wide, on whole pixels.
        let (_, coat) = print_pass(&picture);
        let edges = [coat.x, coat.y, coat.right(), coat.bottom()];
        assert!(edges[0] >= 184.0 && edges[1] > 0.0, "{what}: {edges:?}");
        assert!(
            edges[2] < size[0] - 40.0 && edges[3] < size[1],
            "{what}: {edges:?}"
        );
        assert!(coat.width <= 961.0, "{what}: {edges:?}");
        let aspect = coat.height / coat.width;
        assert!((aspect - 2.0 / 3.0).abs() < 0.01, "{what}: {edges:?}");
        for edge in edges {
            let pixels = edge * scale;
            assert!((pixels - pixels.round()).abs() < 0.01, "{what}: {edge}");
        }
    }
    let desk = Desk::new(built_in(), &[]);
    for size in [[1.0, 1.0], [639.0, 1_000.0], [1_000.0, 359.0]] {
        let picture = desk.picture_on(7, [0.0, 0.0, size[0], size[1]], 1.0);
        assert!(picture.decorations.is_empty(), "{size:?}");
    }
}

#[test]
fn a_repository_s_copy_draws_and_costs_exactly_what_the_built_in_theme_does() {
    let compiled = shipped_theme_wasm("cyanotype").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    let mut imports = interface.imports.iter();
    assert!(imports.all(|(module, _)| module == HOST_MODULE));
    assert!(interface.memory_pages <= 5, "{}", interface.memory_pages);
    assert!(compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);
    assert!(compiled.bytes.len() < 64 * 1024, "{}", compiled.bytes.len());

    let theme = named("cyanotype").unwrap();
    let bundle = theme.bundle.unwrap();
    let wasm = bundle.wasm.unwrap();
    assert!(wasm.sha256.is_empty());
    assert!(wasm.uses_pointer);
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(interface.memory_pages * 65_536 <= wasm.max_memory_bytes as usize);

    // Its windows still open and close by the same material, and its print is drawn by the
    // same, wherever it comes from.
    let ours = prepared();
    let theirs = prepared_from_a_repository();
    assert_eq!(ours.trust, WasmTrustContext::BuiltInTheme);
    let roles: Vec<_> = bundle
        .materials
        .iter()
        .map(|m| (m.id.as_str(), m.role))
        .collect();
    assert_eq!(
        roles,
        [
            ("cyanotype-develop", BundleMaterialRole::WindowEffect),
            ("cyanotype-print", BundleMaterialRole::LivingBackground),
        ]
    );
    for prepared in [&ours, &theirs] {
        let ids: Vec<_> = prepared.materials.iter().map(|m| m.shader_id).collect();
        let expected: Vec<_> = ours.materials.iter().map(|m| m.shader_id).collect();
        assert_eq!(ids, expected);
    }

    let mut desks = [ours, theirs].map(|prepared| {
        let world = prepared.world_module.expect("a world");
        Desk::new(
            world,
            &[window(1, CARRIED), window(2, [900.0, 300.0, 200.0, 300.0])],
        )
    });
    for turn in 0..40 {
        let [ours, theirs] = desks.each_mut().map(|desk| {
            match turn % 10 {
                0 => desk.press(),
                9 => desk.release(30.0),
                _ => {}
            }
            let rect = moved(CARRIED, 10.0 + 5.0 * turn as f32, 0.0);
            desk.carry(rect, 40.0);
            (desk.picture(), desk.wake(), desk.runner.step_fuel_used())
        });
        assert_eq!(drawn(&ours.0), drawn(&theirs.0), "turn {turn}");
        assert_eq!(ours.0.stats, theirs.0.stats, "turn {turn}");
        assert_eq!(ours.0.fuel_used, theirs.0.fuel_used, "turn {turn}");
        assert_eq!(levels(&ours.0, 0), levels(&theirs.0, 0), "turn {turn}");
        assert_eq!((ours.1, ours.2), (theirs.1, theirs.2), "turn {turn}");
    }
}

#[test]
fn it_shows_wakes_and_prints_for_nothing_where_the_person_wants_none() {
    let normal = policy(NORMAL, SandboxPlanePolicy::Normal);
    let with = |accessibility| policy(accessibility, SandboxPlanePolicy::Normal);
    for silent in [
        with(AccessibilityOverrides {
            reduce_motion: true,
            ..NORMAL
        }),
        with(AccessibilityOverrides {
            high_contrast: true,
            ..NORMAL
        }),
        with(AccessibilityOverrides {
            screen_effects_off: true,
            ..NORMAL
        }),
        policy(NORMAL, SandboxPlanePolicy::ExclusiveLock),
    ] {
        let accessibility = silent.accessibility;
        // The module runs then, only showing nothing.
        let runs = accessibility.reduce_motion || accessibility.screen_effects_off;
        // A print washing when the picture goes runs on by the clock.
        let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
        let made = desk.print_resting(1_000.0);
        desk.runner.set_policy(silent);
        assert_eq!(desk.shown(), 0, "{silent:?}");
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        // A carry meanwhile prints nothing where the module hears of it and shows nothing, or
        // hears nothing of the button. Under High contrast it runs nothing and hears of it all
        // once back.
        if !accessibility.high_contrast {
            desk.press();
            desk.carry(moved(CARRIED, 30.0, 0.0), FRAME_MS);
            desk.tick(WASH_MS);
            desk.release(0.0);
        } else {
            desk.tick(WASH_MS);
        }
        assert_eq!(desk.shown(), 0, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        // Back, the print made before shows again, washed.
        desk.runner.set_policy(normal);
        desk.tick(FRAME_MS);
        desk.settle();
        let back = desk.picture();
        assert!(showing(&back).unwrap() > 10_000.0, "{silent:?}");
        assert_eq!(body(&back), None, "{silent:?}");
        assert_eq!(levels(&back, 0).unwrap(), made, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");

        // A carry under way when the module goes quiet is dropped, and its sheet left blank.
        if runs {
            desk.press();
            desk.carry(moved(CARRIED, 50.0, 0.0), FRAME_MS);
            desk.runner.set_policy(silent);
            desk.tick(1_000.0);
            desk.release(0.0);
            desk.runner.set_policy(normal);
            desk.tick(FRAME_MS);
            let after = desk.picture();
            assert_eq!((showing(&after), body(&after)), (None, None), "{silent:?}");
            assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        }
    }

    // A theme that may not see the windows carries nothing.
    let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
    let blank = desk.picture();
    desk.runner.set_policy(WorldPolicy {
        allow_window_geometry: false,
        ..normal
    });
    desk.press();
    desk.carry(moved(CARRIED, 10.0, 0.0), FRAME_MS);
    desk.release(500.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert_eq!(drawn(&desk.picture()), drawn(&blank));
}

#[test]
fn the_print_material_keeps_the_theme_policy_and_its_manifest() {
    let theme = named("cyanotype").unwrap();
    let material = &theme.bundle.as_ref().unwrap().materials[1];
    assert_eq!(material.id, "cyanotype-print");
    assert!(!material.uses_clock && !material.uses_pointer && !material.kept_under_reduce_motion);
    // The desktop's own pass of it, with these, leaves its ground bare.
    assert_eq!(material.uniforms, [0.0; 16]);
    let source = shipped_bundle_source("cyanotype").unwrap();
    let wgsl = source
        .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
        .unwrap();
    assert_eq!(material.sha256, bundle_file_sha256(&wgsl));
    let wgsl = String::from_utf8(wgsl).unwrap();
    assert!(wgsl.starts_with(crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL));
    let compiled =
        validate_and_compile_with_policy(&wgsl, &ShaderPolicy::theme_material()).unwrap();
    let cost = &compiled.cost;
    // Four cells per pixel, each one texel.
    assert!(cost.estimated_texture_samples <= 8, "{cost:?}");
    assert!(
        measured_quality_cost(cost) <= material.quality_cost,
        "measured {} > declared {}",
        measured_quality_cost(cost),
        material.quality_cost
    );
    assert_eq!(compiled.glsl_es.len(), 2);
    println!("cyanotype-print: {cost:?}");
}

/// Renders a picture as the renderer does: the module's decorations over nothing, its material
/// reading the world's data textures, on `tier`.
fn rendered(picture: &OutputSnapshot, tier: RenderTier) -> Vec<u8> {
    let mut renderer = renderer(tier);
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(prepare_shipped_bundle("cyanotype", &worker(), &mut renderer).unwrap());
    switcher
        .commit_on_vblank(&mut renderer, 1)
        .unwrap()
        .unwrap();
    let mut uploaded = [None; crate::sandbox::MAX_DATA_TEXTURE_SLOTS];
    renderer
        .sync_world_data_textures(&picture.data_textures, &mut uploaded)
        .unwrap();
    let mut tree = SceneTree::new(SceneId(7));
    let root = NodeId(1);
    let children = picture.decorations.iter().map(|drawn| drawn.node.id);
    let group = NodeKind::Group {
        transform: Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children: children.collect(),
    };
    for drawn in &picture.decorations {
        let mut node = drawn.node.clone();
        // As the daemon binds them: the first texture first, the second after it when written.
        if let NodeKind::MaterialPass { inputs, .. } = &mut node.kind {
            inputs.push(MaterialInput::Resource(
                world_data_texture_resource_id(0).unwrap(),
            ));
            if picture.data_textures[1].is_some() {
                inputs.push(MaterialInput::Resource(
                    world_data_texture_resource_id(1).unwrap(),
                ));
            }
        }
        tree.upsert_node(node).unwrap();
    }
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    let size = [DISPLAY[2] as u32, DISPLAY[3] as u32];
    renderer
        .render_scene(&tree, &FrameEvalContext::default(), size)
        .unwrap()
        .pixels
        .to_vec()
}

/// The mean colour of the pixels around `x`, `y`.
fn colour(pixels: &[u8], [x, y]: [f32; 2]) -> [f32; 3] {
    let (x, y) = (x as usize, y as usize);
    let mut sum = [0.0; 3];
    for (row, column) in (y - 1..=y + 1).flat_map(|row| (x - 1..=x + 1).map(move |x| (row, x))) {
        let at = (row * DISPLAY[2] as usize + column) * 4;
        for (sum, channel) in sum.iter_mut().zip(&pixels[at..at + 3]) {
            *sum += f32::from(*channel) / 9.0;
        }
    }
    sum
}

#[test]
fn the_print_washes_out_pale_on_blue_paper_on_every_tier() {
    let mut desk = Desk::new(built_in(), &[window(1, CARRIED)]);
    desk.press();
    let at = moved(CARRIED, 10.0, 0.0);
    desk.carry(at, FRAME_MS);
    let held = desk.picture();
    desk.tick(6_000.0);
    desk.release(0.0);
    desk.tick(WASH_MS * 0.5);
    let washing = desk.picture();
    desk.settle();
    let fixed = desk.picture();
    // The stencil's top left corner, and its thorax and tail there.
    let corner = [at[0] + at[2] + 12.0, at[1] + at[3] * 0.5 - STENCIL / 3.0];
    let thorax = [corner[0] + STENCIL * 0.5, corner[1] + STENCIL * 0.251];
    let tail = [corner[0] + STENCIL * 0.5, corner[1] + STENCIL * 0.56];
    let front = showing(&washing).unwrap() + COAT[1];
    assert!(
        thorax[1] < front - 30.0 && tail[1] > front + 30.0,
        "{front}"
    );
    let bare = [COAT[2] - 30.0, COAT[3] - 30.0];
    let margin = [COAT[0] - 20.0, 400.0];
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let [held, washing, fixed] = [&held, &washing, &fixed].map(|p| rendered(p, tier));
        let bright = |rgb: [f32; 3]| rgb.iter().sum::<f32>();
        // The amber stencil over the blue while it hangs there.
        let amber = colour(&held, thorax);
        assert!(amber[0] > 230.0 && amber[2] < 180.0, "{tier:?}: {amber:?}");
        // Behind the front the print is out, pale where the stencil rested; ahead of it the
        // coating is still blank.
        let printed = colour(&washing, thorax);
        assert!(
            printed[0] > 200.0 && printed[2] > 180.0,
            "{tier:?}: {printed:?}"
        );
        let ahead = colour(&washing, tail);
        assert!(ahead[0] < 60.0 && ahead[2] > 60.0, "{tier:?}: {ahead:?}");
        // Once fixed, the whole dragonfly shows, and the blue around it stays blue.
        let tail = colour(&fixed, tail);
        assert!(bright(tail) > bright(ahead) + 150.0, "{tier:?}: {tail:?}");
        let blue = colour(&fixed, bare);
        assert!(blue[0] < 60.0 && blue[2] > 60.0, "{tier:?}: {blue:?}");
        // Paper between the coating and the torn edge.
        let paper = colour(&fixed, margin);
        assert!(
            paper[0] > 225.0 && paper[0] > paper[2],
            "{tier:?}: {paper:?}"
        );
    }
}
