//! Tier 0 2.5D/3D rasterizer and CPU material passes, matching GPU clip-space near/far clipping,
//! pixel-center sampling, and `super::shaders::MESH_WGSL` (`fs_mesh`) arithmetic. Clears `z_buffer`
//! per mesh just as GPU tiers clear their depth attachment.

use seeddesk_scene::Vertex3D;

use super::pingpong::{reference_material_fragment, MaterialFragment, MaterialPassUniforms};
use super::{
    linear_to_srgb, srgb_to_linear, InputImage, MaterialCpuHook, MeshUniforms, PingPongFormat,
};
use crate::wgsl::cpu_eval::storable;
use crate::wgsl::{CpuPass, CpuShader};

/// The most pixels one mesh's depth buffer covers: a 4K viewport.
const MAX_DEPTH_BUFFER_PIXELS: usize = 3840 * 2160;

#[derive(Clone, Copy, Debug)]
pub struct MeshRaster<'a> {
    pub vertices: &'a [Vertex3D],
    /// Whole triangles, every index naming a vertex
    /// ([`super::valid_triangles`]).
    pub indices: &'a [u32],
    pub uniforms: &'a MeshUniforms,
    pub albedo: Option<InputImage<'a>>,
    pub normal: Option<InputImage<'a>>,
}

#[derive(Clone, Copy, Debug, Default)]
struct ClipVertex {
    clip: [f32; 4],
    world: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

impl ClipVertex {
    fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        let l = |x: f32, y: f32| x + (y - x) * t;
        Self {
            clip: std::array::from_fn(|i| l(a.clip[i], b.clip[i])),
            world: std::array::from_fn(|i| l(a.world[i], b.world[i])),
            normal: std::array::from_fn(|i| l(a.normal[i], b.normal[i])),
            uv: std::array::from_fn(|i| l(a.uv[i], b.uv[i])),
        }
    }
}

fn mat_vec(m: &[[f32; 4]; 4], v: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|r| m[0][r] * v[0] + m[1][r] * v[1] + m[2][r] * v[2] + m[3][r] * v[3])
}

fn vertex_stage(u: &MeshUniforms, v: &Vertex3D) -> ClipVertex {
    let local = [v.pos[0], v.pos[1], v.pos[2], 1.0];
    let placed = mat_vec(&u.model, local);
    let w = if placed[3].abs() < 1e-6 {
        1e-6
    } else {
        placed[3]
    };
    let n = mat_vec(
        &u.normal_matrix,
        [v.normal[0], v.normal[1], v.normal[2], 0.0],
    );
    ClipVertex {
        clip: mat_vec(&u.mvp, local),
        world: [placed[0] / w, placed[1] / w, placed[2] / w],
        normal: [n[0], n[1], n[2]],
        uv: v.uv,
    }
}

/// Clips a convex clip-space polygon against `dist(v) >= 0`.
fn clip_polygon(input: &[ClipVertex], dist: impl Fn(&ClipVertex) -> f32) -> Vec<ClipVertex> {
    let mut out = Vec::with_capacity(input.len() + 2);
    for i in 0..input.len() {
        let a = &input[i];
        let b = &input[(i + 1) % input.len()];
        let da = dist(a);
        let db = dist(b);
        if da >= 0.0 {
            out.push(*a);
        }
        if (da >= 0.0) != (db >= 0.0) {
            let t = da / (da - db);
            out.push(ClipVertex::lerp(a, b, t));
        }
    }
    out
}

#[derive(Clone, Copy)]
struct ScreenVertex {
    x: f32,
    y: f32,
    z: f32,
    inv_w: f32,
    v: ClipVertex,
}

fn edge(a: (f32, f32), b: (f32, f32), p: (f32, f32)) -> f32 {
    (p.0 - a.0) * (b.1 - a.1) - (p.1 - a.1) * (b.0 - a.0)
}

/// Top-left edge ownership rule for positively oriented triangles, matching GPU rasterization.
fn owns_edge(a: (f32, f32), b: (f32, f32)) -> bool {
    let dy = b.1 - a.1;
    let dx = b.0 - a.0;
    dy < 0.0 || (dy == 0.0 && dx > 0.0)
}

