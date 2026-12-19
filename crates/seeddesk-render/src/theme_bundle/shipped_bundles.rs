//! Uniforms row 0 must be the average additive colour; the CPU tier uses it instead of WGSL
//! (crate::pass3d::pingpong::reference_material_fragment).

use anyhow::{Context, Result};
use seeddesk_appearance::appearance::theme::{named, WasmTrustContext};

use super::loader::{InMemoryAssetSource, PreparedThemeBundle, ThemeBundleLoader};
use super::vitrail_wasm::{vitrail_wasm_bytes, VITRAIL_WASM_PATH};
use crate::engine::SceneRenderer;
use crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
use crate::wgsl::ShaderCompileWorker;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShippedMaterial {
    pub theme: &'static str,
    pub id: &'static str,
    pub path: &'static str,
    /// The fragment stage, which follows [`MATERIAL_PASS_PRELUDE_WGSL`] in
    /// the file ([`Self::wgsl`]).
    pub fragment_wgsl: &'static str,
    /// The uniforms a scene draws it with unless it has reason to change
    /// them.
    pub uniforms: [f32; 16],
}

impl ShippedMaterial {
    pub fn wgsl(&self) -> String {
        format!("{MATERIAL_PASS_PRELUDE_WGSL}{}", self.fragment_wgsl)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShippedAsset {
    pub theme: &'static str,
    pub id: &'static str,
    pub path: &'static str,
    pub bytes: &'static [u8],
}

/// Cotton-rag paper: soft fibres running mostly across the sheet, finer
/// ones crossing them, lifted by a warm desk lamp from the upper left.
const PAPER_RAG_FIBER: &str = r#"
fn fibre_hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let below = load_input0(v.position.xy);
    let sheet = select(mp.params[2], below, below.a > 0.0);
    let warp = fibre_hash(floor(v.position.xy * vec2<f32>(0.09, 0.41))) - 0.5;
    let weft = fibre_hash(floor(v.position.yx * vec2<f32>(0.23, 0.06)) + vec2<f32>(17.0, 3.0)) - 0.5;
    let fibre = (warp * 0.65 + weft * 0.35) * mp.params[1].w;
    let reach = max(mp.params[1].z, 0.05);
    let lamp = 1.0 - smoothstep(0.0, reach, distance(v.uv, mp.params[1].xy));
    let lift = mp.params[0].rgb * (0.5 + 1.5 * lamp);
    let rgb = clamp(sheet.rgb + vec3<f32>(fibre) + lift, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, sheet.a);
}
"#;

/// A faint cyan telemetry grid with a slow sweep, its rim glowing brighter
/// where the pointer comes near.
const SCIFI_HOLO_GRID: &str = r#"
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let below = load_input0(v.position.xy);
    let pitch = max(mp.params[1].x, 2.0);
    let cell = fract(v.position.xy / pitch);
    let rule = max(1.0 - smoothstep(0.0, 0.1, cell.x), 1.0 - smoothstep(0.0, 0.1, cell.y));
    let sweep = 0.75 + 0.25 * sin(v.position.y * 0.15 - mp.time.x * mp.params[2].y);
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let edge = min(min(v.uv.x, 1.0 - v.uv.x) * size.x, min(v.uv.y, 1.0 - v.uv.y) * size.y);
    let rim = 1.0 - smoothstep(0.0, max(mp.params[1].z, 1.0), edge);
    let near = 1.0 - smoothstep(0.0, max(mp.params[2].x, 1.0), distance(v.position.xy, mp.pointer.xy));
    let glow = rule * mp.params[1].y * sweep + rim * mp.params[1].w * (0.35 + 0.65 * near);
    let cyan = vec3<f32>(0.3, 0.9, 1.0);
    let rgb = clamp(below.rgb + mp.params[0].rgb + cyan * glow, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, clamp(max(below.a, glow), 0.0, 1.0));
}
"#;

/// Phosphor persistence: last frame's glow, from the simulation's previous
/// buffer, fades by a fixed share each frame while the beam under the
/// pointer lights it again.
const SCIFI_PHOSPHOR_TRAIL: &str = r#"
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let previous = load_input0(v.position.xy);
    let decay = clamp(mp.params[1].x, 0.0, 0.99);
    let faded = previous * decay + mp.params[0];
    let radius = max(mp.params[1].y, 1.0);
    let beam = 1.0 - smoothstep(0.0, radius, distance(v.position.xy, mp.pointer.xy));
    let lit = mp.params[2] * (beam * mp.params[1].z);
    return clamp(max(faded, lit), vec4<f32>(0.0), vec4<f32>(1.0));
}
"#;

