//! Simulations as material passes: a wave equation stepped by a WGSL shader around walls given
//! in a data texture, on the CPU evaluator and against scalar Rust, in each state format; the
//! fixed-step clock that paces them; and float state and data textures on every tier.

use seeddesk_scene::{
    FrameEvalContext, MaterialInput, NodeKind, RectF, ResourceId, SceneNode, SceneTree, ShaderId,
    Transform3D,
};

use super::cpu::{run_material_pass_cpu, MaterialKernel};
use super::pingpong::{f32_to_half, half_to_f32, VerifiedMaterialShader};
use super::*;
use crate::test_support::{cpu, frame_px, gles, material_pass_node, scene_of, vulkan};
use crate::wgsl::{validate_and_compile_with_policy, CpuShader, ShaderPolicy};

fn verified(fragment: &str) -> VerifiedMaterialShader {
    let source = format!("{MATERIAL_PASS_PRELUDE_WGSL}{fragment}");
    let compiled = validate_and_compile_with_policy(&source, &ShaderPolicy::theme_material())
        .unwrap_or_else(|error| panic!("{error:#}"));
    VerifiedMaterialShader::verify(compiled).unwrap_or_else(|error| panic!("{error:#}"))
}

fn lowered(fragment: &str) -> CpuShader {
    let module =
        naga::front::wgsl::parse_str(&verified(fragment).compiled().normalized_wgsl).unwrap();
    CpuShader::from_material(
        &module,
        MATERIAL_PASS_VERTEX_ENTRY,
        MATERIAL_PASS_FRAGMENT_ENTRY,
    )
    .unwrap()
}

/// One step of a damped wave equation: the height now in `x`, the height before in `y`, spread
/// by a five-point Laplacian. The second input holds up to eight walls, one to a texel, as
/// left, top, right and bottom in cells. Nothing flows into a wall or over the edge.
/// `params[0]`: the squared wave speed, the share of motion kept per step, the diffusion.
const WAVE_STEP: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let p = floor(v.position.xy);
    let size = mp.target_size.xy;
    let near_x = p.xxxx + vec4<f32>(-1.0, 1.0, 0.0, 0.0);
    let near_y = p.yyyy + vec4<f32>(0.0, 0.0, -1.0, 1.0);
    var dry = false;
    var shut = (near_x < vec4<f32>(0.0)) | (near_y < vec4<f32>(0.0))
        | (near_x >= size.xxxx) | (near_y >= size.yyyy);
    for (var i: i32 = 0; i < 8; i += 1) {
        let wall = load_input1(vec2<f32>(f32(i), 0.0));
        dry = dry | (all(p >= wall.xy) & all(p < wall.zw));
        shut = shut | ((near_x >= wall.xxxx) & (near_x < wall.zzzz)
            & (near_y >= wall.yyyy) & (near_y < wall.wwww));
    }
    if dry {
        return vec4<f32>(0.0);
    }
    let here = load_input0(p).xy;
    let w = load_input0(vec2<f32>(near_x.x, near_y.x)).xy;
    let e = load_input0(vec2<f32>(near_x.y, near_y.y)).xy;
    let n = load_input0(vec2<f32>(near_x.z, near_y.z)).xy;
    let s = load_input0(vec2<f32>(near_x.w, near_y.w)).xy;
    let kept = mp.params[0].y;
    let speed = here.x - kept * here.y;
    let heights = vec4<f32>(w.x, e.x, n.x, s.x);
    let speeds = heights - kept * vec4<f32>(w.y, e.y, n.y, s.y);
    let open = select(vec4<f32>(1.0), vec4<f32>(0.0), shut);
    let spread = dot(open, heights - vec4<f32>(here.x));
    let drag = dot(open, speeds - vec4<f32>(speed));
    let next = kept * (here.x + speed) + mp.params[0].x * spread + mp.params[0].z * drag;
    return vec4<f32>(next, here.x, 0.0, 0.0);
}
";

/// The water between two steps: their heights mixed by `params[0].x`, lit by their slope.
const WATER_SURFACE: &str = "
fn height(p: vec2<f32>) -> f32 {
    let state = load_input0(p).xy;
    return mix(state.y, state.x, mp.params[0].x);
}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let p = v.position.xy;
    let slope = vec2<f32>(height(p + vec2<f32>(1.0, 0.0)) - height(p - vec2<f32>(1.0, 0.0)),
        height(p + vec2<f32>(0.0, 1.0)) - height(p - vec2<f32>(0.0, 1.0)));
    let normal = normalize(vec3<f32>(-slope * mp.params[0].y, 1.0));
    let light = normalize(vec3<f32>(-0.4, -0.6, 0.7));
    let shine = pow(max(dot(normal, light), 0.0), 24.0);
    let deep = mix(mp.params[1].rgb, mp.params[2].rgb, smoothstep(-0.2, 0.2, height(p)));
    return vec4<f32>(saturate(deep + vec3<f32>(shine)), 1.0);
}
";

const SIZE: [u32; 2] = [96, 54];
const STEPS: usize = 204;
const STEP_HZ: f32 = 600.0;

#[derive(Clone, Copy)]
struct Physics {
    c2: f32,
    kept: f32,
    diffusion: f32,
}

impl Physics {
    fn new() -> Self {
        Self {
            c2: 0.2,
            kept: (-1.0f32 / STEP_HZ).exp(),
            diffusion: 0.025,
        }
    }
}

type Wall = [f32; 4];

fn inside(wall: Wall, x: i64, y: i64) -> bool {
    let (x, y) = (x as f32, y as f32);
    x >= wall[0] && x < wall[2] && y >= wall[1] && y < wall[3]
}

