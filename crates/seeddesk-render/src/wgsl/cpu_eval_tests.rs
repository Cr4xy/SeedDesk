//! The Tier 0 evaluator against scalar Rust, for every construct of the theme WGSL profile,
//! against the GPU tiers' view of the shipped materials, and against hostile shaders.

use super::cpu_eval::{CpuShader, ThemeWgslProfile, LANES};
use super::{validate_and_compile_with_policy, ShaderPolicy};
use crate::pass3d::cpu::{run_material_pass_cpu, MaterialKernel};
use crate::pass3d::pingpong::VerifiedMaterialShader;
use crate::pass3d::{InputImage, MaterialPassUniforms, PingPongFormat, MATERIAL_PASS_PRELUDE_WGSL};

/// A width no multiple of the span, so the last one of a row is cut short.
const WIDTH: u32 = LANES as u32 * 2 + 5;
const HEIGHT: u32 = 7;

fn material(fragment: &str) -> String {
    format!("{MATERIAL_PASS_PRELUDE_WGSL}{fragment}")
}

#[track_caller]
fn lowered_under(source: &str, policy: &ShaderPolicy) -> CpuShader {
    let compiled = validate_and_compile_with_policy(source, policy)
        .unwrap_or_else(|error| panic!("{error:#}"));
    let module = naga::front::wgsl::parse_str(&compiled.normalized_wgsl).unwrap();
    CpuShader::from_material(&module, "vs_main", "fs_main")
        .unwrap_or_else(|error| panic!("{error:#}"))
}

#[track_caller]
fn lowered(fragment: &str) -> CpuShader {
    lowered_under(&material(fragment), &ShaderPolicy::theme_material())
}

fn uniforms_for(size: [u32; 2]) -> MaterialPassUniforms {
    MaterialPassUniforms {
        target_size: [size[0] as f32, size[1] as f32, 1.0, 1.0],
        rect: [0.0, 0.0, size[0] as f32, size[1] as f32],
        ..MaterialPassUniforms::default()
    }
}

fn shade(
    shader: &CpuShader,
    size: [u32; 2],
    uniforms: &MaterialPassUniforms,
    inputs: [Option<InputImage<'_>>; 2],
) -> Vec<[f32; 4]> {
    let format = PingPongFormat::Rgba32f;
    let mut target = vec![0u8; (size[0] * size[1]) as usize * format.bytes_per_pixel()];
    run_material_pass_cpu(
        &mut target,
        format,
        size,
        uniforms,
        inputs,
        MaterialKernel::Shader(shader),
    );
    target
        .chunks_exact(format.bytes_per_pixel())
        .map(|texel| format.decode(texel))
        .collect()
}

fn floats(texels: &[[f32; 4]]) -> Vec<u8> {
    texels
        .iter()
        .flatten()
        .flat_map(|v| v.to_ne_bytes())
        .collect()
}

fn data(width: u32, height: u32, bytes: &[u8]) -> InputImage<'_> {
    InputImage {
        width,
        height,
        format: PingPongFormat::Rgba32f,
        rgba: bytes,
    }
}

fn pixels(size: [u32; 2]) -> impl Iterator<Item = (u32, u32)> {
    (0..size[1]).flat_map(move |y| (0..size[0]).map(move |x| (x, y)))
}

/// Runs `fragment` over a small target and holds every pixel against `expected`, given the
/// pixel's column and row.
#[track_caller]
fn assert_shades(fragment: &str, expected: impl Fn(i32, i32) -> [f32; 4]) {
    let size = [WIDTH, HEIGHT];
    let shaded = shade(&lowered(fragment), size, &uniforms_for(size), [None, None]);
    for ((x, y), got) in pixels(size).zip(shaded) {
        let want = expected(x as i32, y as i32);
        for c in 0..4 {
            let allowed = 1e-5 * want[c].abs().max(1.0);
            assert!(
                (got[c] - want[c]).abs() <= allowed,
                "pixel ({x}, {y}): {got:?}, not {want:?}"
            );
        }
    }
}