/// A boucle weave over and under in alternating cells, each loop catching a
/// little sheen, under a warm amber lamp that fades down the surface.
const PIT_WARM_WEAVE: &str = r#"
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let below = load_input0(v.position.xy);
    let cloth = select(mp.params[3], below, below.a > 0.0);
    let p = v.position.xy / max(mp.params[1].x, 2.0);
    let cell = floor(p);
    let within = fract(p);
    let over = step(0.5, fract((cell.x + cell.y) * 0.5));
    let thread = mix(within.x, within.y, over);
    let curl = sin(thread * 3.14159265);
    let sheen = curl * curl * mp.params[1].y;
    let lamp = mix(mp.params[2].rgb, vec3<f32>(0.0), clamp(v.uv.y, 0.0, 1.0)) * mp.params[1].z;
    let rgb = clamp(cloth.rgb + mp.params[0].rgb * lamp + vec3<f32>(sheen), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, cloth.a);
}
"#;

/// Urushi black lacquer with nashiji gold micro-flecks and a soft warm gold
/// rim glint that responds gently where the pointer passes near.
const KINTSUGI_LACQUER_GOLD: &str = r#"
fn nashiji_hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let below = load_input0(v.position.xy);
    let base = select(mp.params[3], below, below.a > 0.0);
    let pitch = max(mp.params[1].x, 2.0);
    let cell = floor(v.position.xy / pitch);
    let speck = step(0.93, nashiji_hash(cell + vec2<f32>(11.0, 5.0))) * mp.params[1].y;
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let edge = min(min(v.uv.x, 1.0 - v.uv.x) * size.x, min(v.uv.y, 1.0 - v.uv.y) * size.y);
    let rim = 1.0 - smoothstep(0.0, max(mp.params[1].z, 1.0), edge);
    let near = 1.0 - smoothstep(0.0, max(mp.params[2].x, 1.0), distance(v.position.xy, mp.pointer.xy));
    let gold = mp.params[2].yzw;
    let glint = rim * mp.params[1].w * (0.3 + 0.7 * near) + speck * (0.45 + 0.55 * near);
    let rgb = clamp(base.rgb + mp.params[0].rgb + gold * glint, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, base.a);
}
"#;

/// Molten-gold persistence: last frame's warm trail cools from bright gold
/// through amber bronze into lacquer while the pointer lights it anew.
const KINTSUGI_GOLD_RIPPLE: &str = r#"
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let previous = load_input0(v.position.xy);
    let decay = clamp(mp.params[1].x, 0.0, 0.99);
    let cooled = vec4<f32>(
        previous.r * decay,
        previous.g * (decay * 0.97),
        previous.b * (decay * 0.91),
        previous.a * decay
    );
    let faded = cooled + mp.params[0];
    let radius = max(mp.params[1].y, 1.0);
    let beam = 1.0 - smoothstep(0.0, radius, distance(v.position.xy, mp.pointer.xy));
    let lit = mp.params[2] * (beam * mp.params[1].z);
    return clamp(max(faded, lit), vec4<f32>(0.0), vec4<f32>(1.0));
}
"#;

/// Leaded cathedral glass: subtle diagonal quarry diamond sheen and a
/// prismatic sapphire-amethyst rim glint that brightens near the pointer.
const VITRAIL_LEADED_PRISM: &str = r#"
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let below = load_input0(v.position.xy);
    let base = select(mp.params[3], below, below.a > 0.0);
    let pitch = max(mp.params[1].x, 4.0);
    let diag = vec2<f32>(v.position.x + v.position.y, v.position.x - v.position.y) / pitch;
    let q = fract(diag);
    let edge_d = min(min(q.x, 1.0 - q.x), min(q.y, 1.0 - q.y));
    let quarry = (1.0 - smoothstep(0.0, 0.09, edge_d)) * mp.params[1].y;
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let rim_d = min(min(v.uv.x, 1.0 - v.uv.x) * size.x, min(v.uv.y, 1.0 - v.uv.y) * size.y);
    let rim = 1.0 - smoothstep(0.0, max(mp.params[1].z, 1.0), rim_d);
    let near = 1.0 - smoothstep(0.0, max(mp.params[2].x, 1.0), distance(v.position.xy, mp.pointer.xy));
    let prism = mix(mp.params[2].yzw, vec3<f32>(0.76, 0.55, 1.0), clamp(v.uv.x, 0.0, 1.0));
    let glint = rim * mp.params[1].w * (0.32 + 0.68 * near) + quarry * (0.40 + 0.60 * near);
    let rgb = clamp(base.rgb + mp.params[0].rgb + prism * glint, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, base.a);
}
"#;