/// The shader's step in scalar Rust.
fn reference_step(
    state: &[[f32; 2]],
    size: [u32; 2],
    walls: &[Wall],
    by: Physics,
) -> Vec<[f32; 2]> {
    let [w, h] = size.map(i64::from);
    let closed = |x: i64, y: i64| {
        x < 0 || y < 0 || x >= w || y >= h || walls.iter().any(|wall| inside(*wall, x, y))
    };
    let mut next = Vec::with_capacity(state.len());
    for y in 0..h {
        for x in 0..w {
            if closed(x, y) {
                next.push([0.0; 2]);
                continue;
            }
            let [now, before] = state[(y * w + x) as usize];
            let speed = now - by.kept * before;
            let (mut spread, mut drag) = (0.0f32, 0.0f32);
            for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                if !closed(nx, ny) {
                    let [there, then] = state[(ny * w + nx) as usize];
                    spread += there - now;
                    drag += (there - by.kept * then) - speed;
                }
            }
            let height = by.kept * (now + speed) + by.c2 * spread + by.diffusion * drag;
            next.push([height, now]);
        }
    }
    next
}

/// A raised round of water at `at`, standing still but for the damping already under way.
fn drop_at(size: [u32; 2], at: [f32; 2], kept: f32) -> Vec<[f32; 2]> {
    (0..size[1])
        .flat_map(|y| (0..size[0]).map(move |x| [x as f32 - at[0], y as f32 - at[1]]))
        .map(|[x, y]| {
            let height = 0.6 * (-(x * x + y * y) / 12.0).exp();
            let height = if height < 1e-4 { 0.0 } else { height };
            [height, height / kept]
        })
        .collect()
}

/// The wave shader run on the CPU tier as its ping-pong passes run it.
struct Waves {
    shader: CpuShader,
    size: [u32; 2],
    format: PingPongFormat,
    state: [Vec<u8>; 2],
    walls: ResourceTextureStore,
    uniforms: MaterialPassUniforms,
}

impl Waves {
    const WALLS: ResourceId = ResourceId(1);

    fn new(size: [u32; 2], format: PingPongFormat, start: &[[f32; 2]], walls: &[Wall]) -> Self {
        let bytes = format.bytes_per_pixel();
        let mut state = vec![0u8; start.len() * bytes];
        for (out, [now, before]) in state.chunks_exact_mut(bytes).zip(start) {
            format.encode([*now, *before, 0.0, 0.0], out);
        }
        let mut listed = walls.to_vec();
        listed.resize(8, [0.0; 4]);
        let mut store = ResourceTextureStore::new();
        store.insert_data(Self::WALLS, 8, 1, &listed).unwrap();
        let by = Physics::new();
        let mut uniforms = MaterialPassUniforms {
            target_size: [size[0] as f32, size[1] as f32, 1.0, 1.0],
            rect: [0.0, 0.0, size[0] as f32, size[1] as f32],
            input0_size: [size[0] as f32, size[1] as f32, 1.0, 4.0],
            input1_size: [8.0, 1.0, 1.0, 1.0],
            ..MaterialPassUniforms::default()
        };
        uniforms.params[0] = [by.c2, by.kept, by.diffusion, 0.0];
        Self {
            shader: lowered(WAVE_STEP),
            size,
            format,
            state: [state.clone(), state],
            walls: store,
            uniforms,
        }
    }

    fn step(&mut self) {
        let [now, next] = &mut self.state;
        let input = InputImage {
            width: self.size[0],
            height: self.size[1],
            format: self.format,
            rgba: now,
        };
        let walls = self.walls.get(Self::WALLS).unwrap().image();
        run_material_pass_cpu(
            next,
            self.format,
            self.size,
            &self.uniforms,
            [Some(input), Some(walls)],
            MaterialKernel::Shader(&self.shader),
        );
        self.state.swap(0, 1);
    }

    fn heights(&self) -> Vec<[f32; 2]> {
        self.state[0]
            .chunks_exact(self.format.bytes_per_pixel())
            .map(|texel| {
                let [now, before, ..] = self.format.decode(texel);
                [now, before]
            })
            .collect()
    }
}

/// The largest and the root-mean-square difference of two states' heights.
fn height_error(a: &[[f32; 2]], b: &[[f32; 2]]) -> (f64, f64) {
    let (mut most, mut squares) = (0.0f64, 0.0f64);
    for (a, b) in a.iter().zip(b) {
        let off = f64::from(a[0]) - f64::from(b[0]);
        most = most.max(off.abs());
        squares += off * off;
    }
    (most, (squares / a.len() as f64).sqrt())
}

fn volume(state: &[[f32; 2]]) -> f64 {
    state.iter().map(|[now, _]| f64::from(*now)).sum()
}

#[test]
fn a_wave_shader_steps_as_scalar_rust_does_and_loses_only_what_damping_takes() {
    let by = Physics::new();
    let walls = [[60.0, 10.0, 70.0, 40.0], [20.0, 34.0, 44.0, 48.0]];
    let start = drop_at(SIZE, [40.0, 22.0], by.kept);
    let mut waves = Waves::new(SIZE, PingPongFormat::Rgba32f, &start, &walls);
    let mut reference = start.clone();
    for _ in 0..STEPS {
        waves.step();
        reference = reference_step(&reference, SIZE, &walls, by);
    }
    let heights = waves.heights();
    let (most, rms) = height_error(&heights, &reference);
    assert!(most < 2e-6 && rms < 5e-7, "max {most:e}, rms {rms:e}");

    // Reflecting walls and edges neither take water nor add any: only the damping does, each
    // step the same share.
    let wet = |x: i64, y: i64| !walls.iter().any(|wall| inside(*wall, x, y));
    let left = volume(&start) * f64::from(by.kept).powi(STEPS as i32);
    let lost_to_walls: f64 = start
        .iter()
        .enumerate()
        .filter(|(at, _)| {
            let at = *at as i64;
            !wet(at % i64::from(SIZE[0]), at / i64::from(SIZE[0]))
        })
        .map(|(_, [now, _])| f64::from(*now))
        .sum();
    assert_eq!(lost_to_walls, 0.0, "the drop falls clear of the walls");
    let now = volume(&heights);
    assert!((now - left).abs() < 1e-3 * left, "{now} of {left}");
    let highest = heights
        .iter()
        .fold(0.0f32, |most, [h, _]| most.max(h.abs()));
    assert!((0.005..0.6).contains(&highest), "{highest}");
}