#[test]
fn every_scalar_float_function_agrees_with_rust() {
    // Across the functions' domains: small and large, both signs, either side of a half.
    let mut values: Vec<f32> = (0..=64).map(|i| (i as f32 - 32.0) * 0.25).collect();
    values.extend([
        1e-6, -1e-6, 0.1, 0.9999, 12.3456, -77.7, 1234.5, -98765.4, 543_210.0,
    ]);
    values.extend([3.0e6, -8.0e6, 1.0e9, 1e-30, 80.0, -80.0]);
    // Each in WGSL and in Rust, with the relative error allowed past one last place.
    type Reference = fn(f64) -> f64;
    let functions: &[(&str, Reference)] = &[
        ("abs(x)", f64::abs),
        ("-x", |x| -x),
        ("sign(x)", |x| if x == 0.0 { 0.0 } else { x.signum() }),
        ("floor(x)", f64::floor),
        ("ceil(x)", f64::ceil),
        ("round(x)", f64::round_ties_even),
        ("trunc(x)", f64::trunc),
        ("fract(x)", |x| x - x.floor()),
        ("saturate(x)", |x| x.clamp(0.0, 1.0)),
        ("sin(x)", f64::sin),
        ("cos(x)", f64::cos),
        ("tan(x)", f64::tan),
        ("sqrt(abs(x))", |x| x.abs().sqrt()),
        ("inverseSqrt(abs(x) + 1.0)", |x| {
            1.0 / f64::from((x.abs() + 1.0) as f32).sqrt()
        }),
        ("exp(x)", f64::exp),
        ("exp2(x)", f64::exp2),
        ("log(abs(x) + 1e-20)", |x| {
            f64::from((x.abs() + 1e-20) as f32).ln()
        }),
        ("log2(abs(x) + 1e-20)", |x| {
            f64::from((x.abs() + 1e-20) as f32).log2()
        }),
        ("pow(abs(x), 2.4)", |x| x.abs().powf(f64::from(2.4f32))),
        ("pow(abs(x), 0.0)", |_| 1.0),
        ("asin(clamp(x, -1.0, 1.0))", |x| x.clamp(-1.0, 1.0).asin()),
        ("acos(clamp(x, -1.0, 1.0))", |x| x.clamp(-1.0, 1.0).acos()),
        ("atan(x)", f64::atan),
        ("atan2(x, 2.0)", |x| x.atan2(2.0)),
        ("atan2(2.0, x)", |x| 2.0f64.atan2(x)),
        ("sinh(clamp(x, -8.0, 8.0))", |x| x.clamp(-8.0, 8.0).sinh()),
        ("cosh(clamp(x, -8.0, 8.0))", |x| x.clamp(-8.0, 8.0).cosh()),
        ("tanh(x)", f64::tanh),
        ("asinh(x)", f64::asinh),
        ("radians(x)", f64::to_radians),
        ("degrees(x)", f64::to_degrees),
        ("min(x, 0.5)", |x| x.min(0.5)),
        ("max(x, 0.5)", |x| x.max(0.5)),
        ("clamp(x, -2.0, 3.0)", |x| x.clamp(-2.0, 3.0)),
        ("step(0.5, x)", |x| if x >= 0.5 { 1.0 } else { 0.0 }),
        ("smoothstep(-2.0, 3.0, x)", |x| {
            let t = ((x + 2.0) / 5.0).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }),
        ("mix(1.0, 3.0, x)", |x| 1.0 + 2.0 * x),
        ("fma(x, 2.0, 0.25)", |x| x * 2.0 + 0.25),
        ("x % 1.5", |x| x - 1.5 * (x / 1.5).trunc()),
        ("length(vec3<f32>(x, 2.0, 3.0))", |x| (x * x + 13.0).sqrt()),
        (
            "select(1.0, 2.0, x > 0.0)",
            |x| if x > 0.0 { 2.0 } else { 1.0 },
        ),
        ("f32(i32(x)) + f32(u32(x))", |x| {
            let (signed, unsigned) = (x as f32 as i32, x as f32 as u32);
            f64::from(signed as f32) + f64::from(unsigned as f32)
        }),
    ];
    let texels: Vec<[f32; 4]> = values.iter().map(|v| [*v, 0.0, 0.0, 0.0]).collect();
    let bytes = floats(&texels);
    let size = [values.len() as u32, 1];
    for (wgsl, reference) in functions {
        let shader = lowered(&format!(
            "@fragment
            fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
                let x = load_input0(v.position.xy).x;
                return vec4<f32>({wgsl}, 0.0, 0.0, 1.0);
            }}"
        ));
        let mut uniforms = uniforms_for(size);
        uniforms.input0_size = [size[0] as f32, 1.0, 1.0, 1.0];
        let input = data(size[0], 1, &bytes);
        let shaded = shade(&shader, size, &uniforms, [Some(input), None]);
        for (&x, got) in values.iter().zip(shaded) {
            let want = reference(f64::from(x)) as f32;
            // An infinity is stored as the largest float.
            let want = want.clamp(-f32::MAX, f32::MAX);
            let allowed = 4e-7f32 * want.abs() + 2e-7;
            // Where two nearly equal floats are subtracted, the inputs' own last place counts.
            let allowed = match *wgsl {
                "x % 1.5" | "smoothstep(-2.0, 3.0, x)" => allowed + x.abs() * 2e-7,
                _ => allowed,
            };
            assert!(
                (got[0] - want).abs() <= allowed,
                "{wgsl} of {x}: {} rather than {want}",
                got[0]
            );
        }
    }
}

