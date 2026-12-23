//! Soundboard's world module: which strings a pick plucks, what they sound and look like until
//! they rest, and that it is an ordinary theme's module in every respect.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::sounds::{render_synth_voice, SynthVoice};
use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets, WasmDecorationLayer};
use seeddesk_scene::{
    FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree, TileCacheHint,
    Transform3D, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    AnonymizedWindowRect, DecorationLayer, EmittedSynthVoice, HostProtectedZones, OutputSnapshot,
    SandboxPlanePolicy, SynthWaveform, WorldEvent, WorldPolicy, WorldRenderRequest, WorldVmFactory,
    WorldVmRunner, WorldWakeState, MAX_QUEUED_EVENTS, MAX_SANDBOX_NODES,
    MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
    MAX_SYNTH_VOICES_PER_STEP,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

/// A display the instrument is drawn on at its design size.
const DISPLAY: [f32; 4] = [0.0, 0.0, 1280.0, 720.0];
const FIRST: f32 = 554.0;
const LAST: f32 = 1134.0;
const TOP: f32 = 147.0;
const LENGTH: f32 = 472.0;
const MIDDLE: f32 = TOP + LENGTH * 0.5;
/// How far a string bends before it slips off the pick.
const BEND: f32 = 21.0;
/// D3, A3, D4, E4, F sharp 4, A4 and D5.
const PITCHES: [f32; 7] = [146.83, 220.0, 293.66, 329.63, 369.99, 440.0, 587.33];
/// A step at 144 Hz.
const FRAME_MS: f64 = 1_000.0 / 144.0;
const LEFT_BUTTON: u32 = 0x110;

fn string(wire: usize) -> f32 {
    FIRST + (LAST - FIRST) / 6.0 * wire as f32
}

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap()
}

fn cpu() -> SceneRenderer {
    let config = SceneRendererConfig {
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    };
    SceneRenderer::with_tier(RenderTier::Cpu, config).unwrap()
}

fn built_in() -> WorldVmFactory {
    let prepared = prepare_shipped_bundle("soundboard", &worker(), &mut cpu()).unwrap();
    assert!(prepared.module.is_none());
    prepared
        .world_module
        .expect("Soundboard's module is a world")
}

/// The same files as an external asset repository's theme, approved by its digest.
fn external() -> WorldVmFactory {
    let compiled = shipped_theme_wasm("soundboard").unwrap();
    let mut theme = named("soundboard").unwrap();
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
    let source = shipped_bundle_source("soundboard").unwrap();
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu()).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared
        .world_module
        .expect("Soundboard's module is a world")
}

const NORMAL: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

const PLAYING: WorldPolicy = policy(NORMAL, SandboxPlanePolicy::Normal);

const fn policy(
    accessibility: AccessibilityOverrides,
    plane_policy: SandboxPlanePolicy,
) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        pointer_withheld: false,
        allow_window_geometry: true,
        host_card_shown: false,
        audio_enabled: true,
        activation: crate::sandbox::WorldActivationPolicy {
            pause_when_screen_effects_off: false,
            pause_when_reduce_motion: false,
            pause_when_high_contrast: true,
        },
        allow_window_deform: false,
        allow_link_controls: false,
    }
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
    windows: Vec<AnonymizedWindowRect>,
}

/// A window 200 by 120 whose lower right corner is at `x`, `y`; the first has the focus.
fn window(id: u64, x: f32, y: f32) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect: [x - 200.0, y - 120.0, 200.0, 120.0],
        focused: id == 1,
    }
}

impl Desk {
    fn new(
        factory: WorldVmFactory,
        displays: &[([f32; 4], f32)],
        windows: &[AnonymizedWindowRect],
    ) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(PLAYING);
        runner.install(Some(factory));
        for (output_id, (bounds, scale)) in (1..).zip(displays) {
            assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds: *bounds,
                scale: *scale,
            }));
        }
        runner.set_window_rects(windows);
        let mut desk = Self {
            runner,
            now: 1_000.0,
            windows: windows.to_vec(),
        };
        desk.tick(0.0);
        desk
    }

    fn bare() -> Self {
        Self::new(built_in(), &[(DISPLAY, 1.0)], &[])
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

    fn button(&self, pressed: bool, x: f32, y: f32) {
        self.runner.push_event(WorldEvent::PointerButton {
            button: LEFT_BUTTON,
            pressed,
            pos: [x, y],
            timestamp_ms: self.now,
        });
    }

    fn point(&self, x: f32, y: f32) {
        self.runner.push_event(WorldEvent::PointerMoved {
            pos: [x, y],
            vel: [0.0; 2],
            timestamp_ms: self.now,
        });
    }

    /// Presses the pointer down at `x`, `y`.
    fn press(&mut self, x: f32, y: f32) {
        self.now += FRAME_MS;
        self.point(x, y);
        self.button(true, x, y);
        self.tick(0.0);
    }

    fn release(&mut self, x: f32, y: f32) {
        self.now += FRAME_MS;
        self.button(false, x, y);
        self.tick(0.0);
    }

    /// Moves the pointer there in one step and answers what sounded.
    fn slide(&mut self, x: f32, y: f32) -> Vec<EmittedSynthVoice> {
        self.now += FRAME_MS;
        self.point(x, y);
        self.tick(0.0);
        self.runner.drain_audio_commands()
    }

    /// Presses at the first place, moves on to every other and lets go.
    fn strum(&mut self, places: &[[f32; 2]]) -> Vec<EmittedSynthVoice> {
        self.press(places[0][0], places[0][1]);
        let mut heard = self.runner.drain_audio_commands();
        for [x, y] in &places[1..] {
            heard.extend(self.slide(*x, *y));
        }
        let [x, y] = *places.last().unwrap();
        self.release(x, y);
        heard.extend(self.runner.drain_audio_commands());
        heard
    }

    /// Tells of every window in `moved` at one moment, as the broker does.
    fn move_together(&mut self, moved: &[AnonymizedWindowRect]) -> Vec<EmittedSynthVoice> {
        self.now += FRAME_MS;
        for moved in moved {
            *self.windows.iter_mut().find(|w| w.id == moved.id).unwrap() = *moved;
            assert!(self.runner.push_event(WorldEvent::WindowMoved {
                window_id: moved.id,
                rect: moved.rect,
                velocity: [0.0; 2],
                timestamp_ms: self.now,
            }));
        }
        self.runner.set_window_rects(&self.windows);
        self.tick(0.0);
        self.runner.drain_audio_commands()
    }

    /// Runs every frame the world asks for, and answers how long it took.
    fn settle(&mut self, frame_ms: f64) -> f64 {
        let began = self.now;
        while self.wake() != WorldWakeState::Idle {
            assert_eq!(self.wake(), WorldWakeState::Immediate);
            self.tick(frame_ms);
            assert!(self.now - began < 5_000.0, "the strings never rest");
        }
        self.now - began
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
        assert_eq!(picture.stats.stripped_over_budget, 0);
        assert_eq!(picture.stats.stripped_disallowed_layer, 0);
        assert_eq!(picture.stats.stripped_forbidden_kind, 0);
        assert_eq!(picture.stats.stripped_offscreen, 0);
        picture
    }

    fn picture(&self) -> Arc<OutputSnapshot> {
        self.picture_on(1, DISPLAY, 1.0)
    }
}