#[test]
fn walls_in_a_data_texture_turn_waves_back_exactly() {
    let by = Physics::new();
    let start = drop_at(SIZE, [30.0, 26.0], by.kept);
    let run = |walls: &[Wall]| {
        let mut waves = Waves::new(SIZE, PingPongFormat::Rgba32f, &start, walls);
        for _ in 0..STEPS {
            waves.step();
        }
        waves.heights()
    };
    let at = |state: &[[f32; 2]], x: u32, y: u32| state[(y * SIZE[0] + x) as usize][0];
    // A wall from edge to edge, and one with a way round it.
    let free = run(&[]);
    let shut = run(&[[48.0, 0.0, 50.0, 54.0]]);
    let gap = run(&[[48.0, 0.0, 50.0, 40.0]]);
    for y in 0..SIZE[1] {
        for x in 48..SIZE[0] {
            assert_eq!(
                at(&shut, x, y),
                0.0,
                "nothing passes the wall at ({x}, {y})"
            );
        }
    }
    let behind = |state: &[[f32; 2]]| {
        (0..SIZE[1])
            .flat_map(|y| (50..SIZE[0]).map(move |x| (x, y)))
            .fold(0.0f32, |most, (x, y)| most.max(at(state, x, y).abs()))
    };
    assert!(behind(&free) > 0.01 && behind(&gap) > 0.001);
    let turned_back = (0..SIZE[1])
        .map(|y| (at(&shut, 46, y) - at(&free, 46, y)).abs())
        .fold(0.0f32, f32::max);
    assert!(turned_back > 0.005, "{turned_back}");

    // A wall mirrors: the water before it moves as half of a basin twice as wide, with a drop
    // on each side, would. The last place may differ, as the drops are laid out in floats.
    let mirrored: Vec<[f32; 2]> = {
        let other = drop_at(SIZE, [65.0, 26.0], by.kept);
        start
            .iter()
            .zip(&other)
            .map(|(a, b)| [a[0] + b[0], a[1] + b[1]])
            .collect()
    };
    let mut both = Waves::new(SIZE, PingPongFormat::Rgba32f, &mirrored, &[]);
    for _ in 0..STEPS {
        both.step();
    }
    // The basin's right edge lies at 96, 48 cells past the wall, and its left at 0, 48 before.
    let both = both.heights();
    for y in 0..SIZE[1] {
        for x in 0..48 {
            let (one, two) = (at(&shut, x, y), at(&both, x, y));
            assert!((one - two).abs() < 2e-4, "({x}, {y}): {one} and {two}");
        }
    }
}

#[test]
fn half_float_state_stays_near_the_wave_and_eight_bits_cannot_hold_it() {
    let by = Physics::new();
    let walls = [[60.0, 10.0, 70.0, 40.0]];
    let start = drop_at(SIZE, [40.0, 22.0], by.kept);
    let mut reference = start.clone();
    for _ in 0..STEPS {
        reference = reference_step(&reference, SIZE, &walls, by);
    }
    let error_in = |format| {
        let mut waves = Waves::new(SIZE, format, &start, &walls);
        for _ in 0..STEPS {
            waves.step();
        }
        height_error(&waves.heights(), &reference)
    };
    let (full, _) = error_in(PingPongFormat::Rgba32f);
    let (half, _) = error_in(PingPongFormat::Rgba16f);
    let (eight, _) = error_in(PingPongFormat::Rgba8);
    assert!(full < 2e-6, "{full:e}");
    assert!(half > 100.0 * full && half < 0.05, "{half:e}");
    assert!(eight > half, "{eight:e} against {half:e}");
}

#[test]
fn the_water_surface_shader_agrees_with_rust_between_two_steps() {
    let by = Physics::new();
    let start = drop_at(SIZE, [40.0, 22.0], by.kept);
    let mut waves = Waves::new(SIZE, PingPongFormat::Rgba32f, &start, &[]);
    for _ in 0..40 {
        waves.step();
    }
    let state = waves.heights();
    let (low, high) = ([0.02f32, 0.1, 0.2], [0.2f32, 0.5, 0.6]);
    let shader = lowered(WATER_SURFACE);
    let shade = |alpha: f32| {
        let mut uniforms = waves.uniforms;
        uniforms.params[0] = [alpha, 7.0, 0.0, 0.0];
        uniforms.params[1] = [low[0], low[1], low[2], 0.0];
        uniforms.params[2] = [high[0], high[1], high[2], 0.0];
        let input = InputImage {
            width: SIZE[0],
            height: SIZE[1],
            format: waves.format,
            rgba: &waves.state[0],
        };
        let format = PingPongFormat::Rgba32f;
        let mut target = vec![0u8; state.len() * format.bytes_per_pixel()];
        run_material_pass_cpu(
            &mut target,
            format,
            SIZE,
            &uniforms,
            [Some(input), None],
            MaterialKernel::Shader(&shader),
        );
        target
            .chunks_exact(format.bytes_per_pixel())
            .map(|texel| format.decode(texel))
            .collect::<Vec<_>>()
    };
    let expected = |alpha: f32, x: i64, y: i64| {
        let height = |x: i64, y: i64| {
            let x = x.clamp(0, i64::from(SIZE[0]) - 1);
            let y = y.clamp(0, i64::from(SIZE[1]) - 1);
            let [now, before] = state[(y * i64::from(SIZE[0]) + x) as usize];
            before * (1.0 - alpha) + now * alpha
        };
        let unit = |v: [f32; 3]| {
            let length = v.iter().map(|c| c * c).sum::<f32>().sqrt();
            v.map(|c| c / length)
        };
        let slope = [
            height(x + 1, y) - height(x - 1, y),
            height(x, y + 1) - height(x, y - 1),
        ];
        let normal = unit([-slope[0] * 7.0, -slope[1] * 7.0, 1.0]);
        let light = unit([-0.4, -0.6, 0.7]);
        let facing: f32 = (0..3).map(|i| normal[i] * light[i]).sum();
        let shine = facing.max(0.0).powf(24.0);
        let t = ((height(x, y) + 0.2) / 0.4).clamp(0.0, 1.0);
        let t = t * t * (3.0 - 2.0 * t);
        let rgb: [f32; 3] =
            std::array::from_fn(|c| (low[c] * (1.0 - t) + high[c] * t + shine).clamp(0.0, 1.0));
        [rgb[0], rgb[1], rgb[2], 1.0]
    };
    for alpha in [0.0, 0.35, 1.0] {
        for (at, got) in shade(alpha).into_iter().enumerate() {
            let (x, y) = (
                at as i64 % i64::from(SIZE[0]),
                at as i64 / i64::from(SIZE[0]),
            );
            let want = expected(alpha, x, y);
            for c in 0..4 {
                assert!(
                    (got[c] - want[c]).abs() < 1e-5,
                    "alpha {alpha} at ({x}, {y}): {got:?}, not {want:?}"
                );
            }
        }
    }
    assert_ne!(shade(0.0), shade(1.0), "the two steps look different");
}