#[test]
fn integer_arithmetic_wraps_and_divides_as_wgsl_defines() {
    assert_shades(
        "@fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let x = i32(v.position.x) - 18;
            let y = i32(v.position.y) - 3;
            let u = u32(v.position.x);
            let wrapped = (x * 1000003) ^ (y << 3u);
            let bits = (wrapped >> 5u) & 1023;
            let unsigned = (u * 4000000007u) >> 20u;
            return vec4<f32>(
                f32(x / y) + f32(x % y) * 100.0,
                f32(bits | 1),
                f32(unsigned) + f32(u / (u % 4u)) + f32(u % (u % 4u)),
                f32(min(x, y) + max(x, -y) * 10 + abs(x) + sign(y) + clamp(x, -2, 2))
                    + f32(~u % 7u) + f32(max(u, 3u) - min(u, 3u)),
            );
        }",
        |x, y| {
            let (u, x, y) = (x as u32, x - 18, y - 3);
            let (quotient, rest) = if y == 0 { (x, 0) } else { (x / y, x % y) };
            let bits = ((x.wrapping_mul(1_000_003) ^ (y << 3)) >> 5) & 1023;
            let (by, unsigned) = (u % 4, u.wrapping_mul(4_000_000_007) >> 20);
            let udiv = u.checked_div(by).unwrap_or(u);
            let urem = u.checked_rem(by).unwrap_or(0);
            [
                quotient as f32 + rest as f32 * 100.0,
                (bits | 1) as f32,
                unsigned as f32 + udiv as f32 + urem as f32,
                (x.min(y) + x.max(-y) * 10 + x.abs() + y.signum() + x.clamp(-2, 2)) as f32
                    + (!u % 7) as f32
                    + (u.max(3) - u.min(3)) as f32,
            ]
        },
    );
}

#[test]
fn vectors_matrices_and_geometry_agree_with_rust() {
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    assert_shades(
        "@fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let a = vec3<f32>(v.position.xy, 2.0);
            let n = normalize(vec3<f32>(1.0, 2.0, v.position.y));
            let r = reflect(a, n);
            let f = faceForward(n, a, n);
            let crossed = cross(a, n);
            let through = refract(normalize(a), -n, 0.75);
            return vec4<f32>(dot(r, vec3<f32>(1.0, 10.0, 100.0)),
                dot(crossed, vec3<f32>(1.0, 2.0, 3.0)) + distance(a, n),
                dot(f, vec3<f32>(1.0)), dot(through, vec3<f32>(1.0, 2.0, 3.0)));
        }",
        |x, y| {
            let a = [x as f32 + 0.5, y as f32 + 0.5, 2.0];
            let unit = |v: [f32; 3]| v.map(|c| c / dot(v, v).sqrt());
            let n = unit([1.0, 2.0, a[1]]);
            let r: [f32; 3] = std::array::from_fn(|i| a[i] - 2.0 * dot(n, a) * n[i]);
            let crossed = [
                a[1] * n[2] - a[2] * n[1],
                a[2] * n[0] - a[0] * n[2],
                a[0] * n[1] - a[1] * n[0],
            ];
            let between: [f32; 3] = std::array::from_fn(|i| a[i] - n[i]);
            let facing = if dot(a, n) < 0.0 { 1.0 } else { -1.0 };
            let (i, back) = (unit(a), n.map(|c| -c));
            let along = dot(back, i);
            let k = 1.0 - 0.5625 * (1.0 - along * along);
            let through: [f32; 3] =
                std::array::from_fn(|c| 0.75 * i[c] - (0.75 * along + k.sqrt()) * back[c]);
            [
                dot(r, [1.0, 10.0, 100.0]),
                dot(crossed, [1.0, 2.0, 3.0]) + dot(between, between).sqrt(),
                facing * (n[0] + n[1] + n[2]),
                if k < 0.0 {
                    0.0
                } else {
                    dot(through, [1.0, 2.0, 3.0])
                },
            ]
        },
    );
    assert_shades(
        "@fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let p = v.position.xy;
            let m = mat2x3<f32>(vec3<f32>(p.x, 1.0, 2.0), vec3<f32>(3.0, p.y, 4.0));
            let sides = transpose(m) * m;
            let cube = mat3x3<f32>(vec3<f32>(p.x, 1.0, 2.0), vec3<f32>(3.0, 4.0, p.y),
                vec3<f32>(5.0, 6.0, 7.0));
            let row = vec3<f32>(1.0, 2.0, 3.0) * m;
            return vec4<f32>(dot(m * vec2<f32>(1.0, 2.0), vec3<f32>(1.0, 10.0, 100.0)),
                sides[0][0] + sides[1][0] * 2.0 + determinant(sides) * 0.001,
                determinant(cube) * 0.01, row.x + row.y * 2.0 + (m * 2.0)[1].y);
        }",
        |x, y| {
            let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
            let (a, b) = ([x, 1.0, 2.0], [3.0, y, 4.0]);
            let (aa, ab, bb) = (dot(a, a), dot(a, b), dot(b, b));
            let cube =
                x * (4.0 * 7.0 - y * 6.0) - (3.0 * 7.0 - y * 5.0) + 2.0 * (3.0 * 6.0 - 4.0 * 5.0);
            [
                (a[0] + 2.0 * b[0]) + (a[1] + 2.0 * b[1]) * 10.0 + (a[2] + 2.0 * b[2]) * 100.0,
                aa + ab * 2.0 + (aa * bb - ab * ab) * 0.001,
                cube * 0.01,
                dot([1.0, 2.0, 3.0], a) + dot([1.0, 2.0, 3.0], b) * 2.0 + y * 2.0,
            ]
        },
    );
}