/// Rasterizes `mesh` in `regions` (`[left, top, right, bottom]`, exclusive), calling `emit(x, y,
/// colour)` in draw order for depth-passing fragments. Emits straight encoded sRGB for 8-bit
/// targets or premultiplied linear for linear targets, matching the GPU blender.
pub fn rasterize_mesh3d(
    mesh: &MeshRaster<'_>,
    regions: &[[i32; 4]],
    mut emit: impl FnMut(i32, i32, [f32; 4]),
) {
    let u = mesh.uniforms;
    let viewport = [u.target[0].max(1.0), u.target[1].max(1.0)];
    let Some(bbox) = union_region(regions, viewport) else {
        return;
    };
    let bw = (bbox[2] - bbox[0]) as usize;
    let bh = (bbox[3] - bbox[1]) as usize;
    if bw == 0 || bh == 0 || bw.saturating_mul(bh) > MAX_DEPTH_BUFFER_PIXELS {
        return;
    }
    let mut mask = vec![false; bw * bh];
    for r in regions {
        let x0 = r[0].max(bbox[0]);
        let y0 = r[1].max(bbox[1]);
        let x1 = r[2].min(bbox[2]);
        let y1 = r[3].min(bbox[3]);
        for y in y0..y1 {
            let row = (y - bbox[1]) as usize * bw;
            for x in x0..x1 {
                mask[row + (x - bbox[0]) as usize] = true;
            }
        }
    }
    let mut z_buffer = vec![1.0f32; bw * bh];
    let clip = u.clip;

    let stage: Vec<ClipVertex> = mesh.vertices.iter().map(|v| vertex_stage(u, v)).collect();
    for tri in mesh.indices.as_chunks::<3>().0 {
        let Some(polygon) = tri
            .iter()
            .map(|&i| stage.get(i as usize).copied())
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let polygon = clip_polygon(&polygon, |v| v.clip[3] - 1e-5);
        let polygon = clip_polygon(&polygon, |v| v.clip[2]);
        let polygon = clip_polygon(&polygon, |v| v.clip[3] - v.clip[2]);
        if polygon.len() < 3 {
            continue;
        }
        let screen: Vec<ScreenVertex> = polygon
            .iter()
            .map(|v| {
                let inv_w = 1.0 / v.clip[3];
                ScreenVertex {
                    x: (v.clip[0] * inv_w + 1.0) * 0.5 * viewport[0],
                    y: (1.0 - v.clip[1] * inv_w) * 0.5 * viewport[1],
                    z: v.clip[2] * inv_w,
                    inv_w,
                    v: *v,
                }
            })
            .collect();
        for k in 1..screen.len() - 1 {
            let mut a = screen[0];
            let mut b = screen[k];
            let c = screen[k + 1];
            let mut area = edge((a.x, a.y), (b.x, b.y), (c.x, c.y));
            if !area.is_finite() || area == 0.0 {
                continue;
            }
            if area < 0.0 {
                std::mem::swap(&mut a, &mut b);
                area = -area;
            }
            let (pa, pb, pc) = ((a.x, a.y), (b.x, b.y), (c.x, c.y));
            let min_x = a.x.min(b.x).min(c.x).floor() as i32;
            let max_x = a.x.max(b.x).max(c.x).ceil() as i32;
            let min_y = a.y.min(b.y).min(c.y).floor() as i32;
            let max_y = a.y.max(b.y).max(c.y).ceil() as i32;
            let x0 = min_x.max(bbox[0]);
            let x1 = max_x.min(bbox[2]);
            let y0 = min_y.max(bbox[1]);
            let y1 = max_y.min(bbox[3]);
            let own = [owns_edge(pb, pc), owns_edge(pc, pa), owns_edge(pa, pb)];
            for py in y0..y1 {
                let cy = py as f32 + 0.5;
                for px in x0..x1 {
                    let cx = px as f32 + 0.5;
                    let at = (py - bbox[1]) as usize * bw + (px - bbox[0]) as usize;
                    if !mask[at] {
                        continue;
                    }
                    let p = (cx, cy);
                    let e = [edge(pb, pc, p), edge(pc, pa, p), edge(pa, pb, p)];
                    if !e
                        .iter()
                        .zip(own)
                        .all(|(&e, own)| e > 0.0 || (e == 0.0 && own))
                    {
                        continue;
                    }
                    let b0 = e[0] / area;
                    let b1 = e[1] / area;
                    let b2 = e[2] / area;
                    let depth = b0 * a.z + b1 * b.z + b2 * c.z;
                    if !(0.0..=1.0).contains(&depth) || depth >= z_buffer[at] {
                        continue;
                    }
                    if cx < clip[0] || cy < clip[1] || cx >= clip[2] || cy >= clip[3] {
                        continue;
                    }
                    let q0 = b0 * a.inv_w;
                    let q1 = b1 * b.inv_w;
                    let q2 = b2 * c.inv_w;
                    let q = q0 + q1 + q2;
                    if q.abs() <= f32::MIN_POSITIVE {
                        continue;
                    }
                    let mix3 = |x: [f32; 3], y: [f32; 3], z: [f32; 3]| -> [f32; 3] {
                        std::array::from_fn(|i| (x[i] * q0 + y[i] * q1 + z[i] * q2) / q)
                    };
                    let world = mix3(a.v.world, b.v.world, c.v.world);
                    let normal = mix3(a.v.normal, b.v.normal, c.v.normal);
                    let uv = [
                        (a.v.uv[0] * q0 + b.v.uv[0] * q1 + c.v.uv[0] * q2) / q,
                        (a.v.uv[1] * q0 + b.v.uv[1] * q1 + c.v.uv[1] * q2) / q,
                    ];
                    z_buffer[at] = depth;
                    let color = shade_fragment(u, mesh.albedo, mesh.normal, world, normal, uv);
                    emit(px, py, color);
                }
            }
        }
    }
}