#[test]
fn every_half_float_survives_and_others_round_to_the_nearest() {
    for half in 0..=u16::MAX {
        let value = half_to_f32(half);
        if value.is_nan() {
            assert!(half & 0x7c00 == 0x7c00 && half & 0x3ff != 0);
            assert!(half_to_f32(f32_to_half(value)).is_nan());
            continue;
        }
        assert_eq!(f32_to_half(value), half, "{value:e}");
        // Halfway to the next one up goes to the even of the two, a little less goes back.
        if half & 0x7fff < 0x7bff {
            let next = half_to_f32(half + 1);
            let middle = (value + next) / 2.0;
            let even = half + (half & 1);
            assert_eq!(f32_to_half(middle), even, "{middle:e}");
            let below = f32::from_bits(middle.to_bits() - 1);
            assert_eq!(f32_to_half(below), half, "{below:e}");
        }
    }
    for (value, want) in [
        (1.0, 1.0),
        (-0.5, -0.5),
        (65_504.0, 65_504.0),
        (65_519.0, 65_504.0),
        (65_520.0, f32::INFINITY),
        (1e-9, 0.0),
    ] {
        assert_eq!(half_to_f32(f32_to_half(value)), want, "{value}");
    }
}

#[test]
fn a_data_texture_holds_at_most_64_kib_of_finite_floats() {
    let mut store = ResourceTextureStore::new();
    let id = ResourceId(3);
    store
        .insert_data(
            id,
            2,
            1,
            &[
                [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.1],
                [1.0e30, 1.0 / 3.0, f32::MIN_POSITIVE, 65_536.5],
            ],
        )
        .unwrap();
    let image = store.get(id).unwrap().image();
    assert_eq!(image.format, PingPongFormat::Rgba32f);
    assert_eq!(image.texel(0, 0), [0.0, 0.0, 0.0, -0.1]);
    assert_eq!(
        image.texel(1, 0),
        [1.0e30, 1.0 / 3.0, f32::MIN_POSITIVE, 65_536.5]
    );
    assert_eq!(image.texel(-7, 9), image.texel(0, 0), "clamped to the edge");

    let generation = store.get(id).unwrap().generation;
    let most = vec![[0.5; 4]; 4096];
    store.insert_data(id, 64, 64, &most).unwrap();
    assert!(store.get(id).unwrap().generation > generation);
    let over = vec![[0.5; 4]; 4097];
    for (width, height, texels) in [
        (4097, 1, &over[..]),
        (u32::MAX, u32::MAX, &most[..]),
        (64, 63, &most[..]),
        (0, 4, &[]),
    ] {
        assert!(store.insert_data(id, width, height, texels).is_err());
    }
    assert_eq!(
        store.get(id).unwrap().width,
        64,
        "a refused one changes nothing"
    );
}

#[test]
fn a_texture_no_store_could_have_held_is_not_put_back() {
    let mut store = ResourceTextureStore::new();
    let (picture, data) = (ResourceId(1), ResourceId(2));
    store.insert(picture, 2, 2, vec![7; 16]).unwrap();
    store.insert_data(data, 2, 1, &[[0.5; 4]; 2]).unwrap();
    let held = |id| store.get(id).unwrap().clone();
    let (good_picture, good_data) = (held(picture), held(data));
    let bytes = |len: usize| std::sync::Arc::new(vec![0u8; len]);
    let not_finite = |value: f32| {
        let mut rgba = good_data.rgba.to_vec();
        rgba[12..16].copy_from_slice(&value.to_ne_bytes());
        ResourceTexture {
            rgba: std::sync::Arc::new(rgba),
            ..good_data.clone()
        }
    };
    let sized = |of: &ResourceTexture, width, height, len| ResourceTexture {
        width,
        height,
        rgba: bytes(len),
        ..of.clone()
    };
    let refused = [
        ("a short picture", sized(&good_picture, 2, 2, 15)),
        ("a long picture", sized(&good_picture, 2, 2, 17)),
        (
            "a picture claiming more",
            sized(&good_picture, 2048, 2048, 16),
        ),
        ("no width", sized(&good_picture, 0, 2, 0)),
        ("no height", sized(&good_picture, 2, 0, 0)),
        (
            "a size past counting",
            sized(&good_picture, u32::MAX, u32::MAX, 16),
        ),
        (
            "a picture past its budget",
            sized(&good_picture, 4096, 1025, 4096 * 1025 * 4),
        ),
        ("short data", sized(&good_data, 2, 1, 16)),
        (
            "data past its budget",
            sized(&good_data, 4097, 1, 4097 * 16),
        ),
        (
            "a picture's bytes called data",
            ResourceTexture {
                format: PingPongFormat::Rgba32f,
                ..good_picture.clone()
            },
        ),
        (
            "half floats",
            ResourceTexture {
                format: PingPongFormat::Rgba16f,
                ..sized(&good_picture, 2, 2, 32)
            },
        ),
        ("no number", not_finite(f32::NAN)),
        ("infinity", not_finite(f32::NEG_INFINITY)),
    ];
    for (what, texture) in refused {
        assert!(store.restore(picture, texture.clone()).is_err(), "{what}");
        assert!(store.restore(ResourceId(3), texture).is_err(), "{what}");
    }
    assert_eq!(store.len(), 2);
    assert_eq!(store.get(picture), Some(&good_picture), "left as it was");

    store.restore(picture, good_data.clone()).unwrap();
    let put_back = store.get(picture).unwrap();
    assert_eq!(put_back.format, PingPongFormat::Rgba32f);
    assert_eq!(put_back.rgba, good_data.rgba);
    assert!(put_back.generation > good_data.generation);
}