#[test]
fn lanes_that_branch_apart_each_run_their_own_path() {
    // Loops with `continue`, `break` and a return out of the middle, in a helper called from
    // within a branch, all ending at different iterations for neighbouring pixels.
    assert_shades(
        "fn search(limit: i32, odd: bool) -> f32 {
            var total = 0.0;
            for (var i: i32 = 0; i < 14; i += 1) {
                if (i % 2 == 1) != odd { continue; }
                if i > limit { break; }
                for (var j: i32 = 0; j < 4; j += 1) {
                    if j * i > 30 { return -total; }
                    if j == 3 && odd { break; }
                    total += f32(i * j);
                }
                total += 0.5;
            }
            return total;
        }
        @fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let x = i32(v.position.x);
            let y = i32(v.position.y);
            var out = vec4<f32>(1.0);
            if x > 4 {
                out.x = search(x - y, y % 2 == 0);
                if y == 3 { return out; }
                out.y = f32(x);
            } else {
                out.y = f32(y);
            }
            switch x % 6 {
                case 0: { out.z = 10.0; }
                case 1, 4: {
                    if y > 2 { break; }
                    out.z = 20.0 + f32(y);
                }
                case 2, default: { out.z = f32(x); }
                case 3: { out.w = 7.0; return out; }
            }
            var n = x;
            var k = 0;
            loop {
                if n < 5 { break; }
                n = n - 5;
                continuing { out.w += 2.0; k += 1; break if k >= 4; }
            }
            return out;
        }",
        |x, y| {
            let search = |limit: i32, odd: bool| {
                let mut total = 0.0;
                for i in 0..14 {
                    if (i % 2 == 1) != odd {
                        continue;
                    }
                    if i > limit {
                        break;
                    }
                    for j in 0..4 {
                        if j * i > 30 {
                            return -total;
                        }
                        if j == 3 && odd {
                            break;
                        }
                        total += (i * j) as f32;
                    }
                    total += 0.5;
                }
                total
            };
            let mut out = [1.0f32; 4];
            if x > 4 {
                out[0] = search(x - y, y % 2 == 0);
                if y == 3 {
                    return out;
                }
                out[1] = x as f32;
            } else {
                out[1] = y as f32;
            }
            match x % 6 {
                0 => out[2] = 10.0,
                1 | 4 if y > 2 => {}
                1 | 4 => out[2] = 20.0 + y as f32,
                3 => {
                    out[3] = 7.0;
                    return out;
                }
                _ => out[2] = x as f32,
            }
            out[3] += 2.0 * (x / 5).min(4) as f32;
            out
        },
    );
}

#[test]
fn arrays_structs_pointers_and_private_variables_hold_each_lanes_own_values() {
    assert_shades(
        "struct Cell { weight: f32, at: vec2<f32>, tags: array<i32, 3> }
        const TABLE = array<f32, 5>(2.0, 3.0, 5.0, 7.0, 11.0);
        var<private> calls: i32;
        var<private> trail: array<f32, 4> = array<f32, 4>(1.0, 2.0, 3.0, 4.0);
        fn bump(slot: ptr<function, f32>, by: f32) {
            calls += 1;
            *slot = *slot + by;
        }
        fn swap_into(cells: ptr<function, array<Cell, 2>>, which: i32) {
            let first = (*cells)[0];
            (*cells)[which].weight = first.weight + 100.0;
            (*cells)[which].tags[which] = 9;
        }
        @fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let x = i32(v.position.x);
            let y = i32(v.position.y);
            var cells = array<Cell, 2>();
            cells[x % 2].weight = f32(x);
            cells[y % 2].at[x % 2] = 3.0;
            cells[1].tags = array<i32, 3>(x, y, 5);
            if x > 6 { swap_into(&cells, 1); }
            var sum = 0.0;
            if y > 1 { bump(&sum, 2.0); }
            if x > 3 { bump(&sum, 5.0); }
            trail[calls] += 10.0;
            let cell = cells[1];
            return vec4<f32>(cells[0].weight + cell.weight * 1000.0, sum + f32(calls) * 100.0,
                TABLE[(x + y) % 5] + trail[0] + trail[1] * 100.0 + trail[2] * 10000.0,
                f32(cell.tags[0] + cell.tags[1] * 100 + cell.tags[2] * 10000) + cells[0].at.x
                    + cells[1].at.y * 0.125);
        }",
        |x, y| {
            let mut weight = [0.0f32; 2];
            weight[(x % 2) as usize] = x as f32;
            let mut at = [[0.0f32; 2]; 2];
            at[(y % 2) as usize][(x % 2) as usize] = 3.0;
            let mut tags = [x, y, 5];
            if x > 6 {
                weight[1] = weight[0] + 100.0;
                tags[1] = 9;
            }
            let (above, right) = (y > 1, x > 3);
            let calls = i32::from(above) + i32::from(right);
            let sum = if above { 2.0 } else { 0.0 } + if right { 5.0 } else { 0.0 };
            let mut trail = [1.0f32, 2.0, 3.0, 4.0];
            trail[calls as usize] += 10.0;
            [
                weight[0] + weight[1] * 1000.0,
                sum + calls as f32 * 100.0,
                [2.0, 3.0, 5.0, 7.0, 11.0][((x + y) % 5) as usize]
                    + trail[0]
                    + trail[1] * 100.0
                    + trail[2] * 10000.0,
                (tags[0] + tags[1] * 100 + tags[2] * 10000) as f32 + at[0][0] + at[1][1] * 0.125,
            ]
        },
    );
}