/// Everything a picture draws, in its order.
fn drawn(picture: &OutputSnapshot) -> Vec<(DecorationLayer, NodeKind)> {
    let nodes = picture.decorations.iter();
    nodes
        .map(|drawn| (drawn.layer, drawn.node.kind.clone()))
        .collect()
}

/// The string whose own voice this is, by its pitch.
fn own_wire(voice: &EmittedSynthVoice) -> Option<usize> {
    PITCHES
        .iter()
        .position(|hertz| (hertz - voice.frequency_hz).abs() < 0.01)
}

/// Whether `voice` is the second or third mode of `wire`: a little sharp of that multiple of its
/// pitch, as bronze wire bends it.
fn mode_of(voice: &EmittedSynthVoice, wire: usize) -> bool {
    let ratio = voice.frequency_hz / PITCHES[wire];
    let mode = ratio.round();
    (2.0..=3.0).contains(&mode) && ratio > mode && ratio < mode * 1.005
}

/// Which strings sounded, by their pitch. Every other voice is a higher mode of a string sounded
/// before it.
fn wires(heard: &[EmittedSynthVoice]) -> Vec<usize> {
    let mut wires = Vec::new();
    for voice in heard {
        match own_wire(voice) {
            Some(wire) => wires.push(wire),
            None => assert!(
                wires.iter().any(|wire| mode_of(voice, *wire)),
                "{voice:?} is no string's own voice nor a mode of one sounded"
            ),
        }
    }
    wires
}

/// How far each string that is not straight stands off its rest at most, by the shadow beside it:
/// the one long line of its colour that is no grain.
fn bent(picture: &OutputSnapshot) -> Vec<(usize, f32)> {
    let mut bent = Vec::new();
    for path in picture.vector_paths() {
        let ends = (path.commands.first(), path.commands.last());
        let (
            Some(VectorPathCommand::MoveTo { x, y }),
            Some(VectorPathCommand::LineTo { x: x1, y: y1 }),
        ) = ends
        else {
            continue;
        };
        let brass = path
            .stroke
            .is_some_and(|stroke| stroke.color.0[3] == 1.0 && stroke.width < 4.0);
        if !brass || (y - TOP).abs() > 0.1 || (y1 - TOP - LENGTH).abs() > 0.1 {
            continue;
        }
        assert!((x - x1).abs() < 0.01, "both ends are held");
        let wire = (0..7).find(|&wire| (string(wire) - x).abs() < 0.01);
        let aside = path.commands.iter().map(|command| match *command {
            VectorPathCommand::MoveTo { x: at, .. }
            | VectorPathCommand::LineTo { x: at, .. }
            | VectorPathCommand::QuadTo { x: at, .. } => at - x,
            other => panic!("a string has no {other:?}"),
        });
        let most = aside.max_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap();
        bent.push((wire.unwrap(), most));
    }
    bent
}

/// How many times over a picture's boxes cover its display, as the sandbox counts it.
fn covered(picture: &OutputSnapshot) -> f32 {
    let view = picture.request.viewport;
    let display = RectF::new(0.0, 0.0, view.width, view.height);
    let boxes = picture.decorations.iter().filter_map(|drawn| {
        let bounds = drawn.node.kind.local_bounds()?.intersect(display)?;
        Some(bounds.width * bounds.height)
    });
    boxes.sum::<f32>() / (view.width * view.height)
}