/// Adds what the data texture's third texel says to the state before, and shows none of it.
const ACCUMULATE: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    return vec4<f32>(load_input0(v.position.xy).rgb + load_input1(vec2<f32>(2.0, 0.0)).rgb, 0.0);
}
";

/// Shows that state as colours 8 bits would never have kept it apart for.
const REVEAL: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let state = load_input0(v.position.xy);
    return vec4<f32>(-state.r / 4.0, state.g / 1000.0, (state.b - 0.3) * 1000.0, 1.0);
}
";

#[test]
fn float_state_and_data_textures_keep_their_values_on_every_tier() {
    let (step, show) = (ShaderId(0x5eed_0200), ShaderId(0x5eed_0201));
    let bounds = RectF::new(0.0, 0.0, 16.0, 16.0);
    let simulation = NodeKind::MaterialPass {
        bounds,
        shader_id: step,
        uniforms: [0.0; 16],
        inputs: vec![
            MaterialInput::PingPong(7),
            MaterialInput::Resource(ResourceId(4)),
        ],
        ping_pong_id: Some(7),
        quality_cost: 1,
    };
    let tree: SceneTree = scene_of(
        91,
        1,
        vec![
            SceneNode::new(seeddesk_scene::NodeId(2), simulation),
            material_pass_node(3, bounds, show, vec![MaterialInput::PingPong(7)], 1),
        ],
    );
    let data = [[0.0; 4], [9.0; 4], [-0.5, 150.0, 0.1001, 0.0]];
    for mut renderer in [cpu(), vulkan(), gles()] {
        for (id, shader) in [(step, ACCUMULATE), (show, REVEAL)] {
            renderer
                .register_verified_material_shader(id, &verified(shader))
                .unwrap();
        }
        renderer
            .register_data_texture(ResourceId(4), 3, 1, &data)
            .unwrap();
        for format in [PingPongFormat::Rgba32f, PingPongFormat::Rgba16f] {
            renderer.set_ping_pong_format(7, format);
            assert_eq!(renderer.ping_pong_iterations(7), None, "it starts over");
            let mut frame = None;
            for _ in 0..3 {
                let context = FrameEvalContext::default();
                frame = Some(renderer.render_scene(&tree, &context, [16, 16]).unwrap());
            }
            let frame = frame.unwrap();
            assert_eq!(renderer.ping_pong_iterations(7), Some(3));
            // After three steps: -1.5, 450 and 0.3003.
            let got = frame_px(&frame, 8, 8);
            for (channel, want) in [(0, 0.375), (1, 0.45), (2, 0.3)] {
                // A half float near 0.3 is good to about a ten-thousandth.
                let allowed = match (format, channel) {
                    (PingPongFormat::Rgba16f, 2) => 90.0,
                    _ => 1.5,
                };
                assert!(
                    (f64::from(got[channel]) - want * 255.0).abs() <= allowed,
                    "{:?} {format:?} channel {channel}: {got:?}",
                    frame.tier
                );
            }
        }
        // Back in 8 bits the same state is cut off at 0 and 1.
        renderer.set_ping_pong_format(7, PingPongFormat::Rgba8);
        let context = FrameEvalContext::default();
        let frame = renderer.render_scene(&tree, &context, [16, 16]).unwrap();
        assert_eq!(frame_px(&frame, 8, 8)[..2], [0, 0], "{:?}", frame.tier);
    }
}

/// Several steps of one simulation in a frame each read what the step before wrote, on every tier,
/// in a target a quarter of the display's size each way; only the pass showing the state colours
/// the screen, and Reduce motion holds the state as it stands.
#[test]
fn every_step_of_a_frame_feeds_the_next_and_the_pass_showing_it_on_every_tier() {
    use crate::AccessibilityOverrides;
    let (step, show) = (ShaderId(0x5eed_0210), ShaderId(0x5eed_0211));
    let whole = RectF::new(0.0, 0.0, 16.0, 16.0);
    let step_node = |id: u64| {
        SceneNode::new(
            seeddesk_scene::NodeId(id),
            NodeKind::MaterialPass {
                bounds: whole,
                shader_id: step,
                uniforms: [0.0; 16],
                inputs: vec![
                    MaterialInput::PingPong(1),
                    MaterialInput::Resource(ResourceId(4)),
                ],
                ping_pong_id: Some(1),
                quality_cost: 1,
            },
        )
    };
    // Shown on the left half only: the right half must stay as the steps left it, untouched.
    let left = RectF::new(0.0, 0.0, 8.0, 16.0);
    let shown = material_pass_node(4, left, show, vec![MaterialInput::PingPong(1)], 1);
    let tree = scene_of(94, 1, vec![step_node(2), step_node(3), shown.clone()]);
    let unstepped = scene_of(95, 1, vec![shown]);
    let data = [[0.0; 4], [9.0; 4], [-0.5, 150.0, 0.0, 0.0]];
    for mut renderer in [cpu(), vulkan(), gles()] {
        for (id, shader) in [(step, ACCUMULATE), (show, REVEAL)] {
            renderer
                .register_verified_material_shader(id, &verified(shader))
                .unwrap();
        }
        renderer
            .register_data_texture(ResourceId(4), 3, 1, &data)
            .unwrap();
        let context = FrameEvalContext::default();
        let plain = renderer
            .render_scene(&unstepped, &context, [16, 16])
            .unwrap();
        for format in [PingPongFormat::Rgba32f, PingPongFormat::Rgba16f] {
            renderer.set_ping_pong_format(1, format);
            renderer.set_ping_pong_scale(1, 0.25);
            assert_eq!(renderer.ping_pong_scale(1), 0.25);
            assert_eq!(renderer.ping_pong_iterations(1), None, "it starts over");
            let mut frame = None;
            for _ in 0..2 {
                frame = Some(renderer.render_scene(&tree, &context, [16, 16]).unwrap());
            }
            let frame = frame.unwrap();
            let what = format!("{:?} {format:?}", frame.tier);
            assert_eq!(renderer.ping_pong_iterations(1), Some(4), "{what}");
            // After four steps: -2 and 600, shown as a half and six tenths.
            let check = |frame: &crate::RenderedFrame, what: &str| {
                for (x, y) in [(1, 1), (4, 8), (7, 15)] {
                    let got = frame_px(frame, x, y);
                    for (channel, want) in [(0, 0.5), (1, 0.6)] {
                        assert!(
                            (f64::from(got[channel]) - want * 255.0).abs() <= 1.5,
                            "{what} at {x},{y} channel {channel}: {got:?}"
                        );
                    }
                }
                for (x, y) in [(8, 0), (12, 8), (15, 15)] {
                    assert_eq!(
                        frame_px(frame, x, y),
                        frame_px(&plain, x, y),
                        "{what}: the steps are shown nowhere at {x},{y}"
                    );
                }
            };
            check(&frame, &what);

            renderer.set_accessibility(AccessibilityOverrides {
                reduce_motion: true,
                ..AccessibilityOverrides::default()
            });
            let held = renderer.render_scene(&tree, &context, [16, 16]).unwrap();
            assert_eq!(renderer.ping_pong_iterations(1), Some(4), "{what} held");
            check(&held, &format!("{what} under Reduce motion"));
            renderer.set_accessibility(AccessibilityOverrides::default());
        }
        renderer.set_ping_pong_scale(1, 1.0);
        assert_eq!(
            renderer.ping_pong_iterations(1),
            None,
            "a new size starts over"
        );
    }
}