#[test]
fn a_discarded_pixel_stays_as_the_pass_cleared_it() {
    assert_shades(
        "fn cut(x: i32) -> f32 {
            if x % 3 == 0 { discard; }
            return f32(x);
        }
        @fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            return vec4<f32>(cut(i32(v.position.x)), 1.0, 1.0, 1.0);
        }",
        |x, _| {
            if x % 3 == 0 {
                [0.0; 4]
            } else {
                [x as f32, 1.0, 1.0, 1.0]
            }
        },
    );
}

#[test]
fn a_pass_reads_every_uniform_and_both_inputs_in_each_format() {
    let shader = lowered(
        "@fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let i = i32(v.position.x) % 4;
            let last = textureLoad(input1, vec2<i32>(1000, -1000), 0);
            let size = vec2<f32>(textureDimensions(input1));
            return vec4<f32>(mp.params[i][3 - i] + mp.target_size.x + mp.rect.y + mp.time.x,
                mp.pointer.y + mp.input0_size.x + mp.input1_size.w + v.uv.x,
                load_input0(v.position.xy).y + load_input0(v.position.xy - vec2<f32>(50.0)).x,
                last.z + size.x * 100.0 + size.y * 1000.0);
        }",
    );
    let size = [WIDTH, HEIGHT];
    let mut uniforms = uniforms_for(size);
    uniforms.set_params(std::array::from_fn(|i| i as f32 * 0.5));
    uniforms.rect = [2.0, 1.0, 31.0, 6.5];
    uniforms.time[0] = 0.25;
    uniforms.pointer[1] = 40.0;
    uniforms.input0_size = [8.0, 3.0, 1.0, 4.0];
    uniforms.input1_size = [3.0, 2.0, 1.0, 1.0];
    let texel = |x: i32, y: i32| {
        let (x, y) = (x.clamp(0, 7) as f32, y.clamp(0, 2) as f32);
        // Exact in all three formats but for the 8 bits' rounding.
        [x / 8.0, y / 4.0, 0.5, 1.0]
    };
    let second: Vec<[f32; 4]> = (0..6).map(|i| [0.0, 0.0, -1.5e6 - i as f32, 0.0]).collect();
    let second = floats(&second);
    for (format, rounding) in [
        (PingPongFormat::Rgba8, 1.0 / 255.0),
        (PingPongFormat::Rgba16f, 0.0),
        (PingPongFormat::Rgba32f, 0.0),
    ] {
        let mut first = vec![0u8; 24 * format.bytes_per_pixel()];
        for ((x, y), out) in pixels([8, 3]).zip(first.chunks_exact_mut(format.bytes_per_pixel())) {
            format.encode(texel(x as i32, y as i32), out);
        }
        let first = InputImage {
            width: 8,
            height: 3,
            format,
            rgba: &first,
        };
        let inputs = [Some(first), Some(data(3, 2, &second))];
        let shaded = shade(&shader, size, &uniforms, inputs);
        for ((x, y), got) in pixels(size).zip(shaded) {
            if !(2..31).contains(&x) || !(1..6).contains(&y) {
                assert_eq!(got, [0.0; 4], "outside the pass at ({x}, {y})");
                continue;
            }
            let i = (x % 4) as usize;
            let near = texel(x as i32, y as i32)[1] + texel(-1, -1)[0];
            let want = [
                (i * 4 + 3 - i) as f32 * 0.5 + WIDTH as f32 + 1.0 + 0.25,
                40.0 + 8.0 + 1.0 + (x as f32 + 0.5 - 2.0) / 29.0,
                near,
                -1.5e6 - 2.0 + 300.0 + 2000.0,
            ];
            for c in 0..4 {
                let allowed = if c == 2 { rounding + 1e-6 } else { 1e-4 };
                assert!(
                    (got[c] - want[c]).abs() <= allowed,
                    "{format:?} at ({x}, {y}): {got:?}, not {want:?}"
                );
            }
        }
    }
}

#[test]
fn an_unbound_input_reads_as_it_does_on_the_gpu() {
    let size = [WIDTH, HEIGHT];
    // The prelude's loaders give transparent black; the binding itself holds one white texel.
    let shader = lowered(
        "@fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let raw = textureLoad(input1, vec2<i32>(v.position.xy), 0);
            return vec4<f32>(load_input0(v.position.xy).a, raw.r,
                f32(textureDimensions(input0).x), 1.0);
        }",
    );
    for pixel in shade(&shader, size, &uniforms_for(size), [None, None]) {
        assert_eq!(pixel, [0.0, 1.0, 1.0, 1.0]);
    }
}