#[test]
fn a_pressed_pointer_plucks_every_string_it_crosses_in_order() {
    let mut desk = Desk::bare();
    // Catch, bend, back out without a sound.
    desk.press(FIRST - 10.0, MIDDLE);
    assert!(desk.slide(FIRST + 12.0, MIDDLE).is_empty());
    let [(0, aside)] = bent(&desk.picture())[..] else {
        panic!("the first string is on the pick");
    };
    assert!((aside - 12.0).abs() < 0.01, "{aside}");
    // Held aside, it needs no frame.
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert!(desk.slide(FIRST - 10.0, MIDDLE).is_empty());
    assert!(bent(&desk.picture()).is_empty());
    // On past the first two, and back over them.
    assert_eq!(wires(&desk.slide(FIRST + 140.0, MIDDLE)), [0, 1]);
    assert_eq!(wires(&desk.slide(FIRST - 30.0, MIDDLE)), [1, 0]);
    desk.release(FIRST - 30.0, MIDDLE);
    desk.settle(FRAME_MS);

    // One sample from end to end crosses all seven.
    let right = [[FIRST - 140.0, MIDDLE], [LAST + 60.0, MIDDLE]];
    assert_eq!(wires(&desk.strum(&right)), [0, 1, 2, 3, 4, 5, 6]);
    desk.tick(2_000.0);
    let left = [right[1], right[0]];
    assert_eq!(wires(&desk.strum(&left)), [6, 5, 4, 3, 2, 1, 0]);

    // Only the middle four fifths of a string give way.
    for (fraction, sounds) in [(0.04, false), (0.12, true), (0.88, true), (0.96, false)] {
        desk.tick(2_000.0);
        let y = TOP + LENGTH * fraction;
        let heard = desk.strum(&[[FIRST - 10.0, y], [FIRST + 30.0, y]]);
        assert_eq!(!heard.is_empty(), sounds, "{fraction}");
    }

    // A pointer that is not pressed plays nothing.
    desk.tick(2_000.0);
    assert!(desk.slide(FIRST - 10.0, MIDDLE).is_empty());
    assert!(desk.slide(LAST + 60.0, MIDDLE).is_empty());
    assert_eq!(desk.wake(), WorldWakeState::Idle);
}

#[test]
fn a_dragged_windows_corner_plucks_and_a_covered_string_is_silent() {
    let start = window(1, FIRST - 20.0, MIDDLE);
    let desk = |windows: &[AnonymizedWindowRect]| Desk::new(built_in(), &[(DISPLAY, 1.0)], windows);
    let mut player = desk(&[start]);
    // Moved with no button down, as a shortcut does it, it plays nothing.
    let past = window(1, string(1) + 30.0, MIDDLE);
    assert!(player.move_together(&[past]).is_empty());
    assert!(player.move_together(&[start]).is_empty());
    // Dragged, it plays from where it set out, even when press and move come together.
    let grip = [start.rect[0] + 50.0, start.rect[1] + 10.0];
    player.now += FRAME_MS;
    player.button(true, grip[0], grip[1]);
    assert_eq!(wires(&player.move_together(&[past])), [0, 1]);
    // The pointer that holds the window is no pick of its own.
    assert!(player.slide(LAST + 60.0, MIDDLE).is_empty());
    // Resized, it is another corner.
    let mut wider = past;
    wider.rect[2] += 200.0;
    assert!(player.move_together(&[wider]).is_empty());
    player.release(LAST, MIDDLE);
    assert!(player.move_together(&[start]).is_empty());

    // Another window over the first strings mutes them where it lies, for either pick.
    let lid = window(2, string(1) + 40.0, MIDDLE + 60.0);
    let mut muffled = desk(&[start, lid]);
    muffled.press(grip[0], grip[1]);
    let far = window(1, LAST + 40.0, MIDDLE);
    assert_eq!(wires(&muffled.move_together(&[far])), [2, 3, 4, 5, 6]);
    muffled.release(LAST, MIDDLE);
    muffled.tick(2_000.0);
    let below = MIDDLE + 100.0;
    let bare = [[FIRST - 10.0, below], [string(1) + 30.0, below]];
    assert_eq!(wires(&muffled.strum(&bare)), [0, 1]);
    muffled.tick(2_000.0);
    let hidden = [[LAST + 60.0, MIDDLE - 30.0], [FIRST - 30.0, MIDDLE - 30.0]];
    assert_eq!(wires(&muffled.strum(&hidden)), [4, 3, 2]);
    // A drag that begins in a window belongs to that window.
    muffled.tick(2_000.0);
    let inside = [[string(1), MIDDLE], [LAST + 60.0, below]];
    assert!(muffled.strum(&inside).is_empty());
}