/// Prismatic caustic persistence: last frame's crystal light cools from
/// sapphire-white through violet amethyst into midnight glass as the pointer
/// glides across the surface.
const VITRAIL_CAUSTIC_TRAIL: &str = r#"
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let previous = load_input0(v.position.xy);
    let decay = clamp(mp.params[1].x, 0.0, 0.99);
    let cooled = vec4<f32>(
        previous.r * (decay * 0.95),
        previous.g * (decay * 0.90),
        previous.b * decay,
        previous.a * decay
    );
    let faded = cooled + mp.params[0];
    let radius = max(mp.params[1].y, 1.0);
    let beam = 1.0 - smoothstep(0.0, radius, distance(v.position.xy, mp.pointer.xy));
    let lit = mp.params[2] * (beam * mp.params[1].z);
    return clamp(max(faded, lit), vec4<f32>(0.0), vec4<f32>(1.0));
}
"#;

pub const SHIPPED_MATERIALS: &[ShippedMaterial] = &[
    ShippedMaterial {
        theme: "paper",
        id: "paper-rag-fiber",
        path: "materials/paper-rag-fiber.wgsl",
        fragment_wgsl: PAPER_RAG_FIBER,
        uniforms: [
            0.035, 0.026, 0.012, 0.0, // lamp warmth
            0.2, 0.1, 0.9, 0.03, // lamp position, reach, fibre strength
            0.96, 0.93, 0.86, 1.0, // the sheet with nothing below it
            0.0, 0.0, 0.0, 0.0,
        ],
    },
    ShippedMaterial {
        theme: "sci-fi",
        id: "scifi-holo-grid",
        path: "materials/scifi-holo-grid.wgsl",
        fragment_wgsl: SCIFI_HOLO_GRID,
        uniforms: [
            0.0, 0.03, 0.045, 0.0, // cyan lift
            8.0, 0.16, 6.0, 0.35, // grid pitch, grid strength, rim width, rim strength
            48.0, 1.5, 0.0, 0.0, // pointer reach, sweep speed
            0.0, 0.0, 0.0, 0.0,
        ],
    },
    ShippedMaterial {
        theme: "sci-fi",
        id: "scifi-phosphor-trail",
        path: "materials/scifi-phosphor-trail.wgsl",
        fragment_wgsl: SCIFI_PHOSPHOR_TRAIL,
        uniforms: [
            0.0, 0.0, 0.0, 0.0, // only the pointer feeds the trail
            0.92, 10.0, 1.0, 0.0, // decay, beam radius, beam strength
            0.25, 1.0, 0.85, 1.0, // beam colour
            0.0, 0.0, 0.0, 0.0,
        ],
    },
    ShippedMaterial {
        theme: "conversation-pit",
        id: "pit-warm-weave",
        path: "materials/pit-warm-weave.wgsl",
        fragment_wgsl: PIT_WARM_WEAVE,
        uniforms: [
            0.04, 0.022, 0.006, 0.0, // amber lift
            6.0, 0.05, 1.0, 0.0, // weave pitch, sheen, lamp strength
            1.0, 0.72, 0.38, 0.0, // lamp colour at the top
            0.93, 0.87, 0.78, 1.0, // the cloth with nothing below it
        ],
    },
    ShippedMaterial {
        theme: "kintsugi",
        id: "kintsugi-lacquer-gold",
        path: "materials/kintsugi-lacquer-gold.wgsl",
        fragment_wgsl: KINTSUGI_LACQUER_GOLD,
        uniforms: [
            0.018, 0.013, 0.004, 0.0, // warm lacquer gold lift
            6.0, 0.14, 5.0, 0.28, // nashiji pitch, speck strength, rim width, rim strength
            56.0, 0.94, 0.74, 0.28, // pointer reach, gold RGB
            0.07, 0.06, 0.05, 1.0, // obsidian lacquer with nothing below it
        ],
    },
    ShippedMaterial {
        theme: "kintsugi",
        id: "kintsugi-gold-ripple",
        path: "materials/kintsugi-gold-ripple.wgsl",
        fragment_wgsl: KINTSUGI_GOLD_RIPPLE,
        uniforms: [
            0.0, 0.0, 0.0, 0.0, // only the pointer feeds the trail
            0.91, 11.0, 1.0, 0.0, // decay, beam radius, beam strength
            0.98, 0.80, 0.34, 1.0, // molten gold beam colour
            0.0, 0.0, 0.0, 0.0,
        ],
    },
    ShippedMaterial {
        theme: "vitrail",
        id: "vitrail-leaded-prism",
        path: "materials/vitrail-leaded-prism.wgsl",
        fragment_wgsl: VITRAIL_LEADED_PRISM,
        uniforms: [
            0.008, 0.014, 0.026, 0.0, // sapphire glass lift
            24.0, 0.12, 6.0, 0.30, // quarry pitch, lead sheen, rim width, rim strength
            64.0, 0.41, 0.65, 1.0, // pointer reach, Chartres sapphire RGB
            0.05, 0.07, 0.14, 1.0, // cathedral midnight sapphire with nothing below it
        ],
    },
    ShippedMaterial {
        theme: "vitrail",
        id: "vitrail-caustic-trail",
        path: "materials/vitrail-caustic-trail.wgsl",
        fragment_wgsl: VITRAIL_CAUSTIC_TRAIL,
        uniforms: [
            0.0, 0.0, 0.0, 0.0, // only the pointer feeds the trail
            0.92, 12.0, 1.0, 0.0, // decay, beam radius, beam strength
            0.52, 0.76, 1.0, 1.0, // crystal sapphire-white beam colour
            0.0, 0.0, 0.0, 0.0,
        ],
    },
];