#[test]
fn nothing_a_shader_computes_makes_the_evaluator_fail_or_store_a_broken_number() {
    let shader = lowered(
        "@fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let x = v.position.x;
            let zero = mp.params[0].x;
            let nan = (zero / zero) * x;
            let inf = x / zero;
            var held = array<f32, 3>(1.0, 2.0, 3.0);
            held[i32(inf)] = nan;
            held[i32(-inf)] = log(-x);
            held[u32(nan) + 4000000000u] = sqrt(-x);
            let lowest = -2147483647 - 1;
            let whole = (lowest / (i32(zero) - 1)) + (7 % i32(zero)) + (1 << u32(x * 9.0));
            let far = textureLoad(input0, vec2<i32>(i32(inf), i32(nan)), 0);
            let deep = mp.params[u32(inf)][i32(-inf)];
            return vec4<f32>(nan + held[i32(x)], inf, f32(whole) + deep + far.x, pow(-x, 0.5));
        }",
    );
    let size = [WIDTH, HEIGHT];
    let empty = InputImage::rgba8(0, 0, &[]);
    // An input shorter than its size says reads as if it held nothing.
    let short = InputImage::rgba8(64, 64, &[255; 16]);
    for input in [None, Some(empty), Some(short)] {
        for pixel in shade(&shader, size, &uniforms_for(size), [input, input]) {
            assert!(pixel.iter().all(|c| c.is_finite()), "{pixel:?}");
            assert_eq!(
                [pixel[0], pixel[1], pixel[3]],
                [0.0, f32::MAX, 0.0],
                "{pixel:?}"
            );
        }
    }
    for rect in [
        [f32::NAN; 4],
        [f32::NEG_INFINITY, 0.0, f32::INFINITY, 4.0],
        [5.0, 5.0, 2.0, 2.0],
        [1e9, 1e9, 2e9, 2e9],
    ] {
        let uniforms = MaterialPassUniforms {
            rect,
            ..uniforms_for(size)
        };
        let drawn = shade(&shader, size, &uniforms, [None, None]);
        assert!(drawn.iter().flatten().all(|c| c.is_finite()), "{rect:?}");
    }
}

/// A loop only a trusted shader may have, over a bound the frame decides.
const UNPROVEN_LOOP: &str = "
    @fragment
    fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
        var x = 0.0;
        loop {
            x = x + 1.0;
            if x > mp.params[0].x { break; }
        }
        return vec4<f32>(x, 0.5, 0.5, 1.0);
    }
";

#[test]
fn a_loop_that_does_not_end_is_cut_off_and_leaves_its_pass_transparent() {
    let shader = lowered_under(&material(UNPROVEN_LOOP), &ShaderPolicy::built_in());
    let size = [WIDTH, 4096];
    let mut uniforms = uniforms_for(size);
    uniforms.params[0][0] = 9.0;
    let drawn = shade(&shader, [WIDTH, 4], &uniforms, [None, None]);
    assert!(drawn.iter().all(|pixel| *pixel == [10.0, 0.5, 0.5, 1.0]));

    // Counting by 1 in an `f32` never passes 2^24, so this one would run for good. One span
    // finds that out, and no other is tried.
    uniforms.params[0][0] = 1e30;
    let drawn = shade(&shader, size, &uniforms, [None, None]);
    assert!(drawn.iter().all(|pixel| *pixel == [0.0; 4]));
}

#[test]
fn what_the_cpu_cannot_run_is_refused_for_every_tier_while_validating() {
    for (fragment, reason) in [
        (
            "@fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
                return vec4<f32>(dpdx(v.uv.x));
            }",
            "derivative",
        ),
        (
            "@fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
                return vec4<f32>(frexp(v.uv.x).fract);
            }",
            "Frexp",
        ),
        (
            "@fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
                return unpack4x8unorm(u32(v.uv.x));
            }",
            "Unpack4x8unorm",
        ),
        (
            "@group(1) @binding(2) var smooth_input: sampler;
            @fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
                return textureSampleLevel(input0, smooth_input, v.uv, 0.0);
            }",
            "textureLoad",
        ),
        (
            "@fragment fn fs_main(@location(1) other: vec2<f32>) -> @location(0) vec4<f32> {
                return vec4<f32>(other, 0.0, 1.0);
            }",
            "`uv` at location 0",
        ),
        (
            "@fragment fn fs_main(v: MaterialVertex) -> @location(0) f32 { return v.uv.x; }",
            "vec4<f32>",
        ),
    ] {
        let error =
            validate_and_compile_with_policy(&material(fragment), &ShaderPolicy::theme_material())
                .expect_err(reason);
        let error = format!("{error:#}");
        assert!(
            error.contains("theme WGSL profile") && error.contains(reason),
            "{reason}: {error}"
        );
    }
}