/// The broker tells of every window that moved with one frame in an event of its own, all of them
/// at the same time.
#[test]
fn windows_told_of_at_one_moment_play_alike_in_either_order() {
    let windows = [
        window(1, FIRST - 20.0, MIDDLE),
        window(2, string(3) + 60.0, MIDDLE + 50.0),
        window(3, 300.0, 200.0),
    ];
    // The second makes way for the first and comes to lie on the last strings.
    let moved = [
        window(1, string(4) + 40.0, MIDDLE),
        window(2, LAST + 100.0, MIDDLE + 300.0),
        window(3, 500.0, 700.0),
    ];
    let mut pictures = Vec::new();
    for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
        let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0)], &windows);
        desk.press(windows[0].rect[0] + 5.0, windows[0].rect[1] + 5.0);
        let heard = desk.move_together(&order.map(|at| moved[at]));
        assert_eq!(wires(&heard), [0, 1, 2, 3, 4], "{order:?}");
        pictures.push(drawn(&desk.picture()));
    }
    assert!(pictures.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn a_plucked_string_swings_ever_less_and_then_sleeps() {
    let pluck = [[FIRST - 10.0, MIDDLE], [FIRST + 30.0, MIDDLE]];
    let mut rest = None;
    for hz in [60.0, 144.0, 240.0] {
        let mut desk = Desk::bare();
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        let still = drawn(&desk.picture());
        assert!(bent(&desk.picture()).is_empty());
        assert_eq!(desk.strum(&pluck).len(), 1);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        let began = desk.now;
        // The farthest it goes to either side in each quarter of a second.
        let mut swings = vec![[0.0f32; 2]];
        while desk.wake() != WorldWakeState::Idle {
            desk.tick(1_000.0 / hz);
            let quarter = ((desk.now - began) / 250.0) as usize;
            swings.resize(swings.len().max(quarter + 1), [0.0; 2]);
            for (wire, aside) in bent(&desk.picture()) {
                assert_eq!(wire, 0);
                assert!(aside.abs() <= BEND * 1.05, "{aside}");
                let [low, high] = &mut swings[quarter];
                *low = low.min(aside);
                *high = high.max(aside);
            }
            assert!(desk.now - began < 3_000.0, "it never rests");
        }
        // It swung to both sides, and further at first than at last.
        let reach = |[low, high]: [f32; 2]| high.max(-low);
        assert!(swings[..4].iter().any(|swing| swing[0] < -3.0));
        assert!(reach(swings[0]) > 10.0 && reach(*swings.last().unwrap()) < 1.0);
        assert!(reach(swings[1]) > reach(swings[4]));
        assert_eq!(drawn(&desk.picture()), still);

        // Asleep, no time that passes runs anything.
        let calls = desk.runner.call_counts();
        desk.tick(60_000.0);
        assert_eq!(desk.runner.call_counts(), calls);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        assert!(rest.is_none_or(|rest| rest == still));
        rest = Some(still);
    }
}

#[test]
fn a_clock_that_stands_leaps_or_turns_back_never_breaks_a_string() {
    let finite = |picture: &OutputSnapshot| {
        picture.decorations.iter().all(|drawn| {
            let bounds = drawn.node.kind.local_bounds().unwrap();
            [bounds.x, bounds.y, bounds.width, bounds.height]
                .iter()
                .all(|side| side.is_finite())
        })
    };
    let mut desk = Desk::bare();
    // Press, cross and let go within one moment.
    desk.point(FIRST - 10.0, MIDDLE);
    desk.button(true, FIRST - 10.0, MIDDLE);
    desk.point(FIRST + 30.0, MIDDLE);
    desk.button(false, FIRST + 30.0, MIDDLE);
    desk.tick(0.0);
    assert_eq!(wires(&desk.runner.drain_audio_commands()), [0]);
    let first = desk.picture();
    assert!(finite(&first) && bent(&first).len() == 1);
    // Another event at the same time moves nothing.
    desk.point(20.0, 20.0);
    desk.tick(0.0);
    assert_eq!(bent(&desk.picture()), bent(&first));
    // A clock set back does not keep it swinging until the old time comes round.
    desk.now = 10.0;
    desk.point(30.0, 20.0);
    desk.tick(0.0);
    assert!(finite(&desk.picture()));
    assert!(desk.settle(FRAME_MS) < 3_000.0);
    // Nor do the plucks from before use up what may sound now.
    assert_eq!(
        desk.strum(&[[FIRST - 10.0, MIDDLE], [FIRST + 30.0, MIDDLE]])
            .len(),
        1
    );
    // A day later it has long come to rest.
    desk.tick(86_400_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert!(finite(&desk.picture()) && bent(&desk.picture()).is_empty());
}

#[test]
fn every_voice_is_a_strings_own_and_no_strum_grows_loud() {
    let mut desk = Desk::bare();
    let mut brightness = Vec::new();
    for eighth in 1..=7 {
        desk.tick(2_000.0);
        let y = TOP + LENGTH * eighth as f32 / 8.0;
        let heard = desk.strum(&[[FIRST - 30.0, y], [LAST + 60.0, y]]);
        assert_eq!(wires(&heard), [0, 1, 2, 3, 4, 5, 6]);
        // Every string's own voice comes before any of their modes, so a step short of room
        // leaves out modes, never a string.
        let own: Vec<_> = heard.iter().take_while(|v| own_wire(v).is_some()).collect();
        assert_eq!(own.len(), 7);
        for (wire, voice) in own.iter().enumerate() {
            assert_eq!(voice.waveform, SynthWaveform::DampedHarmonic);
            assert_eq!(voice.brightness, own[0].brightness);
            assert_eq!(voice.duration_ms, 720.0);
            assert_eq!((voice.attack_ms, voice.decay_ms), (2.0, 240.0));
            assert!((voice.pan - 0.1 * (wire as f32 - 3.0)).abs() < 0.001);
        }
        brightness.push(own[0].brightness);
    }
    // Bright near either bridge, round in the middle, and bright enough to sound like a string
    // rather than a pure tone anywhere.
    assert!(brightness[..4].windows(2).all(|pair| pair[0] > pair[1]));
    let mirrored: Vec<_> = brightness.iter().rev().copied().collect();
    assert_eq!(brightness, mirrored);
    assert!(brightness.iter().all(|b| *b >= 0.6), "{brightness:?}");

    // Plucked one at a time, a string let go near a bridge also rings its second and third modes,
    // one a quarter of the way along its second, one in the middle neither; and wherever it is
    // let go, the whole pluck is about as loud.
    for wire in [0, 3, 6] {
        for eighth in 1..=7 {
            desk.tick(2_000.0);
            let y = TOP + LENGTH * eighth as f32 / 8.0;
            let heard = desk.strum(&[[string(wire) - 10.0, y], [string(wire) + 30.0, y]]);
            assert_eq!(wires(&heard), [wire], "{wire} at {eighth}");
            let modes = &heard[1..];
            let expected = [2, 1, 0, 0, 0, 1, 2][eighth - 1];
            assert_eq!(modes.len(), expected, "{wire} at {eighth}");
            for (index, mode) in modes.iter().enumerate() {
                assert!(mode_of(mode, wire), "{mode:?}");
                let number = (mode.frequency_hz / PITCHES[wire]).round();
                assert_eq!(number, (index + 2) as f32, "{mode:?}");
                assert_eq!(mode.pan, heard[0].pan);
                assert!(mode.gain < heard[0].gain && mode.duration_ms < heard[0].duration_ms);
            }
            let mut sound = Vec::new();
            for voice in &heard {
                let rendered = render_synth_voice(SynthVoice::from(*voice), 1);
                sound.resize(sound.len().max(rendered.len()), 0.0f32);
                for (sum, sample) in sound.iter_mut().zip(rendered) {
                    *sum += sample;
                }
            }
            let peak = sound.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
            assert!((0.1..0.16).contains(&peak), "{wire} at {eighth}: {peak}");
        }
    }

    // As wild a strum as one step can bring, over two displays at once, sounds eight strings, and
    // a second of them sixteen.
    let next = [1_280.0, 0.0, 1_280.0, 720.0];
    let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0), (next, 1.0)], &[]);
    let ends = [FIRST - 40.0, 1_280.0 + LAST + 60.0];
    desk.press(ends[0], MIDDLE);
    let mut heard: Vec<EmittedSynthVoice> = Vec::new();
    let mut most = 0;
    for turn in 1..600 {
        let step = desk.slide(ends[turn % 2], MIDDLE);
        most = most.max(step.len());
        assert!(step.len() <= MAX_SYNTH_VOICES_PER_STEP);
        heard.extend(step);
    }
    assert_eq!(most, 8);
    assert!(heard.len() >= 64, "{}", heard.len());
    for voice in &heard {
        let second = voice.time_ms..voice.time_ms + 1_000.0;
        let within = heard.iter().filter(|other| second.contains(&other.time_ms));
        assert!(within.count() <= 16);
    }
    // No more than four strings swing at once on one display, however many were plucked.
    desk.release(FIRST - 40.0, MIDDLE);
    let swinging = bent(&desk.picture()).len();
    assert!((1..=4).contains(&swinging), "{swinging}");
}