pub const SHIPPED_ASSETS: &[ShippedAsset] = &[
    // A stationer's seal: a ring around a diamond.
    ShippedAsset {
        theme: "paper",
        id: "paper-seal",
        path: "assets/paper-seal.svg",
        bytes: br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100"><path fill="#2b2118" fill-rule="evenodd" d="M50 6 C74.3 6 94 25.7 94 50 C94 74.3 74.3 94 50 94 C25.7 94 6 74.3 6 50 C6 25.7 25.7 6 50 6 Z M50 14 C69.9 14 86 30.1 86 50 C86 69.9 69.9 86 50 86 C30.1 86 14 69.9 14 50 C14 30.1 30.1 14 50 14 Z M50 26 L62 50 L50 74 L38 50 Z"/></svg>
"##,
    },
    // A telemetry reticle: an octagonal ring with four ticks and a centre.
    ShippedAsset {
        theme: "sci-fi",
        id: "scifi-reticle",
        path: "assets/scifi-reticle.svg",
        bytes: br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100"><path fill="#7fe8ff" fill-rule="evenodd" d="M30 4 L70 4 L96 30 L96 70 L70 96 L30 96 L4 70 L4 30 Z M34 14 L14 34 L14 66 L34 86 L66 86 L86 66 L86 34 L66 14 Z M47 22 L53 22 L53 38 L47 38 Z M47 62 L53 62 L53 78 L47 78 Z M22 47 L38 47 L38 53 L22 53 Z M62 47 L78 47 L78 53 L62 53 Z M48 48 L52 48 L52 52 L48 52 Z"/></svg>
"##,
    },
    // A mid-century arch: a rounded band standing on its feet.
    ShippedAsset {
        theme: "conversation-pit",
        id: "pit-arch",
        path: "assets/pit-arch.svg",
        bytes: br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100"><path fill="#b4532a" fill-rule="evenodd" d="M14 92 L14 50 C14 26.8 30.1 8 50 8 C69.9 8 86 26.8 86 50 L86 92 Z M28 84 L72 84 L72 52 C72 36.5 62.2 22 50 22 C37.8 22 28 36.5 28 52 Z"/></svg>
"##,
    },
    // A kintsugi kamon crest: a lacquer ring cradling a jagged golden seam.
    ShippedAsset {
        theme: "kintsugi",
        id: "kintsugi-crest",
        path: "assets/kintsugi-crest.svg",
        bytes: br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100"><path fill="#ebb446" fill-rule="evenodd" d="M50 6 C74.3 6 94 25.7 94 50 C94 74.3 74.3 94 50 94 C25.7 94 6 74.3 6 50 C6 25.7 25.7 6 50 6 Z M50 14 C69.9 14 86 30.1 86 50 C86 69.9 69.9 86 50 86 C30.1 86 14 69.9 14 50 C14 30.1 30.1 14 50 14 Z M30 68 L46 50 L42 46 L66 26 L70 32 L54 50 L58 54 L34 74 Z"/></svg>
"##,
    },
    // A cathedral rose-window medallion: an octagonal leaded frame around an
    // eight-point Gothic star rosette.
    ShippedAsset {
        theme: "vitrail",
        id: "vitrail-rosette",
        path: "assets/vitrail-rosette.svg",
        bytes: br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100"><path fill="#69a6ff" fill-rule="evenodd" d="M32 6 L68 6 L94 32 L94 68 L68 94 L32 94 L6 68 L6 32 Z M35 14 L14 35 L14 65 L35 86 L65 86 L86 65 L86 35 L65 14 Z M50 18 L57 38 L77 23 L62 43 L82 50 L62 57 L77 77 L57 62 L50 82 L43 62 L23 77 L38 57 L18 50 L38 43 L23 23 L43 38 Z M50 41 L59 50 L50 59 L41 50 Z"/></svg>
"##,
    },
];

