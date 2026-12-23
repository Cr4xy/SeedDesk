//! A star that swells and chimes when pressed, a crystal that turns while it
//! swells, a texture that remembers, and windows that wave. It uses every way
//! out of the sandbox a world has.

use seeddesk_theme_kit::geom2d::star;
use seeddesk_theme_kit::lattice_curves::{bend, wave, Axis};
use seeddesk_theme_kit::math::{clamp01, length2};
use seeddesk_theme_kit::mesh3d::MeshBuffers;
use seeddesk_theme_kit::motion::{Spring1D, SpringTuning};
use seeddesk_theme_sdk::{
    dt_ms, events, play_synth, set_idle, set_next_wake_ms, write_data_texture, DecorationLayer,
    LatticeAnswer, LatticeSlot, Mesh3dDesc, Mesh3dLight, MeshPose, PathStyle, Rect, Stroke,
    SynthVoice, SynthWaveform, VectorPathBuilder, WindowLatticeRequest, WorldCell, WorldEvent,
};

struct World {
    presses: u32,
    /// How fast the newest window to move did, in logical pixels per second.
    window_speed: f32,
    swell: Spring1D,
    turn: f32,
    steps: u32,
}

static WORLD: WorldCell<World> = WorldCell::new(World {
    presses: 0,
    window_speed: 0.0,
    swell: Spring1D::at(0.0),
    turn: 0.0,
    steps: 0,
});
static LATTICE: LatticeSlot = LatticeSlot::new();

const SWELLING: SpringTuning = SpringTuning {
    frequency_hz: 3.0,
    damping_ratio: 0.5,
};
const STAR: [f32; 2] = [64.0, 32.0];
const CRYSTAL: [f32; 2] = [64.0, 88.0];

fn step() {
    WORLD.with(|world| {
        world.steps += 1;
        for event in events() {
            match event {
                WorldEvent::PointerButton {
                    pressed: true, pos, ..
                } => {
                    world.presses += 1;
                    world.swell.velocity += 20.0;
                    play_synth(&SynthVoice {
                        waveform: SynthWaveform::DampedHarmonic,
                        frequency_hz: 440.0 + 110.0 * world.presses as f32,
                        duration_ms: 180.0,
                        gain: 0.2,
                        attack_ms: 2.0,
                        decay_ms: 120.0,
                        brightness: 0.4,
                        pan: clamp01(pos[0] / 128.0) * 2.0 - 1.0,
                    });
                }
                WorldEvent::WindowMoved { velocity, .. } => world.window_speed = length2(velocity),
                _ => {}
            }
        }
        world.swell.step(SWELLING, dt_ms());
        let resting = world.swell.settle(0.01);
        world.turn += world.swell.value * 0.1;
        let remembered = [
            [world.presses as f32, world.steps as f32, 0.0, 1.0],
            [world.window_speed, world.swell.value, world.turn, 1.0],
        ];
        let _ = write_data_texture(1, 2, 1, remembered.as_flattened());
        if resting {
            set_idle();
        } else {
            set_next_wake_ms(0);
        }
    });
}

fn render(_output_id: u32) {
    WORLD.with(|world| {
        let size = 20.0 + clamp01(world.swell.value) * 8.0;
        let mut path = VectorPathBuilder::<16>::new();
        if star(&mut path, STAR, [size, size * 0.45], 5, world.turn).is_ok() {
            let style = PathStyle {
                stroke: Some(Stroke::new(0x4020_00ff, 1.5).rounded()),
                ..PathStyle::filled(0xffc0_40ff) // theme-ratchet: content
            };
            let _ = path.emit(DecorationLayer::Background, &style);
        }

        let mut buffers = MeshBuffers::<128, 192>::new();
        let mut mesh = buffers.builder();
        mesh.set_color(0x60a0_ffff);
        if mesh.crystal(6, 14.0, 12.0, 14.0).is_ok() {
            let [x, y] = CRYSTAL;
            let pose = MeshPose {
                center: [x, y, 0.0],
                rotation: [1.2, 0.3 + world.turn, 0.0],
            };
            let desc = Mesh3dDesc::new(Rect::new(x - 32.0, y - 32.0, 64.0, 64.0), pose);
            let white = 0xffff_ffff; // theme-ratchet: content
            let light = Mesh3dLight::directional([0.3, 0.5, -1.0], white, 1.5);
            let _ = mesh.emit(DecorationLayer::Background, &desc, &[light]);
        }
    });
}

fn bend_window(request: &WindowLatticeRequest) -> LatticeAnswer {
    LATTICE.answer(request, |lattice| {
        let height = request.height * 0.05 * request.progress;
        bend(lattice, wave(Axis::Across, height, 1.0, 0.0));
    })
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);