#[test]
fn built_in_and_external_modules_run_alike_within_tight_limits() {
    let compiled = shipped_theme_wasm("soundboard").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(interface
        .imports
        .iter()
        .all(|(module, _)| module == HOST_MODULE));
    assert!(compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);
    assert!(compiled.bytes.len() < 64 * 1024, "{}", compiled.bytes.len());
    let theme = named("soundboard").unwrap();
    // Without this a live desktop would tell it of no button, and no string would sound.
    assert!(theme.required_bundle_permissions().read_pointer);
    let bundle = theme.bundle.unwrap();
    assert!(bundle.assets.is_empty() && bundle.materials.is_empty());
    let wasm = bundle.wasm.unwrap();
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert_eq!(
        interface.memory_pages * 65_536,
        wasm.max_memory_bytes as usize
    );

    let windows = [window(1, FIRST - 20.0, MIDDLE), window(2, 300.0, 700.0)];
    let mut desks =
        [built_in(), external()].map(|world| Desk::new(world, &[(DISPLAY, 1.0)], &windows));
    let runs = desks.each_mut().map(|desk| {
        let mut seen = vec![desk.picture()];
        let mut heard = Vec::new();
        desk.press(windows[0].rect[0] + 5.0, windows[0].rect[1] + 5.0);
        for x in [
            FIRST + 12.0,
            string(3) + 40.0,
            LAST + 50.0,
            string(4) - 40.0,
        ] {
            heard.extend(desk.move_together(&[window(1, x, MIDDLE - 90.0)]));
            seen.push(desk.picture());
        }
        desk.release(FIRST, MIDDLE);
        for y in [TOP + 70.0, MIDDLE, TOP + LENGTH - 80.0] {
            desk.tick(400.0);
            heard.extend(desk.strum(&[[LAST + 60.0, y], [string(4) - 30.0, y + 9.0]]));
            seen.push(desk.picture());
        }
        desk.settle(FRAME_MS);
        seen.push(desk.picture());
        (seen, heard, desk.runner.step_fuel_used())
    });
    let [(ours, our_voices, our_step), (theirs, their_voices, their_step)] = &runs;
    assert!(our_voices.len() >= 12, "{}", our_voices.len());
    assert_eq!(our_voices, their_voices);
    assert_eq!(our_step, their_step);
    for (ours, theirs) in ours.iter().zip(theirs) {
        assert_eq!(drawn(ours), drawn(theirs));
        assert_eq!(ours.fuel_used, theirs.fuel_used);
        assert!(ours
            .decorations
            .iter()
            .all(|drawn| drawn.layer == DecorationLayer::Background));
        let nodes = ours.decorations.len();
        assert!(nodes <= MAX_SANDBOX_NODES * 19 / 20, "{nodes}");
        let paths = ours.vector_paths();
        assert!(paths.len() <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME * 19 / 20);
        let commands: usize = paths.iter().map(|path| path.commands.len()).sum();
        assert!(commands <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME * 19 / 20);
    }
    println!(
        "soundboard.wasm: {} bytes, {} pages",
        compiled.bytes.len(),
        interface.memory_pages
    );
}