#[test]
fn a_simulation_scale_shrinks_its_targets_under_the_budget_s_own() {
    let shader = ShaderId(0x5eed_0212);
    let mut registry = CustomShaderRegistry::new();
    registry
        .register_verified(shader, &verified(ACCUMULATE))
        .unwrap();
    assert_eq!(registry.ping_pong_scale(1), 1.0, "full size unless set");
    assert!(registry.set_ping_pong_scale(1, 0.25));
    assert!(!registry.set_ping_pong_scale(1, 0.25), "set already");
    assert_eq!(registry.ping_pong_scale(1), 0.25);
    assert_eq!(registry.ping_pong_scale(2), 1.0, "each simulation its own");
    assert!(registry.set_ping_pong_scale(1, 0.0));
    assert_eq!(registry.ping_pong_scale(1), MIN_PING_PONG_SCALE);
    assert!(registry.set_ping_pong_scale(1, f32::NAN));
    assert_eq!(registry.ping_pong_scale(1), 1.0, "no number is full size");
    assert!(!registry.set_ping_pong_scale(1, 7.0), "held to full size");
    registry.set_ping_pong_scale(1, 0.25);

    let pass = |ping_pong_id: Option<u64>| {
        SceneNode::new(
            seeddesk_scene::NodeId(2),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 64.0, 64.0),
                shader_id: shader,
                uniforms: [0.0; 16],
                inputs: ping_pong_id.map_or_else(Vec::new, |id| vec![MaterialInput::PingPong(id)]),
                ping_pong_id,
                quality_cost: 1,
            },
        )
    };
    let planned = |ping_pong_id: Option<u64>, level: crate::quality::QualityLevel| {
        let evaluated =
            scene_of(96, 1, vec![pass(ping_pong_id)]).evaluate(&FrameEvalContext::default());
        let node = evaluated
            .nodes
            .iter()
            .find(|node| matches!(node.kind, NodeKind::MaterialPass { .. }))
            .unwrap();
        plan_custom_pass(node, &registry, level.budget(), [1920, 1080])
            .unwrap()
            .target_size
    };
    use crate::quality::QualityLevel;
    assert_eq!(planned(Some(1), QualityLevel::High), [480, 270]);
    assert_eq!(planned(Some(2), QualityLevel::High), [1920, 1080]);
    // A budget at half size halves the simulation's own quarter again.
    let half = QualityLevel::Medium.budget().ping_pong_scale;
    assert_eq!(half, 0.5);
    assert_eq!(planned(Some(1), QualityLevel::Medium), [240, 135]);
    // A pass reading a simulation is drawn at the display's size, whatever the simulation's.
    assert_eq!(planned(None, QualityLevel::High), [1920, 1080]);
}

/// Two columns each of infinity, minus infinity, no number, far past 1, below 0 and a half;
/// the lower half of the target has an alpha far past 1.
const EXTREMES: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let huge = mp.params[0].x * mp.params[0].x;
    var value = 0.5;
    switch i32(v.position.x * 16.0 / mp.target_size.x) / 2 {
        case 0: { value = huge; }
        case 1: { value = -huge; }
        case 2: { value = huge - huge; }
        case 3: { value = 1e20; }
        case 4: { value = -3.0; }
        default: {}
    }
    return vec4<f32>(vec3<f32>(value), select(1.0, 7.0, v.uv.y > 0.5));
}
";

/// Shows the simulation it reads as it stands, reading the state texel under each pixel at
/// whatever size the state is held.
const PASS_THROUGH: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    return load_input0(floor(v.position.xy * mp.input0_size.xy / mp.target_size.xy));
}
";