#[test]
fn a_shader_too_long_for_one_fragment_is_refused() {
    // Few expressions, as the cost estimate counts them, but each over a whole array.
    let copies = "grid = other; other = grid;".repeat(6);
    let heavy = format!(
        "@fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
            var grid = array<vec4<f32>, 100>();
            var other = array<vec4<f32>, 100>();
            other[i32(v.position.x)] = v.position;
            for (var i: i32 = 0; i < 40; i += 1) {{ {copies} grid[i] = v.position; }}
            return grid[i32(v.position.y)];
        }}"
    );
    let error =
        validate_and_compile_with_policy(&material(&heavy), &ShaderPolicy::theme_material())
            .unwrap_err();
    let limit = ThemeWgslProfile::MAX_FRAGMENT_WORK.to_string();
    let error = format!("{error:#}");
    assert!(
        error.contains("units of work") && error.contains(&limit),
        "{error}"
    );
}

#[test]
fn registration_refuses_a_vertex_stage_that_draws_elsewhere() {
    let plain = material(
        "@fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            return vec4<f32>(v.uv, 0.0, 1.0);
        }",
    );
    let verify = |source: &str| {
        let compiled = validate_and_compile_with_policy(source, &ShaderPolicy::built_in()).unwrap();
        VerifiedMaterialShader::verify(compiled)
    };
    verify(&plain).expect("the prelude's own vertex stage");
    let refused = |from: &str, to: &str, reason: &str| {
        let changed = plain.replace(from, to);
        assert_ne!(changed, plain);
        let error = format!("{:#}", verify(&changed).expect_err(to));
        assert!(
            error.contains("vertex stage") && error.contains(reason),
            "{to}: {error}"
        );
    };
    refused("out.uv = corner;", "out.uv = corner.yx;", "cover");
    refused("point.x / size.x * 2.0", "point.x / size.x * 1.5", "cover");
    // Each of these leaves the corners in place while what it goes by is 0, or an unbound
    // input's one white texel.
    let after = |more: &str| format!("out.uv = corner;\n    {more}");
    for (moved, reason) in [
        ("out.position.x += mp.time.x;", "uniform block"),
        ("out.position.y += mp.pointer.y * 0.001;", "uniform block"),
        ("out.uv.x += mp.params[2].w;", "uniform block"),
        ("out.uv.x += mp.input0_size.x;", "uniform block"),
        ("out.position.x *= mp.target_size.w;", "uniform block"),
        (
            "out.position.x += mp.params[index % 4u].x;",
            "uniform block",
        ),
        (
            "out.position.x += textureLoad(input0, vec2<i32>(0), 0).x - 1.0;",
            "input texture",
        ),
        (
            "out.position.x += f32(textureDimensions(input1).x) - 1.0;",
            "input texture",
        ),
        // On the rectangle once divided by `w`, but behind the eye, out of depth, or uneven.
        ("out.position = -out.position;", "cover"),
        ("out.position.z = 2.0;", "cover"),
        ("out.position.z = -0.5;", "cover"),
        ("out.position.w = 0.0;", "cover"),
        ("out.position *= 1.0 + corner.x;", "cover"),
    ] {
        refused("out.uv = corner;", &after(moved), reason);
    }
    verify(&plain.replace(
        "out.uv = corner;",
        &after("out.position = out.position * 2.0 + vec4<f32>(0.0, 0.0, 0.5, 0.0);"),
    ))
    .expect("evenly scaled and within the depth range");
    // Trusted policies compile what the profile refuses, but no material registers with it.
    let derivative = plain.replace("v.uv, 0.0", "fwidth(v.uv), 0.0");
    let error = format!("{:#}", verify(&derivative).unwrap_err());
    assert!(error.contains("theme WGSL profile"), "{error}");
}

#[test]
fn work_that_does_not_change_along_a_row_or_over_the_pass_is_done_once() {
    let shader = lowered(
        "@fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let pitch = exp(mp.params[0].x) + sin(mp.time.x);
            let line = cos(v.position.y * pitch);
            return vec4<f32>(line * pitch, line, v.uv.x, 1.0);
        }",
    );
    let [per_pass, per_row, per_span] = shader.instruction_counts();
    assert!(per_pass >= 3, "{per_pass}");
    assert!((1..=4).contains(&per_row), "{per_row}");
    assert_eq!(per_span, 0, "`uv.x` is an input as it is");
}