#[test]
fn the_busiest_desk_leaves_fuel_to_spare_even_at_the_first_picture() {
    let displays = [[0.0, 0.0], [1_280.0, 0.0], [0.0, 720.0], [1_280.0, 720.0]]
        .map(|[x, y]| ([x, y, 1_280.0, 720.0], 1.0));
    // As many windows as a world is told of, all over the strings of every display.
    let windows: Vec<_> = (1..=64)
        .map(|id| {
            let [x, y, ..] = displays[id as usize % 4].0;
            window(id, x + FIRST + 9.0 * id as f32, y + TOP + 7.0 * id as f32)
        })
        .collect();
    let mut desk = Desk::new(built_in(), &displays, &windows);
    // The interpreter translates a function when it is first called, on the module's own fuel, so
    // the first call of either export costs the most.
    let first_step = desk.runner.step_fuel_used();
    let first = desk.picture_on(1, displays[0].0, 1.0).fuel_used;
    assert!(!desk
        .picture_on(1, displays[0].0, 1.0)
        .decorations
        .is_empty());

    // Every place in the queue taken by a pointer that rushes over all four instruments.
    let mut step = first_step;
    desk.press(20.0, 20.0);
    for _ in 0..4 {
        for index in 0..MAX_QUEUED_EVENTS {
            desk.now += 0.05;
            let x = if index % 2 == 0 { 2_550.0 } else { 10.0 };
            desk.point(x, 300.0 + (index % 5) as f32 * 150.0);
        }
        desk.tick(FRAME_MS);
        step = step.max(desk.runner.step_fuel_used());
    }
    desk.release(20.0, 20.0);
    // The dragged window rushes too, every other one moves along with it, and all strings swing.
    desk.press(windows[0].rect[0] + 1.0, windows[0].rect[1] + 1.0);
    let mut later = 0;
    for turn in 0..6 {
        let moved: Vec<_> = windows
            .iter()
            .map(|window| {
                let [x, y, width, height] = window.rect;
                let along = if window.focused { 640.0 } else { 4.0 };
                AnonymizedWindowRect {
                    rect: [x + along * (turn % 2) as f32, y, width, height],
                    ..*window
                }
            })
            .collect();
        desk.move_together(&moved);
        step = step.max(desk.runner.step_fuel_used());
        for (output_id, (display, scale)) in (1..).zip(displays) {
            later = later.max(desk.picture_on(output_id, display, scale).fuel_used);
        }
    }
    // A world whose very first picture shows every string it can swing.
    let mut fresh = Desk::new(built_in(), &displays, &[]);
    fresh.strum(&[[FIRST - 30.0, MIDDLE], [LAST + 60.0, MIDDLE]]);
    let swinging = fresh.picture();
    assert_eq!(bent(&swinging).len(), 4);
    let first = first.max(swinging.fuel_used);
    println!(
        "soundboard's fuel at most: {step} a step ({first_step} the first), {first} the first \
         picture, {later} a later one"
    );
    let wasm = named("soundboard").unwrap().bundle.unwrap().wasm.unwrap();
    assert!(wasm.max_fuel_per_frame <= 2_000_000);
    assert!(
        step.max(first).max(later) <= wasm.max_fuel_per_frame * 3 / 4,
        "{step}, {first}, {later}"
    );
}

/// The displays the instrument has to look right on, from the smallest it is shown on.
const SHAPES: [[f32; 4]; 6] = [
    [0.0, 0.0, 640.0, 360.0],
    DISPLAY,
    [0.0, 0.0, 1_920.0, 1_080.0],
    [0.0, 0.0, 2_560.0, 1_440.0],
    [0.0, 0.0, 3_440.0, 1_440.0],
    [0.0, 0.0, 1_080.0, 1_920.0],
];

/// Has four strings swing and a fifth held aside on a display of any size, wherever its strings are.
fn played(display: [f32; 4], scale: f32) -> Desk {
    let mut desk = Desk::new(built_in(), &[(display, scale)], &[]);
    let [_, _, width, height] = display;
    let unit = (width / 1_280.0)
        .min(height / 720.0)
        .min(2.0)
        .min(4.2 / scale);
    let x = |x: f32| width * 0.5 + (x - 640.0) * unit;
    desk.press(x(FIRST - 20.0), height * 0.5);
    let heard = desk.slide(x(string(4) + 16.0), height * 0.5);
    assert_eq!(wires(&heard), [0, 1, 2, 3], "{display:?} at {scale}");
    desk
}

#[test]
fn the_whole_instrument_fits_what_one_picture_may_cover() {
    let wasm = named("soundboard").unwrap().bundle.unwrap().wasm.unwrap();
    let mut fuel = 0;
    let mut fullest = 0.0f32;
    for display in SHAPES {
        for scale in [1.0, 1.5, 2.0, 3.0] {
            let mut desk = played(display, scale);
            let mut most = 0.0f32;
            for _ in 0..12 {
                // `picture_on` checks that nothing was left out.
                let picture = desk.picture_on(1, display, scale);
                most = most.max(covered(&picture));
                fuel = fuel.max(picture.fuel_used);
                desk.tick(2.0 * FRAME_MS);
            }
            assert!(most < 5.25, "{most} of six on {display:?} at {scale}");
            fullest = fullest.max(most);
        }
    }
    println!("soundboard covers a display at most {fullest} times, on {fuel} fuel");
    // Each of these was a fresh module's first picture.
    assert!(fuel <= wasm.max_fuel_per_frame * 3 / 4, "{fuel}");
}

/// A path too large for its tile is drawn smaller and stretched, which blurs it.
#[test]
fn no_path_outgrows_its_tile_on_a_dense_display() {
    for display in SHAPES {
        for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
            let desk = played(display, scale);
            let picture = desk.picture_on(1, display, scale);
            let paths = picture.vector_paths();
            // The host leaves out a path it refuses without a word: the grain reaches everywhere.
            let grain = paths.iter().filter(|path| {
                let long = path.commands.len() > 32;
                long && path.stroke.is_some_and(|stroke| stroke.color.0[3] < 0.3)
            });
            let view = RectF::new(0.0, 0.0, display[2], display[3]);
            let combed: f32 = grain
                .filter_map(|path| path.bounds.intersect(view))
                .map(|bounds| bounds.width * bounds.height)
                .sum();
            assert!(
                combed > 0.9 * view.width * view.height,
                "{display:?} at {scale}"
            );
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
                assert!(side <= MAX_VECTOR_TILE_DIMENSION, "{side}");
                assert_eq!(tile.scale, scale, "{side} on {display:?} at {scale}");
            }
        }
    }
}