pub fn shipped_materials(theme_name: &str) -> impl Iterator<Item = &'static ShippedMaterial> + '_ {
    SHIPPED_MATERIALS
        .iter()
        .filter(move |material| material.theme == theme_name)
}

pub fn shipped_assets(theme_name: &str) -> impl Iterator<Item = &'static ShippedAsset> + '_ {
    SHIPPED_ASSETS
        .iter()
        .filter(move |asset| asset.theme == theme_name)
}

/// Returns the shipped bundle files by path for "paper", "sci-fi", "conversation-pit", "kintsugi",
/// and "vitrail", or None for Original (which brings no bundle) or unknown names.
pub fn shipped_bundle_source(theme_name: &str) -> Option<InMemoryAssetSource> {
    let mut materials = shipped_materials(theme_name).peekable();
    let mut assets = shipped_assets(theme_name).peekable();
    if materials.peek().is_none() && assets.peek().is_none() {
        return None;
    }
    let mut source = InMemoryAssetSource::new();
    for material in materials {
        source.insert(material.path, material.wgsl().into_bytes());
    }
    for asset in assets {
        source.insert(asset.path, asset.bytes);
    }
    if theme_name == "vitrail" {
        source.insert(VITRAIL_WASM_PATH, vitrail_wasm_bytes());
    }
    Some(source)
}

/// Exact manifest bytes checked against the broker's grant; drafts or disk themes cannot inherit
/// it.
pub fn shipped_manifest(theme_name: &str) -> Option<&'static str> {
    seeddesk_appearance::appearance::theme::SHIPPED
        .iter()
        .find(|theme| theme.name == theme_name)
        .map(|theme| theme.file)
}

/// Prepares theme_name as BuiltInTheme (verifying SHA-256 digests, compiling materials on worker,
/// and measuring High contrast off/on; Original installs nothing). Run off the drawing thread.
pub fn prepare_shipped_bundle(
    theme_name: &str,
    worker: &ShaderCompileWorker,
    renderer: &mut SceneRenderer,
) -> Result<PreparedThemeBundle> {
    let theme =
        named(theme_name).with_context(|| format!("SeedDesk ships no theme {theme_name:?}"))?;
    let source = match shipped_bundle_source(theme_name) {
        Some(source) => source,
        None if theme.bundle.is_none() => InMemoryAssetSource::new(),
        None => anyhow::bail!(
            "the theme {theme_name:?} lists a bundle SeedDesk does not carry the files of"
        ),
    };
    ThemeBundleLoader::prepare(
        theme,
        WasmTrustContext::BuiltInTheme,
        &source,
        worker,
        renderer,
    )
}