fn union_region(regions: &[[i32; 4]], viewport: [f32; 2]) -> Option<[i32; 4]> {
    let vw = viewport[0] as i32;
    let vh = viewport[1] as i32;
    let mut out: Option<[i32; 4]> = None;
    for r in regions {
        let r = [r[0].max(0), r[1].max(0), r[2].min(vw), r[3].min(vh)];
        if r[2] <= r[0] || r[3] <= r[1] {
            continue;
        }
        out = Some(match out {
            None => r,
            Some(o) => [
                o[0].min(r[0]),
                o[1].min(r[1]),
                o[2].max(r[2]),
                o[3].max(r[3]),
            ],
        });
    }
    out
}

/// Four exact texel fetches mixed bilinearly, edges clamped: the shader's
/// `bilinear_albedo` / `bilinear_normal`.
pub fn bilinear(image: &InputImage<'_>, size: [f32; 2], uv: [f32; 2]) -> [f32; 4] {
    if image.width == 0 || image.height == 0 {
        return [1.0; 4];
    }
    let p = [uv[0] * size[0] - 0.5, uv[1] * size[1] - 0.5];
    let base = [p[0].floor(), p[1].floor()];
    let f = [p[0] - base[0], p[1] - base[1]];
    let (ix, iy) = (base[0] as i32, base[1] as i32);
    let a = image.texel(ix, iy);
    let b = image.texel(ix + 1, iy);
    let c = image.texel(ix, iy + 1);
    let d = image.texel(ix + 1, iy + 1);
    std::array::from_fn(|i| {
        let top = a[i] + (b[i] - a[i]) * f[0];
        let bottom = c[i] + (d[i] - c[i]) * f[0];
        top + (bottom - top) * f[1]
    })
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn safe_normalize(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len = dot(v, v).sqrt();
    if len <= 1e-8 || !len.is_finite() {
        fallback
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

/// The mesh shader's fragment stage (`fs_mesh`) after its clip test.
pub fn shade_fragment(
    u: &MeshUniforms,
    albedo_tex: Option<InputImage<'_>>,
    normal_tex: Option<InputImage<'_>>,
    world: [f32; 3],
    normal_in: [f32; 3],
    uv: [f32; 2],
) -> [f32; 4] {
    const PI: f32 = std::f32::consts::PI;
    const TOWARD_VIEWER: [f32; 3] = [0.0, 0.0, 1.0];
    let mut albedo_enc = u.base_color;
    if u.material[2] > 0.5 {
        if let Some(tex) = albedo_tex {
            let t = bilinear(&tex, [u.texture_sizes[0], u.texture_sizes[1]], uv);
            albedo_enc = std::array::from_fn(|i| albedo_enc[i] * t[i]);
        }
    }
    let albedo = [
        srgb_to_linear(albedo_enc[0]),
        srgb_to_linear(albedo_enc[1]),
        srgb_to_linear(albedo_enc[2]),
    ];
    let eye = [u.eye[0], u.eye[1], u.eye[2]];
    let v = safe_normalize(
        [eye[0] - world[0], eye[1] - world[1], eye[2] - world[2]],
        TOWARD_VIEWER,
    );
    let mut n = safe_normalize(normal_in, TOWARD_VIEWER);
    if dot(n, v) < 0.0 {
        n = [-n[0], -n[1], -n[2]];
    }
    if u.material[3] > 0.5 {
        if let Some(tex) = normal_tex {
            let axis = [u.model[0][0], u.model[0][1], u.model[0][2]];
            let along = dot(n, axis);
            let t = safe_normalize(
                [
                    axis[0] - n[0] * along,
                    axis[1] - n[1] * along,
                    axis[2] - n[2] * along,
                ],
                [1.0, 0.0, 0.0],
            );
            let b = cross(n, t);
            let s = bilinear(&tex, [u.texture_sizes[2], u.texture_sizes[3]], uv);
            let ts = [s[0] * 2.0 - 1.0, s[1] * 2.0 - 1.0, s[2] * 2.0 - 1.0];
            n = safe_normalize(
                std::array::from_fn(|i| t[i] * ts[0] + b[i] * ts[1] + n[i] * ts[2]),
                n,
            );
        }
    }

    let mut color = albedo;
    if u.options[1] > 0.5 {
        let roughness = u.material[0].clamp(0.04, 1.0);
        let metallic = u.material[1];
        let alpha = roughness * roughness;
        let alpha2 = alpha * alpha;
        let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
        let f0: [f32; 3] = std::array::from_fn(|i| 0.04 + (albedo[i] - 0.04) * metallic);
        let n_dot_v = dot(n, v).max(1e-4);
        let up = 0.5 - 0.5 * n[1];
        let ambient: [f32; 3] = std::array::from_fn(|i| {
            let hemi =
                super::AMBIENT_GROUND[i] + (super::AMBIENT_SKY[i] - super::AMBIENT_GROUND[i]) * up;
            albedo[i] * hemi * u.eye[3]
        });
        let mut diffuse = [0.0f32; 3];
        let mut specular = [0.0f32; 3];
        let mut diffuse_energy = 0.0f32;
        let count = (u.options[0].max(0.0) as usize).min(super::MAX_SCENE_LIGHTS);
        for light in &u.lights[..count] {
            let (l, attenuation) = if light.position[3] > 1.5 {
                let to_light = [
                    light.position[0] - world[0],
                    light.position[1] - world[1],
                    light.position[2] - world[2],
                ];
                let dist = dot(to_light, to_light).sqrt();
                let l = safe_normalize(to_light, TOWARD_VIEWER);
                let radius = light.params[0];
                let attenuation = if radius > 0.0 {
                    let x = (1.0 - (dist / radius) * (dist / radius)).clamp(0.0, 1.0);
                    x * x
                } else {
                    1.0
                };
                (l, attenuation)
            } else {
                (
                    safe_normalize(
                        [light.position[0], light.position[1], light.position[2]],
                        TOWARD_VIEWER,
                    ),
                    1.0,
                )
            };
            let n_dot_l = dot(n, l).max(0.0);
            if n_dot_l <= 0.0 || attenuation <= 0.0 {
                continue;
            }
            let scale = light.color[3] * attenuation;
            let radiance = [
                light.color[0] * scale,
                light.color[1] * scale,
                light.color[2] * scale,
            ];
            let h = safe_normalize([l[0] + v[0], l[1] + v[1], l[2] + v[2]], n);
            let n_dot_h = dot(n, h).max(0.0);
            let v_dot_h = dot(v, h).max(0.0);
            let dd = n_dot_h * n_dot_h * (alpha2 - 1.0) + 1.0;
            let d = alpha2 / (PI * dd * dd).max(1e-7);
            let g = (n_dot_v / (n_dot_v * (1.0 - k) + k)) * (n_dot_l / (n_dot_l * (1.0 - k) + k));
            let schlick = (1.0 - v_dot_h).powf(5.0);
            let spec_scale = d * g / (4.0 * n_dot_v * n_dot_l).max(1e-4) * PI;
            for i in 0..3 {
                let fresnel = f0[i] + (1.0 - f0[i]) * schlick;
                let kd = (1.0 - fresnel) * (1.0 - metallic);
                diffuse[i] += kd * albedo[i] * radiance[i] * n_dot_l;
                specular[i] += fresnel * spec_scale * radiance[i] * n_dot_l;
            }
            diffuse_energy += n_dot_l * light.color[3] * attenuation;
        }
        if u.options[2] > 0.5 {
            let shade = 0.85 + 0.15 * diffuse_energy.clamp(0.0, 1.0);
            color = albedo.map(|c| c * shade);
        } else {
            color = std::array::from_fn(|i| ambient[i] + diffuse[i] + specular[i]);
        }
    }
    let alpha = (albedo_enc[3] * u.target[3]).clamp(0.0, 1.0);
    if u.target[2] > 0.5 {
        let c = color.map(|c| c.clamp(0.0, 1.0));
        [c[0] * alpha, c[1] * alpha, c[2] * alpha, alpha]
    } else {
        [
            linear_to_srgb(color[0]),
            linear_to_srgb(color[1]),
            linear_to_srgb(color[2]),
            alpha,
        ]
    }
}

/// What computes a material pass's pixels on the CPU.
#[derive(Clone, Copy)]
pub enum MaterialKernel<'a> {
    /// A hand-written stand-in for the shader.
    Hook(&'a MaterialCpuHook),
    /// The shader's own `fs_main`.
    Shader(&'a CpuShader),
    /// [`reference_material_fragment`].
    Reference,
}

/// Runs a CPU material pass into `target` (`size` pixels in `format`), clearing outside the pass
/// rect to transparent and shading pixel centers as the GPU tiers do. A channel that is no
/// number is stored as 0, and an infinite one as the largest float.
///
/// Returns whether every pixel was drawn: a pass that took more work than one may leaves the rest
/// transparent.
pub fn run_material_pass_cpu(
    target: &mut [u8],
    format: PingPongFormat,
    size: [u32; 2],
    uniforms: &MaterialPassUniforms,
    inputs: [Option<InputImage<'_>>; 2],
    kernel: MaterialKernel<'_>,
) -> bool {
    target.fill(0);
    let rect = uniforms.rect;
    let span = [(rect[2] - rect[0]).max(1e-6), (rect[3] - rect[1]).max(1e-6)];
    // The pixels whose centers the rectangle covers, along one axis.
    let covered = |low: f32, high: f32, len: u32| {
        let first = (low - 0.5).ceil().max(0.0) as u32;
        let end = (high - 0.5).ceil().max(0.0) as u32;
        first..end.min(len)
    };
    let columns = covered(rect[0], rect[2], size[0]);
    let rows = covered(rect[1], rect[3], size[1]);
    if columns.is_empty() || rows.is_empty() {
        return true;
    }
    let bytes = format.bytes_per_pixel();
    let stride = size[0] as usize * bytes;
    let mut pass = match kernel {
        MaterialKernel::Shader(shader) => Some(CpuPass::new(shader, uniforms, inputs)),
        MaterialKernel::Hook(_) | MaterialKernel::Reference => None,
    };
    for y in rows {
        let first = y as usize * stride + columns.start as usize * bytes;
        let row = &mut target[first..first + columns.len() * bytes];
        if let Some(pass) = &mut pass {
            pass.shade_row(columns.clone(), y, |before, count, channels| {
                let out = &mut row[before * bytes..(before + count) * bytes];
                format.encode_run(channels, out);
            });
            continue;
        }
        let cy = y as f32 + 0.5;
        for (x, out) in columns.clone().zip(row.chunks_exact_mut(bytes)) {
            let cx = x as f32 + 0.5;
            let fragment = MaterialFragment {
                position: [cx, cy],
                uv: [(cx - rect[0]) / span[0], (cy - rect[1]) / span[1]],
                uniforms,
                inputs,
            };
            let color = match kernel {
                MaterialKernel::Hook(hook) => hook(&fragment),
                _ => reference_material_fragment(&fragment),
            };
            format.encode(color.map(storable), out);
        }
    }
    let whole = !pass.is_some_and(|pass| pass.gave_up());
    if !whole {
        tracing::warn!("a material pass took too much work on the CPU and was drawn in part");
    }
    whole
}