#[test]
fn every_display_has_an_instrument_of_its_own_and_one_voice() {
    let side = [1_280.0, -40.0, 1_600.0, 900.0];
    let mut desk = Desk::new(built_in(), &[(DISPLAY, 1.0), (side, 1.0)], &[]);
    let still = drawn(&desk.picture_on(2, side, 1.0));
    let there = |x: f32| [1_280.0 + x * 1.25, -40.0 + MIDDLE * 1.25];
    assert_eq!(
        wires(&desk.strum(&[there(FIRST - 20.0), there(FIRST + 30.0)])),
        [0]
    );
    assert!(bent(&desk.picture()).is_empty());
    assert_ne!(drawn(&desk.picture_on(2, side, 1.0)), still);
    desk.settle(FRAME_MS);
    // One sweep over both plays both, and sounds each string once.
    let heard = desk.strum(&[[FIRST - 20.0, MIDDLE], there(FIRST + 30.0)]);
    assert_eq!(wires(&heard), [0, 1, 2, 3, 4, 5, 6, 0]);
    desk.settle(FRAME_MS);
    assert_eq!(drawn(&desk.picture_on(2, side, 1.0)), still);

    // A display the host moved takes its strings along.
    let moved = [1_280.0, 0.0, 1_600.0, 900.0];
    desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: moved,
        scale: 1.0,
    });
    desk.tick(FRAME_MS);
    let there = |x: f32| [1_280.0 + x * 1.25, MIDDLE * 1.25];
    assert_eq!(
        wires(&desk.strum(&[there(FIRST - 20.0), there(FIRST + 30.0)])),
        [0]
    );
    // One too small for the instrument stays bare.
    let tiny = [0.0, 0.0, 600.0, 340.0];
    assert!(desk.picture_on(3, tiny, 1.0).decorations.is_empty());
}

#[test]
fn it_shows_plays_and_wakes_for_nothing_where_the_person_wants_none() {
    let pluck = [[FIRST - 10.0, MIDDLE], [FIRST + 30.0, MIDDLE]];
    let mut desk = Desk::bare();
    let still = drawn(&desk.picture());
    assert!(!still.is_empty());
    let shown = |desk: &Desk| {
        desk.runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(0.0, 0.0, 1_280.0, 720.0),
                scale_factor: 1.0,
                protected: HostProtectedZones::default(),
            },
        );
        desk.runner.wait_idle();
        let picture = desk.runner.latest_snapshot(1);
        picture.map_or(0, |picture| picture.decorations.len())
    };
    let reduced = AccessibilityOverrides {
        reduce_motion: true,
        ..NORMAL
    };
    let plain = AccessibilityOverrides {
        high_contrast: true,
        ..NORMAL
    };
    let effectless = AccessibilityOverrides {
        screen_effects_off: true,
        ..NORMAL
    };
    for silent in [
        policy(reduced, SandboxPlanePolicy::Normal),
        policy(plain, SandboxPlanePolicy::Normal),
        policy(effectless, SandboxPlanePolicy::Normal),
        policy(NORMAL, SandboxPlanePolicy::ExclusiveLock),
    ] {
        // At rest, the same picture is back at once.
        desk.runner.set_policy(silent);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        // Strums meanwhile sound nothing, then or later.
        assert!(desk.strum(&pluck).is_empty(), "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        desk.tick(300.0);
        desk.runner.set_policy(PLAYING);
        desk.settle(FRAME_MS);
        assert!(desk.runner.drain_audio_commands().is_empty());
        assert_eq!(drawn(&desk.picture()), still, "{silent:?}");

        // Stopped while a string swings, it goes on from there and comes to rest by itself.
        assert_eq!(desk.strum(&pluck).len(), 1, "{silent:?}");
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        desk.runner.set_policy(silent);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        desk.runner.set_policy(PLAYING);
        assert_eq!(desk.wake(), WorldWakeState::Immediate, "{silent:?}");
        desk.tick(FRAME_MS);
        assert_eq!(bent(&desk.picture()).len(), 1, "{silent:?}");
        assert!(desk.settle(FRAME_MS) > 500.0, "{silent:?}");
        assert_eq!(drawn(&desk.picture()), still, "{silent:?}");

        // A string on the pick is let go of unheard.
        desk.press(FIRST - 10.0, MIDDLE);
        assert!(desk.slide(FIRST + 12.0, MIDDLE).is_empty());
        desk.runner.set_policy(silent);
        assert!(desk.slide(FIRST + 14.0, MIDDLE).is_empty());
        desk.runner.set_policy(PLAYING);
        // High contrast alone stops the world whole and takes no button from it, so there the
        // same pull goes on afterwards.
        let goes_on = silent.accessibility.high_contrast;
        let heard = desk.slide(FIRST + 30.0, MIDDLE);
        assert_eq!(heard.len(), usize::from(goes_on), "{silent:?}");
        desk.release(FIRST + 30.0, MIDDLE);
        desk.settle(FRAME_MS);
        assert_eq!(drawn(&desk.picture()), still, "{silent:?}");
        assert_eq!(wires(&desk.strum(&pluck)), [0], "{silent:?}");
        desk.settle(FRAME_MS);
    }
}