#[test]
fn a_value_that_doubles_with_every_line_is_refused_before_it_is_written_out() {
    let refuse = |source: &str, what: &str| {
        let error = validate_and_compile_with_policy(source, &ShaderPolicy::theme_material())
            .expect_err(what);
        let error = format!("{error:#}");
        assert!(error.contains("scalars"), "{what}: {error}");
        // A caller that skipped the policy is refused as well.
        let module = naga::front::wgsl::parse_str(source).unwrap();
        let error = CpuShader::from_material(&module, "vs_main", "fs_main").expect_err(what);
        assert!(
            format!("{error:#}").contains("scalars"),
            "{what}: {error:#}"
        );
    };
    let chain = |first: &str, next: &dyn Fn(usize) -> String, count: usize| {
        (1..=count).fold(first.to_owned(), |all, at| all + &next(at))
    };
    let shader = |before: &str, body: &str| {
        material(&format!(
            "{before}
            @fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
                {body}
                return vec4<f32>(v.uv, 0.0, 1.0);
            }}"
        ))
    };
    let doubling = |at: usize| format!("let a{at} = array(a{0}, a{0});\n", at - 1);
    refuse(
        &shader("", &chain("let a0 = v.uv.x;\n", &doubling, 28)),
        "arrays of arrays",
    );
    // Past what 16 bits count, where a length cut short would pass for a small one.
    refuse(
        &shader("", &chain("let a0 = v.uv.x;\n", &doubling, 16)),
        "65,536 scalars",
    );
    // Sixteen deep and no more, as naga's own parser and validator take twice as long with every
    // struct around another.
    let pairs = |at: usize| format!("struct S{at} {{ a: S{0}, b: S{0} }}\n", at - 1);
    let made = |at: usize| format!("let s{at} = S{at}(s{0}, s{0});\n", at - 1);
    refuse(
        &shader(
            &chain("struct S0 { a: f32 }\n", &pairs, 16),
            &chain("let s0 = S0(v.uv.x);\n", &made, 16),
        ),
        "structs of structs",
    );
    let constants = |at: usize| format!("const C{at} = array(C{0}, C{0});\n", at - 1);
    refuse(
        &shader(
            &chain("const C0 = 1.0f;\n", &constants, 20),
            "let picked = C20[i32(v.position.x)];",
        ),
        "constant arrays",
    );
    let wrapping = |at: usize| format!("let a{at} = array(a{0});\n", at - 1);
    refuse(
        &shader("", &chain("let a0 = v.uv.x;\n", &wrapping, 200)),
        "one scalar 200 arrays deep",
    );

    // The largest value there may be still works.
    let shader = lowered(
        "struct B { p: array<vec4<f32>, 4> }
        struct C { p: array<B, 4> }
        struct D { p: array<C, 4> }
        struct E { p: array<D, 4> }
        struct F { p: array<E, 4> }
        @fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let a = vec4<f32>(v.position.xy, 2.0, 3.0);
            let b = B(array(a, a * 2.0, a * 3.0, a * 4.0));
            let c = C(array(b, b, b, b));
            let d = D(array(c, c, c, c));
            let e = E(array(d, d, d, d));
            let f = F(array(e, e, e, e));
            return f.p[1].p[2].p[3].p[0].p[i32(v.position.x) % 4];
        }",
    );
    let size = [WIDTH, HEIGHT];
    let shaded = shade(&shader, size, &uniforms_for(size), [None, None]);
    for ((x, y), got) in pixels(size).zip(shaded) {
        let by = (x % 4 + 1) as f32;
        let want = [x as f32 + 0.5, y as f32 + 0.5, 2.0, 3.0].map(|v| v * by);
        assert_eq!(got, want, "({x}, {y})");
    }
}

#[test]
fn calls_that_compute_nothing_are_still_counted() {
    let mut source = "fn f0() {}\n".to_owned();
    for at in 1..=28 {
        source += &format!("fn f{at}() {{ f{0}(); f{0}(); }}\n", at - 1);
    }
    source += "@fragment fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
        f28();
        return vec4<f32>(1.0);
    }";
    let module = naga::front::wgsl::parse_str(&material(&source)).unwrap();
    let error = CpuShader::from_material(&module, "vs_main", "fs_main").unwrap_err();
    assert!(format!("{error:#}").contains("calls"), "{error:#}");
}

#[test]
fn a_loop_whose_end_is_not_proven_is_outside_the_profile() {
    let policy = ShaderPolicy {
        require_bounded_loops: false,
        ..ShaderPolicy::theme_material()
    };
    let error = validate_and_compile_with_policy(&material(UNPROVEN_LOOP), &policy).unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("nothing proves that its loops end"),
        "{error}"
    );
}

#[test]
fn lanes_discarded_while_a_loop_goes_on_leave_it() {
    // Only `discard` ends the loop of the first five columns, whose own bound is out of reach.
    let endless = "
        @fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let limit = select(4.0, 1e30, v.position.x < 5.0);
            var n = 0.0;
            loop {
                n += 1.0;
                if n > limit { break; }
                continuing {
                    if v.position.x < 5.0 && n > 3.0 { discard; }
                }
            }
            return vec4<f32>(n, 0.0, 0.0, 1.0);
        }";
    // The same counted by constants, and so written out trip by trip.
    let counted = "
        @fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            var n = 0.0;
            var i = 0;
            loop {
                n += 1.0;
                continuing {
                    if v.position.x < 5.0 && i > 2 { discard; }
                    i += 1;
                    break if i >= 5;
                }
            }
            return vec4<f32>(n, 0.0, 0.0, 1.0);
        }";
    let size = [WIDTH, HEIGHT];
    for source in [endless, counted] {
        let shader = lowered_under(&material(source), &ShaderPolicy::built_in());
        let shaded = shade(&shader, size, &uniforms_for(size), [None, None]);
        for ((x, y), got) in pixels(size).zip(shaded) {
            let want = if x < 5 {
                [0.0; 4]
            } else {
                [5.0, 0.0, 0.0, 1.0]
            };
            assert_eq!(got, want, "({x}, {y})");
        }
    }
}