#[test]
fn state_past_every_colour_reaches_the_screen_alike_through_the_pass_showing_it() {
    use crate::quality::QualityLevel;
    use crate::test_support::{max_lsb_diff, on_first_use_config, renderer_on};
    use crate::{ColorSpaceMode, RenderTier, SceneRendererConfig};

    let (shader, show) = (ShaderId(0x5eed_0203), ShaderId(0x5eed_0204));
    let mut uniforms = [0.0; 16];
    uniforms[0] = 1e30;
    let bounds = RectF::new(0.0, 0.0, 16.0, 16.0);
    let pass = NodeKind::MaterialPass {
        bounds,
        shader_id: shader,
        uniforms,
        inputs: vec![],
        ping_pong_id: Some(7),
        quality_cost: 1,
    };
    let tree = scene_of(
        93,
        1,
        vec![
            SceneNode::new(seeddesk_scene::NodeId(2), pass),
            material_pass_node(3, bounds, show, vec![MaterialInput::PingPong(7)], 1),
        ],
    );
    let (material, shown) = (verified(EXTREMES), verified(PASS_THROUGH));
    // At half size the state is held in a quarter of the texels.
    for quality in [QualityLevel::High, QualityLevel::Medium] {
        for color_mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
            for format in [PingPongFormat::Rgba32f, PingPongFormat::Rgba16f] {
                let [on_cpu, on_vulkan, on_gles] =
                    [RenderTier::Cpu, RenderTier::Vulkan, RenderTier::Gles3].map(|tier| {
                        let config = SceneRendererConfig {
                            color_mode,
                            ..on_first_use_config(quality)
                        };
                        let mut renderer = renderer_on(tier, config);
                        for (id, verified) in [(shader, &material), (show, &shown)] {
                            renderer
                                .register_verified_material_shader(id, verified)
                                .unwrap();
                        }
                        renderer.set_ping_pong_format(7, format);
                        renderer
                            .render_scene(&tree, &FrameEvalContext::default(), [16, 16])
                            .unwrap()
                    });
                let what = format!("{quality:?} {color_mode:?} {format:?}");
                if quality == QualityLevel::High {
                    for (at, want) in [255, 0, 0, 255, 0, 128].into_iter().enumerate() {
                        for y in [2, 13] {
                            let got = frame_px(&on_cpu, at as u32 * 2, y);
                            assert!(got[0].abs_diff(want) <= 1, "{what}, {at}: {got:?}");
                            assert_eq!(got[3], 255, "{what}, {at}");
                        }
                    }
                }
                for frame in [on_vulkan, on_gles] {
                    let diff = max_lsb_diff(&on_cpu.pixels, &frame.pixels);
                    assert!(diff <= 2, "{what}: {:?} is {diff} off the CPU", frame.tier);
                }
            }
        }
    }
}

/// Paints every pixel a strong opaque red.
const OPAQUE_RED: &str = "
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    return vec4<f32>(0.9, 0.1, 0.1, 1.0);
}
";

/// State held in floats is never shown, even opaque, on any tier: only a pass reading it shows it.
/// State in eight bits is a picture and is shown as it is written.
#[test]
fn a_simulation_held_in_floats_never_paints_the_screen_on_any_tier() {
    let shader = ShaderId(0x5eed_0205);
    let pass = NodeKind::MaterialPass {
        bounds: RectF::new(0.0, 0.0, 16.0, 16.0),
        shader_id: shader,
        uniforms: [0.0; 16],
        inputs: vec![],
        ping_pong_id: Some(7),
        quality_cost: 1,
    };
    let tree = scene_of(97, 1, vec![SceneNode::new(seeddesk_scene::NodeId(2), pass)]);
    let nothing = scene_of(98, 1, Vec::new());
    let context = FrameEvalContext::default();
    for mut renderer in [cpu(), vulkan(), gles()] {
        renderer
            .register_verified_material_shader(shader, &verified(OPAQUE_RED))
            .unwrap();
        let plain = renderer.render_scene(&nothing, &context, [16, 16]).unwrap();
        for format in [
            PingPongFormat::Rgba32f,
            PingPongFormat::Rgba16f,
            PingPongFormat::Rgba8,
        ] {
            renderer.set_ping_pong_format(7, format);
            let frame = renderer.render_scene(&tree, &context, [16, 16]).unwrap();
            let what = format!("{:?} {format:?}", frame.tier);
            assert_eq!(renderer.ping_pong_iterations(7), Some(1), "{what} stepped");
            let got = frame_px(&frame, 8, 8);
            if format == PingPongFormat::Rgba8 {
                assert!(got[0] > 200 && got[1] < 60, "{what} shown: {got:?}");
            } else {
                assert_eq!(frame.pixels, plain.pixels, "{what} never shown");
            }
        }
    }
}

#[test]
fn a_simulations_format_is_planned_within_the_memory_of_one_target() {
    let shader = ShaderId(0x5eed_0202);
    let mut registry = CustomShaderRegistry::new();
    registry
        .register_verified(shader, &verified(ACCUMULATE))
        .unwrap();
    let node = SceneNode::new(
        seeddesk_scene::NodeId(2),
        NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, 64.0, 64.0),
            shader_id: shader,
            uniforms: [0.0; 16],
            inputs: vec![MaterialInput::PingPong(7)],
            ping_pong_id: Some(7),
            quality_cost: 1,
        },
    );
    let evaluated = scene_of(92, 1, vec![node]).evaluate(&FrameEvalContext::default());
    let pass = evaluated
        .nodes
        .iter()
        .find(|node| matches!(node.kind, NodeKind::MaterialPass { .. }))
        .unwrap();
    assert_eq!(pass.world_transform, Transform3D::IDENTITY);
    let budget = crate::quality::QualityLevel::High.budget();
    let mut sizes = Vec::new();
    for format in [
        PingPongFormat::Rgba8,
        PingPongFormat::Rgba16f,
        PingPongFormat::Rgba32f,
    ] {
        registry.set_ping_pong_format(7, format);
        assert!(!registry.set_ping_pong_format(7, format), "set already");
        let plan = plan_custom_pass(pass, &registry, budget, [3840, 2160]).unwrap();
        assert_eq!(plan.format, format);
        let [w, h] = plan.target_size.map(u64::from);
        assert!(w * h * format.bytes_per_pixel() as u64 <= MAX_PING_PONG_BYTES);
        sizes.push(w * h);
    }
    assert!(sizes[0] > sizes[1] && sizes[1] > sizes[2], "{sizes:?}");
}

const MS: u64 = 1_000_000;

fn steps(clock: &mut SimClock, frames: impl Iterator<Item = u64>) -> u32 {
    frames.map(|now| clock.advance(now).step_count).sum()
}