#[test]
fn a_muted_sound_or_a_withheld_pointer_keeps_it_quiet() {
    let pluck = [[FIRST - 10.0, MIDDLE], [FIRST + 30.0, MIDDLE]];
    let mut desk = Desk::bare();
    // Muted, the strings still swing, and nothing is kept to sound later.
    desk.runner.set_policy(WorldPolicy {
        audio_enabled: false,
        ..PLAYING
    });
    for _ in 0..20 {
        assert!(desk.strum(&pluck).is_empty());
    }
    assert_eq!(bent(&desk.picture()).len(), 1);
    desk.runner.set_policy(PLAYING);
    assert!(desk.runner.drain_audio_commands().is_empty());
    assert_eq!(wires(&desk.strum(&pluck)), [0]);
    desk.settle(FRAME_MS);

    // Withheld, neither pick plays, not even one that was on its way.
    let withheld = [
        WorldPolicy {
            pointer_withheld: true,
            ..PLAYING
        },
        WorldPolicy {
            host_card_shown: true,
            ..PLAYING
        },
    ];
    for withheld in withheld {
        desk.windows = vec![window(1, 300.0, MIDDLE)];
        desk.runner.set_window_rects(&desk.windows);
        desk.press(FIRST - 10.0, MIDDLE);
        assert!(desk.slide(FIRST + 12.0, MIDDLE).is_empty());
        desk.runner.set_policy(withheld);
        assert!(desk.slide(FIRST + 60.0, MIDDLE).is_empty());
        assert!(bent(&desk.picture()).is_empty(), "it sprang back");
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        desk.now += FRAME_MS;
        desk.windows = vec![window(1, LAST + 40.0, MIDDLE)];
        desk.runner.push_event(WorldEvent::WindowMoved {
            window_id: 1,
            rect: desk.windows[0].rect,
            velocity: [0.0; 2],
            timestamp_ms: desk.now,
        });
        desk.runner.set_window_rects(&desk.windows);
        desk.tick(0.0);
        assert!(desk.runner.drain_audio_commands().is_empty());
        // The button was let go of with the pointer: it takes another press to play.
        desk.windows.clear();
        desk.runner.set_window_rects(&[]);
        desk.runner.set_policy(PLAYING);
        desk.slide(FIRST - 10.0, MIDDLE);
        assert!(desk.slide(LAST + 60.0, MIDDLE).is_empty());
        assert_eq!(wires(&desk.strum(&pluck)), [0]);
        desk.settle(FRAME_MS);
    }
}

/// The mean colour of the pixels around `x`, `y`, `half` to either side.
fn colour(pixels: &[u8], x: usize, y: usize, half: usize) -> [f32; 3] {
    let side = half * 2 + 1;
    let mut sum = [0.0; 3];
    for (dx, dy) in (0..side).flat_map(|dx| (0..side).map(move |dy| (dx, dy))) {
        let at = ((y + dy - half) * 1_280 + x + dx - half) * 4;
        for (sum, channel) in sum.iter_mut().zip(&pixels[at..at + 3]) {
            *sum += f32::from(*channel) / (side * side) as f32;
        }
    }
    sum
}

#[test]
fn the_instrument_looks_alike_on_every_tier() {
    let mut desk = Desk::bare();
    desk.press(FIRST - 10.0, MIDDLE);
    desk.slide(FIRST + 18.0, MIDDLE);
    let picture = desk.picture();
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
        tree.upsert_node(drawn.node.clone()).unwrap();
    }
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let config = SceneRendererConfig {
            allow_software_vulkan: true,
            pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
            ..SceneRendererConfig::default()
        };
        let mut renderer = SceneRenderer::with_tier(tier, config).unwrap();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [1_280, 720])
            .unwrap();
        let at = |x: f32, y: f32, half| colour(&frame.pixels, x as usize, y as usize, half);
        // Warm cherry in the light, near black at the rim, darker under the strings.
        let [red, green, blue] = at(520.0, 60.0, 4);
        assert!(red > 100.0 && red > green * 1.4 && green > blue, "{tier:?}");
        assert!(at(3.0, 300.0, 2)[0] < red * 0.7, "{tier:?}");
        assert!(at(890.0, 380.0, 4)[0] < red * 0.8, "{tier:?}");
        // The rose's centre is cherry in brass, and ebony around that.
        assert!(at(273.0, 365.0, 1)[0] > 100.0, "{tier:?}");
        assert!(at(270.0, 351.0, 1)[0] < 60.0, "{tier:?}");
        // The first string is pulled off its place onto the pick; the others are straight.
        let middle = MIDDLE.floor();
        let bright = |x: f32| at(x, middle, 1).iter().sum::<f32>();
        assert!(bright(FIRST + 18.0) > bright(FIRST) + 100.0, "{tier:?}");
        assert!(
            bright(string(3)) > bright(string(3) + 20.0) + 100.0,
            "{tier:?}"
        );
    }
}

#[test]
fn fractional_scale_150_percent_draws_active_board_without_falling_back_to_silent() {
    let announced = [0.0, 0.0, 1_707.0, 960.0];
    let rendered = [0.0, 0.0, 2_560.0 / 1.5, 960.0];
    let mut desk = Desk::new(built_in(), &[(announced, 1.5)], &[]);
    let still = drawn(&desk.picture_on(1, rendered, 1.5));
    assert!(!still.is_empty());

    let unit = (announced[2] / 1_280.0)
        .min(announced[3] / 720.0)
        .min(2.0)
        .min(4.2 / 1.5);
    let x = |u: f32| announced[2] * 0.5 + (u - 640.0) * unit;
    desk.press(x(FIRST - 20.0), announced[3] * 0.5);
    let heard = desk.slide(x(FIRST + 40.0), announced[3] * 0.5);
    assert_eq!(wires(&heard), [0]);
    desk.release(x(FIRST + 40.0), announced[3] * 0.5);

    let ringing = drawn(&desk.picture_on(1, rendered, 1.5));
    assert_ne!(
        ringing, still,
        "150% fractional-scale viewport must draw the ringing board instead of Bank::SILENT"
    );
    desk.settle(FRAME_MS);
    assert_eq!(drawn(&desk.picture_on(1, rendered, 1.5)), still);
}