#[test]
fn the_clock_reaches_the_same_step_at_every_refresh_rate() {
    let run = |frames: u64, interval: u64| {
        let mut clock = SimClock::new(SimClockConfig::new(600));
        assert_eq!(clock.advance(0).step_count, 0, "the first frame starts it");
        steps(&mut clock, (1..=frames).map(|frame| frame * interval))
    };
    assert_eq!(run(17, 20 * MS), 204);
    assert_eq!(run(68, 5 * MS), 204);
    // However the frames fall, what counts is when the last one is shown.
    let mut uneven = SimClock::new(SimClockConfig::new(600));
    uneven.advance(0);
    assert_eq!(
        steps(
            &mut uneven,
            [
                3 * MS,
                4 * MS,
                61 * MS,
                140 * MS,
                340 * MS / 2,
                250 * MS,
                340 * MS
            ]
            .into_iter()
        ),
        204
    );

    // Timestamps cut to whole nanoseconds cost no frame a step, at any start.
    for (hz, per_frame) in [(30u64, 20), (60, 10), (120, 5), (200, 3)] {
        for start in [0, 12_345_678_901] {
            let mut clock = SimClock::new(SimClockConfig::new(600));
            let at =
                |frame: u64| start / 1_000_000_000 * 1_000_000_000 + frame * 1_000_000_000 / hz;
            clock.advance(at(0));
            for frame in 1..=3 * hz {
                let shown = clock.advance(at(frame));
                assert_eq!(shown.step_count, per_frame, "{hz} Hz, frame {frame}");
                assert!(shown.active && (0.0..=1.0).contains(&shown.interpolation_alpha));
            }
        }
    }
}

#[test]
fn the_clock_shows_a_frame_between_steps_where_it_falls() {
    let mut clock = SimClock::new(SimClockConfig::new(100));
    clock.advance(0);
    let frame = clock.advance(25 * MS);
    assert_eq!(frame.step_count, 2);
    assert!((frame.interpolation_alpha - 0.5).abs() < 1e-5, "{frame:?}");
    let frame = clock.advance(29 * MS);
    assert_eq!(
        frame.step_count, 0,
        "no step falls in it, and it still moves"
    );
    assert!((frame.interpolation_alpha - 0.9).abs() < 1e-5, "{frame:?}");
}

#[test]
fn the_clock_catches_up_only_so_far_after_a_stall() {
    let config = SimClockConfig {
        max_catchup_ns: 50 * MS,
        ..SimClockConfig::new(600)
    };
    let mut clock = SimClock::new(config);
    clock.advance(0);
    assert_eq!(clock.advance(3_600_000 * MS).step_count, 30);
    // What was cut is gone, not owed.
    assert_eq!(clock.advance(3_600_010 * MS).step_count, 6);
    // Time going back runs nothing, and the clock goes on from there.
    assert_eq!(clock.advance(MS).step_count, 0);
    assert_eq!(clock.advance(11 * MS).step_count, 6);
    assert_eq!(clock.advance(u64::MAX).step_count, 30);

    let none = SimClockConfig {
        max_catchup_ns: 0,
        ..SimClockConfig::new(0)
    };
    let mut slowest = SimClock::new(none);
    assert_eq!(slowest.config().step_hz, 1);
    slowest.advance(0);
    assert_eq!(
        slowest.advance(5_000 * MS).step_count,
        1,
        "always one at least"
    );
    assert_eq!(
        SimClock::new(SimClockConfig::new(5_000)).config().step_hz,
        1000
    );
}

#[test]
fn the_clock_comes_to_rest_and_starts_again_without_a_backlog() {
    let mut clock = SimClock::new(SimClockConfig {
        settle_after_ns: Some(500 * MS),
        ..SimClockConfig::new(600)
    });
    clock.advance(1_000 * MS);
    let mut ran = 0;
    for frame in 1..=49 {
        let shown = clock.advance((1_000 + frame * 10) * MS);
        assert!(shown.active, "still settling at {frame}");
        ran += shown.step_count;
    }
    let last = clock.advance(1_500 * MS);
    assert!(!last.active && !clock.is_active());
    assert_eq!(
        last.interpolation_alpha, 1.0,
        "the last step is what stays on show"
    );
    assert_eq!(ran + last.step_count, 300);
    for now in [1_510, 9_000] {
        let shown = clock.advance(now * MS);
        assert_eq!((shown.step_count, shown.active), (0, false));
    }

    clock.disturb(20_000 * MS);
    assert!(clock.is_active());
    assert_eq!(
        clock.advance(20_000 * MS).step_count,
        0,
        "no rest is caught up on"
    );
    assert_eq!(clock.advance(20_010 * MS).step_count, 6);
    // Something acting on it again puts its rest off.
    clock.disturb(20_400 * MS);
    assert!(clock.advance(20_600 * MS).active);
    assert!(!clock.advance(20_900 * MS).active);
}

#[test]
fn the_clock_settles_after_time_jumps_back_and_past_late_events() {
    let settling = || {
        SimClock::new(SimClockConfig {
            settle_after_ns: Some(500 * MS),
            ..SimClockConfig::new(600)
        })
    };
    // It had rested 300 ms when time went back, and rests the other 200 from there.
    let mut clock = settling();
    clock.advance(10_000 * MS);
    clock.advance(10_300 * MS);
    let back = clock.advance(1_000 * MS);
    assert_eq!((back.step_count, back.active), (0, true));
    assert!(clock.advance(1_199 * MS).active);
    assert!(!clock.advance(1_200 * MS).active);

    // An event that comes in late takes nothing back from a later one.
    let mut clock = settling();
    clock.advance(0);
    clock.disturb(400 * MS);
    clock.disturb(390 * MS);
    assert!(clock.advance(899 * MS).active);
    assert!(!clock.advance(900 * MS).active);

    // One in the very frame time goes back in counts from that frame.
    let mut clock = settling();
    clock.advance(10_000 * MS);
    clock.disturb(1_000 * MS);
    assert!(clock.advance(1_000 * MS).active);
    assert!(clock.advance(1_499 * MS).active);
    assert!(!clock.advance(1_500 * MS).active);
    // And at rest, time going back wakes nothing.
    assert!(!clock.advance(10 * MS).active);
}
