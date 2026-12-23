//! Legacy `living_background`, `effect`, and `motion.*.effect` conversion into
//! Theme Bundle 2.0 WGSL materials and sidecar files.
//!
//! Operates strictly on raw `serde_json::Map` values using self-contained
//! legacy parameter tables so `seeddesk-theme-convert` never depends on legacy
//! `Theme` struct fields or legacy effect modules.

use crate::appearance::theme::bundle::{
    BundleFonts, BundleMaterial, BundleMaterialRole, ThemeBundleSpec, BUNDLE_SCHEMA,
    MAX_BUNDLE_MATERIALS,
};
use crate::appearance::theme::bundle_assets::sha256_hex;
use crate::appearance::theme::effect_material::{
    EffectFront, EffectMaterial, FrontAxis, MaterialName,
};
use crate::appearance::theme::Color;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

use super::{ConversionReport, EmittedMaterial};

// Single source of truth: include shipped WGSL sources directly from the
// crate's own packaged themes, plus the glitch window-effect shader beside
// this module.
const BG_STARFIELD_WGSL: &[u8] =
    include_bytes!("../../themes/sci-fi/materials/scifi-starfield.wgsl");
const BG_DESK_LIGHT_WGSL: &[u8] =
    include_bytes!("../../themes/paper/materials/paper-desk-light.wgsl");
const BG_LAVA_WGSL: &[u8] = include_bytes!("../../themes/conversation-pit/materials/pit-lava.wgsl");
const BG_LAGOON_MOVING_WGSL: &[u8] =
    include_bytes!("../../themes/afterglow/materials/afterglow-lagoon.wgsl");
const BG_LAGOON_STILL_WGSL: &[u8] =
    include_bytes!("../../themes/concertina/materials/concertina-lagoon.wgsl");
const BG_KINTSUGI_WGSL: &[u8] =
    include_bytes!("../../themes/kintsugi/materials/kintsugi-veins.wgsl");
const BG_VITRAIL_WGSL: &[u8] =
    include_bytes!("../../themes/vitrail/materials/vitrail-stained-glass.wgsl");

const POST_SCANLINES_WGSL: &[u8] =
    include_bytes!("../../themes/sci-fi/materials/scifi-scanlines.wgsl");
const POST_VIGNETTE_WGSL: &[u8] =
    include_bytes!("../../themes/kintsugi/materials/kintsugi-vignette.wgsl");
const POST_CATHEDRAL_WGSL: &[u8] =
    include_bytes!("../../themes/vitrail/materials/vitrail-cathedral.wgsl");

const WIN_BURN_WGSL: &[u8] = include_bytes!("../../themes/paper/materials/paper-burn.wgsl");
const WIN_WIPE_WGSL: &[u8] = include_bytes!("../../themes/paper/materials/paper-unroll.wgsl");
const WIN_HOLOGRAM_WGSL: &[u8] =
    include_bytes!("../../themes/sci-fi/materials/scifi-hologram.wgsl");
const WIN_SLICES_WGSL: &[u8] = include_bytes!("../../themes/sci-fi/materials/scifi-slices.wgsl");
const WIN_GLITCH_WGSL: &[u8] = include_bytes!("glitch.wgsl");
const WIN_MATERIALISE_WGSL: &[u8] =
    include_bytes!("../../themes/sci-fi/materials/scifi-materialise.wgsl");
const WIN_FOLD_WGSL: &[u8] = include_bytes!("../../themes/paper/materials/paper-creases.wgsl");
const WIN_PRISM_WGSL: &[u8] = include_bytes!("../../themes/vitrail/materials/vitrail-shatter.wgsl");

/// Reference window origin (close button) and size used when baking a static
/// `EffectFront` from a legacy window effect.
const FRONT_REF_ORIGIN: [f32; 2] = [0.96, 0.05];
const FRONT_REF_SIZE: [f32; 2] = [1280.0, 800.0];

/// Legacy fixed-point quantization divisor used by window effect margin and
/// front calculations (`1 / 1024`).
const WINDOW_EFFECT_FIXED_POINT: f32 = 1024.0;
const BURN_MOST_UNIT: f32 = 1.304;
const BURN_FLAME_HEIGHT: f32 = 150.0;
const BURN_ORIGIN_SLOT: u8 = 14;
const PRISM_ORIGIN_SLOT: u8 = 14;

pub(crate) const MOTION_TRANSITIONS: [&str; 6] = [
    "window_open",
    "window_close",
    "window_minimise",
    "window_unminimise",
    "window_maximise",
    "window_restore",
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum ParamKind {
    Number { least: f64, most: f64 },
    Whole { least: u32, most: u32 },
    Colour,
}

impl ParamKind {
    const fn slots(self) -> usize {
        match self {
            Self::Colour => 3,
            Self::Number { .. } | Self::Whole { .. } => 1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ParamSpec {
    name: &'static str,
    kind: ParamKind,
    optional: bool,
}

const fn colour(name: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        kind: ParamKind::Colour,
        optional: false,
    }
}

const fn number(name: &'static str, least: f64, most: f64) -> ParamSpec {
    ParamSpec {
        name,
        kind: ParamKind::Number { least, most },
        optional: false,
    }
}

const fn whole(name: &'static str, least: u32, most: u32) -> ParamSpec {
    ParamSpec {
        name,
        kind: ParamKind::Whole { least, most },
        optional: false,
    }
}

const fn optional_number(name: &'static str, least: f64, most: f64) -> ParamSpec {
    ParamSpec {
        name,
        kind: ParamKind::Number { least, most },
        optional: true,
    }
}

const BG_STARFIELD_PARAMS: &[ParamSpec] = &[
    number("density", 0.05, 0.6),
    number("speed", 0.0, 40.0),
    number("twinkle", 0.0, 1.0),
    colour("star"),
    colour("nebula"),
    number("nebula_strength", 0.0, 0.6),
    number("horizon", 0.0, 0.6),
];

const BG_DESK_LIGHT_PARAMS: &[ParamSpec] = &[
    colour("light"),
    number("strength", 0.0, 0.4),
    number("shade", 0.0, 0.3),
    colour("lamp"),
    number("streaks", 0.0, 0.6),
    number("grain", 0.0, 0.1),
];

const BG_LAVA_PARAMS: &[ParamSpec] = &[
    colour("blob"),
    colour("glow"),
    number("size", 0.04, 0.2),
    number("speed", 0.0, 3.0),
    number("beams", 0.0, 0.3),
    number("shag", 0.0, 0.12),
];

const BG_LAGOON_PARAMS: &[ParamSpec] = &[
    colour("sky"),
    colour("haze"),
    colour("sun"),
    number("speed", 0.0, 2.0),
];

const BG_KINTSUGI_PARAMS: &[ParamSpec] = &[
    colour("gold"),
    colour("amber"),
    number("scale", 1.5, 8.0),
    number("vein", 0.005, 0.06),
    number("sheen", 0.0, 0.35),
    number("dust", 0.0, 0.6),
    number("speed", 0.0, 3.0),
];

const BG_VITRAIL_PARAMS: &[ParamSpec] = &[
    colour("sapphire"),
    colour("ruby"),
    colour("emerald"),
    number("glow", 0.0, 0.45),
    number("speed", 0.0, 2.0),
];

const POST_SCANLINES_PARAMS: &[ParamSpec] = &[
    number("strength", 0.0, 0.5),
    number("period", 2.0, 8.0),
    number("speed", 0.0, 24.0),
];

const POST_VIGNETTE_PARAMS: &[ParamSpec] = &[
    number("strength", 0.0, 0.6),
    number("radius", 0.0, 1.0),
    number("softness", 0.05, 1.0),
    colour("colour"),
];

const POST_CATHEDRAL_PARAMS: &[ParamSpec] = &[
    number("strength", 0.0, 0.45),
    number("arch", 0.10, 0.75),
    number("filigree", 0.0, 0.40),
    colour("shadow"),
    colour("gold"),
];

const WIN_BURN_PARAMS: &[ParamSpec] = &[
    colour("ember"),
    colour("scorch"),
    number("edge", 0.02, 0.4),
    number("grain", 8.0, 128.0),
    optional_number("spread", 0.0, 1.0),
    optional_number("flame", 0.0, 1.0),
    optional_number("smoke", 0.0, 1.0),
    optional_number("shimmer", 0.0, 6.0),
    optional_number("ash", 0.0, 1.0),
    optional_number("brown", 0.0, 1.0),
];

const WIN_WIPE_PARAMS: &[ParamSpec] = &[
    whole("direction", 0, 3),
    colour("edge"),
    number("glow", 0.0, 1.0),
    number("width", 1.0, 96.0),
    number("shade", 0.0, 0.6),
];

const WIN_HOLOGRAM_PARAMS: &[ParamSpec] = &[
    colour("tint"),
    number("bands", 2.0, 32.0),
    number("strength", 0.0, 1.0),
    number("edge", 1.0, 96.0),
];

const WIN_SLICES_PARAMS: &[ParamSpec] = &[
    number("height", 2.0, 64.0),
    number("spread", 0.0, 0.8),
    colour("glow"),
    number("fringe", 0.0, 48.0),
];

const WIN_GLITCH_PARAMS: &[ParamSpec] = &[
    number("width", 4.0, 128.0),
    number("height", 2.0, 64.0),
    colour("tint"),
    number("jitter", 0.0, 1.0),
];

const WIN_MATERIALISE_PARAMS: &[ParamSpec] = &[
    colour("glow"),
    number("grain", 1.0, 64.0),
    number("edge", 0.02, 0.4),
];

const WIN_FOLD_PARAMS: &[ParamSpec] = &[
    whole("across", 1, 6),
    whole("down", 1, 6),
    number("shade", 0.0, 0.6),
    colour("crease"),
];

const WIN_PRISM_PARAMS: &[ParamSpec] = &[
    colour("sapphire"),
    colour("ruby"),
    colour("gold"),
    number("shard", 18.0, 128.0),
    number("dispersion", 0.0, 18.0),
    number("lead", 1.0, 6.0),
    optional_number("glint", 0.0, 1.0),
    optional_number("spread", 0.0, 1.0),
];

fn living_background_params(name: &str) -> Option<&'static [ParamSpec]> {
    Some(match name {
        "starfield" => BG_STARFIELD_PARAMS,
        "desk_light" => BG_DESK_LIGHT_PARAMS,
        "lava" => BG_LAVA_PARAMS,
        "lagoon" => BG_LAGOON_PARAMS,
        "kintsugi" => BG_KINTSUGI_PARAMS,
        "vitrail" => BG_VITRAIL_PARAMS,
        _ => return None,
    })
}

fn screen_effect_params(name: &str) -> Option<&'static [ParamSpec]> {
    Some(match name {
        "scanlines" => POST_SCANLINES_PARAMS,
        "vignette" => POST_VIGNETTE_PARAMS,
        "cathedral" => POST_CATHEDRAL_PARAMS,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyWindowEffectKind {
    Burn,
    Wipe,
    Hologram,
    Slices,
    Glitch,
    Materialise,
    Fold,
    Prism,
}

impl LegacyWindowEffectKind {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "burn" => Self::Burn,
            "wipe" => Self::Wipe,
            "hologram" => Self::Hologram,
            "slices" => Self::Slices,
            "glitch" => Self::Glitch,
            "materialise" => Self::Materialise,
            "fold" => Self::Fold,
            "prism" => Self::Prism,
            _ => return None,
        })
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Burn => "burn",
            Self::Wipe => "wipe",
            Self::Hologram => "hologram",
            Self::Slices => "slices",
            Self::Glitch => "glitch",
            Self::Materialise => "materialise",
            Self::Fold => "fold",
            Self::Prism => "prism",
        }
    }

    const fn params(self) -> &'static [ParamSpec] {
        match self {
            Self::Burn => WIN_BURN_PARAMS,
            Self::Wipe => WIN_WIPE_PARAMS,
            Self::Hologram => WIN_HOLOGRAM_PARAMS,
            Self::Slices => WIN_SLICES_PARAMS,
            Self::Glitch => WIN_GLITCH_PARAMS,
            Self::Materialise => WIN_MATERIALISE_PARAMS,
            Self::Fold => WIN_FOLD_PARAMS,
            Self::Prism => WIN_PRISM_PARAMS,
        }
    }

    const fn origin_slot(self) -> Option<u8> {
        match self {
            Self::Burn => Some(BURN_ORIGIN_SLOT),
            Self::Prism => Some(PRISM_ORIGIN_SLOT),
            _ => None,
        }
    }

    const fn template(self) -> (&'static [u8], u16, bool) {
        match self {
            Self::Burn => (WIN_BURN_WGSL, 64, true),
            Self::Wipe => (WIN_WIPE_WGSL, 3, false),
            Self::Hologram => (WIN_HOLOGRAM_WGSL, 4, false),
            Self::Slices => (WIN_SLICES_WGSL, 4, false),
            Self::Glitch => (WIN_GLITCH_WGSL, 4, false),
            Self::Materialise => (WIN_MATERIALISE_WGSL, 4, false),
            Self::Fold => (WIN_FOLD_WGSL, 3, false),
            Self::Prism => (WIN_PRISM_WGSL, 20, true),
        }
    }
}

fn pack_json_parameters(
    owner: &str,
    parameters: &[ParamSpec],
    written: &Map<String, Value>,
) -> Result<[f32; 16], String> {
    if let Some(unknown) = written
        .keys()
        .find(|key| !parameters.iter().any(|known| known.name == key.as_str()))
    {
        return Err(format!("{owner} has no parameter {unknown:?}."));
    }
    let mut uniforms = [0.0_f32; 16];
    let mut slot = 0_usize;
    for parameter in parameters {
        let Some(value) = written.get(parameter.name) else {
            if parameter.optional {
                slot += parameter.kind.slots();
                continue;
            }
            return Err(format!(
                "{owner} is missing required parameter {:?}.",
                parameter.name
            ));
        };
        match parameter.kind {
            ParamKind::Colour => {
                if slot + 3 > uniforms.len() {
                    return Err("material parameters exceed 16 uniform slots".into());
                }
                let colour: Color = serde_json::from_value(value.clone()).map_err(|_| {
                    format!(
                        "{owner} parameter {:?} should be a colour written #rrggbb.",
                        parameter.name
                    )
                })?;
                for channel in colour.rgb_channels() {
                    uniforms[slot] = f32::from(channel) / 255.0;
                    slot += 1;
                }
            }
            ParamKind::Number { least, most } => {
                if slot >= uniforms.len() {
                    return Err("material parameters exceed 16 uniform slots".into());
                }
                let Some(number) = value.as_f64() else {
                    return Err(format!(
                        "{owner} parameter {:?} should be a number.",
                        parameter.name
                    ));
                };
                if !number.is_finite() || !(least..=most).contains(&number) {
                    return Err(format!(
                        "{owner} parameter {:?} is {number}, outside {least} to {most}.",
                        parameter.name
                    ));
                }
                uniforms[slot] = number as f32;
                slot += 1;
            }
            ParamKind::Whole { least, most } => {
                if slot >= uniforms.len() {
                    return Err("material parameters exceed 16 uniform slots".into());
                }
                let Some(number) = value.as_f64() else {
                    return Err(format!(
                        "{owner} parameter {:?} should be a whole number from {least} to {most}.",
                        parameter.name
                    ));
                };
                if !number.is_finite()
                    || number.fract() != 0.0
                    || !(f64::from(least)..=f64::from(most)).contains(&number)
                {
                    return Err(format!(
                        "{owner} parameter {:?} is {number}, where a whole number from {least} to {most} is needed.",
                        parameter.name
                    ));
                }
                uniforms[slot] = number as f32;
                slot += 1;
            }
        }
    }
    Ok(uniforms)
}

fn fixed_read(values: [f32; 16]) -> [f32; 16] {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    values.map(|value| {
        let fixed = (value * WINDOW_EFFECT_FIXED_POINT).round() as i32;
        fixed as f32 / WINDOW_EFFECT_FIXED_POINT
    })
}

fn is_unlit_burn(kind: LegacyWindowEffectKind, values: [f32; 16]) -> bool {
    kind == LegacyWindowEffectKind::Burn && values[8..14].iter().all(|&value| value <= 0.0)
}

fn window_effect_margin(kind: LegacyWindowEffectKind, values: [f32; 16]) -> [f32; 4] {
    let v = fixed_read(values);
    match kind {
        LegacyWindowEffectKind::Burn => {
            let (flame, smoke, ash) = (v[9], v[10], v[12]);
            if flame > 0.0 || smoke > 0.0 || ash > 0.0 {
                [
                    20.0,
                    (BURN_FLAME_HEIGHT * BURN_MOST_UNIT * flame.max(0.4) + 24.0).ceil(),
                    20.0,
                    0.0,
                ]
            } else {
                [0.0; 4]
            }
        }
        LegacyWindowEffectKind::Prism => {
            let glint = v[12];
            if glint > 0.0 {
                let side = (20.0 * glint).ceil();
                let top = (28.0 * glint + 8.0).ceil();
                [side, top, side, side]
            } else {
                [0.0; 4]
            }
        }
        _ => [0.0; 4],
    }
}

fn burn_ring_front(v: &[f32; 16], size: [f32; 2]) -> [f32; 2] {
    let origin = [v[14] * size[0], v[15] * size[1]];
    let dx = origin[0].max(size[0] - origin[0]);
    let dy = origin[1].max(size[1] - origin[1]);
    let reach = (dx * dx + dy * dy).sqrt().max(1.0);
    let unit = (reach / 1000.0).clamp(0.5, 1.7).sqrt();
    let rim = unit * v[6] / 0.14;
    let grain = v[7] * unit;
    let toast = 88.0 * v[13] * rim;
    let lead = 1.25 * toast + 8.0 * rim;
    [0.0_f32, 1.0].map(|progress| {
        let front = (1.0 - progress) * (reach + lead + 2.0 * grain + 10.0 * unit) - lead;
        front / reach
    })
}

fn window_effect_front(
    kind: LegacyWindowEffectKind,
    mut values: [f32; 16],
    origin: [f32; 2],
    size: [f32; 2],
) -> Option<EffectFront> {
    if let Some(slot) = kind.origin_slot() {
        let slot = usize::from(slot);
        values[slot] = origin[0].clamp(0.0, 1.0);
        values[slot + 1] = origin[1].clamp(0.0, 1.0);
    }
    let v = fixed_read(values);
    match kind {
        LegacyWindowEffectKind::Burn if v[8] > 0.5 => Some(EffectFront::Ring {
            at: burn_ring_front(&v, size),
        }),
        LegacyWindowEffectKind::Burn => Some(EffectFront::Line {
            axis: FrontAxis::Down,
            at: [-0.25, 1.0],
        }),
        LegacyWindowEffectKind::Wipe => Some(match v[0].round() as i32 {
            1 => EffectFront::Line {
                axis: FrontAxis::Down,
                at: [1.0, 0.0],
            },
            2 => EffectFront::Line {
                axis: FrontAxis::Across,
                at: [0.0, 1.0],
            },
            3 => EffectFront::Line {
                axis: FrontAxis::Across,
                at: [1.0, 0.0],
            },
            _ => EffectFront::Line {
                axis: FrontAxis::Down,
                at: [0.0, 1.0],
            },
        }),
        _ => None,
    }
}

fn load_bundle_or_default(root: &Map<String, Value>) -> Result<ThemeBundleSpec, String> {
    match root.get("bundle") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone())
            .map_err(|error| format!("Could not read existing theme bundle: {error}")),
        _ => Ok(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        }),
    }
}

fn store_bundle(root: &mut Map<String, Value>, bundle: &ThemeBundleSpec) -> Result<(), String> {
    let value = serde_json::to_value(bundle)
        .map_err(|error| format!("Could not serialize theme bundle: {error}"))?;
    root.insert("bundle".to_owned(), value);
    Ok(())
}

fn used_paths(bundle: &ThemeBundleSpec, sidecars: &BTreeMap<String, Vec<u8>>) -> BTreeSet<String> {
    let mut paths: BTreeSet<String> = sidecars.keys().cloned().collect();
    for asset in &bundle.assets {
        paths.insert(asset.path.clone());
    }
    for material in &bundle.materials {
        paths.insert(material.wgsl_path.clone());
    }
    if let Some(wasm) = &bundle.wasm {
        paths.insert(wasm.path.clone());
    }
    paths
}

fn allocate_material_id_and_path(
    bundle: &ThemeBundleSpec,
    sidecars: &BTreeMap<String, Vec<u8>>,
    base_id: &str,
) -> (String, String) {
    let existing_ids: BTreeSet<&str> = bundle
        .materials
        .iter()
        .map(|material| material.id.as_str())
        .collect();
    let existing_paths = used_paths(bundle, sidecars);
    let candidate_path = |id: &str| format!("materials/{id}.wgsl");
    if !existing_ids.contains(base_id) && !existing_paths.contains(&candidate_path(base_id)) {
        return (base_id.to_owned(), candidate_path(base_id));
    }
    let mut suffix = 2_u32;
    loop {
        let id = format!("{base_id}-{suffix}");
        let path = candidate_path(&id);
        if !existing_ids.contains(id.as_str()) && !existing_paths.contains(&path) {
            return (id, path);
        }
        suffix += 1;
    }
}

fn uniforms_equal(a: &[f32; 16], b: &[f32; 16]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn has_non_null(root: &Map<String, Value>, key: &str) -> bool {
    root.get(key).is_some_and(|value| !value.is_null())
}

fn parse_named_params<'a>(
    owner: &str,
    value: &'a Value,
) -> Result<(&'a str, &'a Map<String, Value>), String> {
    let Some(obj) = value.as_object() else {
        return Err(format!("{owner} must be a JSON object."));
    };
    if let Some(unknown) = obj
        .keys()
        .find(|key| key.as_str() != "name" && key.as_str() != "parameters")
    {
        return Err(format!("{owner} has unknown field {unknown:?}."));
    }
    let Some(name) = obj.get("name").and_then(Value::as_str) else {
        return Err(format!("{owner} must have a string \"name\"."));
    };
    let Some(parameters) = obj.get("parameters").and_then(Value::as_object) else {
        return Err(format!("{owner} must have an object \"parameters\"."));
    };
    Ok((name, parameters))
}

/// Converts legacy top-level `living_background` into a Theme Bundle 2.0
/// `BundleMaterialRole::LivingBackground` material + `.wgsl` sidecar, dropping
/// the legacy field once promoted.
pub(crate) fn convert_living_background(
    root: &mut Map<String, Value>,
    sidecars: &mut BTreeMap<String, Vec<u8>>,
    report: &mut ConversionReport,
) -> Result<(), String> {
    let Some(raw_spec) = root.get("living_background").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let (spec_name, spec_params) = parse_named_params("living_background", raw_spec)?;
    let spec_name = spec_name.to_owned();
    let spec_params = spec_params.clone();

    let Some(param_specs) = living_background_params(&spec_name) else {
        return Err(format!("unknown legacy living_background {spec_name:?}"));
    };
    let uniforms = pack_json_parameters(
        &format!("living_background ({spec_name})"),
        param_specs,
        &spec_params,
    )?;
    let (wgsl, quality_cost, uses_clock, uses_rain): (&'static [u8], u16, bool, bool) =
        match spec_name.as_str() {
            "starfield" => (
                BG_STARFIELD_WGSL,
                8,
                uniforms[1] > 0.0 || uniforms[2] > 0.0 || uniforms[10] > 0.0,
                false,
            ),
            "desk_light" => (BG_DESK_LIGHT_WGSL, 3, false, true),
            "lava" => (BG_LAVA_WGSL, 4, uniforms[7] > 0.0, false),
            "lagoon" => {
                if uniforms[9] > 0.0 {
                    (BG_LAGOON_MOVING_WGSL, 5, true, false)
                } else {
                    (BG_LAGOON_STILL_WGSL, 5, false, false)
                }
            }
            "kintsugi" => (BG_KINTSUGI_WGSL, 12, uniforms[10] > 0.0, false),
            "vitrail" => (BG_VITRAIL_WGSL, 7, uniforms[10] > 0.0, false),
            other => {
                report.warnings.push(format!(
                    "No Theme Bundle 2.0 WGSL template is available for legacy living_background {other:?}; it is removed."
                ));
                return Ok(());
            }
        };
    let digest = sha256_hex(wgsl);
    let base_id = format!("legacy-bg-{}", spec_name.replace('_', "-"));
    let mut bundle = load_bundle_or_default(root)?;
    if bundle.materials.len() >= MAX_BUNDLE_MATERIALS {
        return Err(format!(
            "Cannot add living_background material: bundle already has {MAX_BUNDLE_MATERIALS} materials."
        ));
    }
    let (id, wgsl_path) = allocate_material_id_and_path(&bundle, sidecars, &base_id);
    bundle.materials.push(BundleMaterial {
        id: id.clone(),
        role: BundleMaterialRole::LivingBackground,
        wgsl_path: wgsl_path.clone(),
        sha256: digest.clone(),
        ping_pong_id: None,
        ping_pong_format: None,
        ping_pong_scale: None,
        read_ping_pong_id: None,
        quality_cost,
        kept_under_reduce_motion: true,
        uniforms,
        uses_clock,
        uses_pointer: false,
        uses_rain,
        reads_screen: false,
    });
    store_bundle(root, &bundle)?;
    sidecars.insert(wgsl_path.clone(), wgsl.to_vec());
    report.emitted_materials.push(EmittedMaterial {
        id: id.clone(),
        role: BundleMaterialRole::LivingBackground,
        wgsl_path: wgsl_path.clone(),
        sha256: digest,
        byte_len: wgsl.len(),
    });
    root.remove("living_background");
    report.record_converted(format!(
        "living_background ({spec_name}) -> bundle.materials[{id}] ({wgsl_path})"
    ));
    Ok(())
}

/// Converts supported legacy top-level `effect` layers (`scanlines`, `vignette`,
/// `cathedral`) into Theme Bundle 2.0 `BundleMaterialRole::ScreenPost` materials
/// + `.wgsl` sidecars, dropping converted layers from `effect`.
pub(crate) fn convert_screen_effect(
    root: &mut Map<String, Value>,
    sidecars: &mut BTreeMap<String, Vec<u8>>,
    report: &mut ConversionReport,
) -> Result<(), String> {
    let Some(raw_effect) = root.get("effect").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let Some(layers) = raw_effect.as_array().cloned() else {
        return Err(
            "The theme file could not be read: \"effect\" must be an array or null.".into(),
        );
    };

    let mut remaining: Vec<Value> = Vec::new();
    let mut converted_screen_post = false;
    let mut bundle: Option<ThemeBundleSpec> = None;

    for layer in layers {
        let (layer_name, layer_params) = parse_named_params("effect layer", &layer)?;
        let Some((wgsl, quality_cost)) = (match layer_name {
            "scanlines" => Some((POST_SCANLINES_WGSL, 1_u16)),
            "vignette" => Some((POST_VIGNETTE_WGSL, 1_u16)),
            "cathedral" => Some((POST_CATHEDRAL_WGSL, 2_u16)),
            _ => None,
        }) else {
            let needs_screen = matches!(layer_name, "aberration" | "crt");
            let permission_hint = if needs_screen {
                " with reads_screen: true"
            } else {
                ""
            };
            report.warnings.push(format!(
                "Legacy screen effect layer {layer_name:?} has no built-in Theme Bundle 2.0 WGSL equivalent; it is removed. Author a custom screen_post WGSL material{permission_hint} to migrate it."
            ));
            remaining.push(layer);
            continue;
        };

        let param_specs = screen_effect_params(layer_name)
            .ok_or_else(|| format!("unknown legacy screen effect {layer_name:?}"))?;
        let uniforms = pack_json_parameters(
            &format!("screen effect ({layer_name})"),
            param_specs,
            layer_params,
        )?;
        if layer_name == "scanlines" && uniforms[2] > 0.0 {
            report.warnings.push(format!(
                "Legacy screen effect layer \"scanlines\" has rolling speed ({} > 0), which the static scanlines WGSL shader does not animate; it is removed. Author a custom screen_post WGSL material with uses_clock: true and a time-based row scroll offset to migrate it.",
                uniforms[2]
            ));
            remaining.push(layer);
            continue;
        }

        let digest = sha256_hex(wgsl);
        let base_id = format!("legacy-post-{}", layer_name.replace('_', "-"));
        let target_bundle = match bundle.as_mut() {
            Some(existing) => existing,
            None => bundle.insert(load_bundle_or_default(root)?),
        };
        if let Some(existing) = target_bundle.materials.iter().find(|material| {
            material.role == BundleMaterialRole::ScreenPost
                && material.sha256 == digest
                && uniforms_equal(&material.uniforms, &uniforms)
                && !material.uses_clock
                && !material.uses_pointer
                && !material.uses_rain
                && !material.reads_screen
        }) {
            let existing_id = existing.id.clone();
            converted_screen_post = true;
            report.record_converted(format!(
                "effect[{layer_name}] -> reused bundle.materials[{existing_id}]"
            ));
            continue;
        }
        if target_bundle.materials.len() >= MAX_BUNDLE_MATERIALS {
            return Err(format!(
                "Cannot add screen_post material for {layer_name:?}: bundle already has {MAX_BUNDLE_MATERIALS} materials."
            ));
        }
        let (id, wgsl_path) = allocate_material_id_and_path(target_bundle, sidecars, &base_id);
        target_bundle.materials.push(BundleMaterial {
            id: id.clone(),
            role: BundleMaterialRole::ScreenPost,
            wgsl_path: wgsl_path.clone(),
            sha256: digest.clone(),
            ping_pong_id: None,
            ping_pong_format: None,
            ping_pong_scale: None,
            read_ping_pong_id: None,
            quality_cost,
            kept_under_reduce_motion: true,
            uniforms,
            uses_clock: false,
            uses_pointer: false,
            uses_rain: false,
            reads_screen: false,
        });
        sidecars.insert(wgsl_path.clone(), wgsl.to_vec());
        report.emitted_materials.push(EmittedMaterial {
            id: id.clone(),
            role: BundleMaterialRole::ScreenPost,
            wgsl_path: wgsl_path.clone(),
            sha256: digest,
            byte_len: wgsl.len(),
        });
        converted_screen_post = true;
        report.record_converted(format!(
            "effect[{layer_name}] -> bundle.materials[{id}] ({wgsl_path})"
        ));
    }

    if let Some(updated_bundle) = bundle {
        store_bundle(root, &updated_bundle)?;
    }

    if converted_screen_post {
        report.warnings.push(
            "Converted screen_post material(s) require permissions = [\"draw_overlay\"] in seeddesk-asset.toml for Asset Repository themes; without it the daemon drops ScreenPost passes."
                .to_owned(),
        );
    }

    if remaining.is_empty() {
        root.remove("effect");
    } else {
        root.insert("effect".to_owned(), Value::Array(remaining));
    }
    Ok(())
}

fn parse_legacy_window_effect(
    transition_name: &str,
    value: &Value,
) -> Result<(LegacyWindowEffectKind, [f32; 16]), String> {
    let owner = format!("motion.{transition_name}.effect");
    let (name, params) = parse_named_params(&owner, value)?;
    let kind = LegacyWindowEffectKind::from_name(name)
        .ok_or_else(|| format!("{owner} names unknown legacy window effect {name:?}."))?;
    let values = pack_json_parameters(&owner, kind.params(), params)?;
    Ok((kind, values))
}

/// Converts legacy `motion.*.effect` across all 6 window transition slots into
/// `BundleMaterialRole::WindowEffect` bundle materials + `effect_material`
/// references, always stripping the retired `motion.*.effect` block from output.
pub(crate) fn convert_window_effects(
    root: &mut Map<String, Value>,
    sidecars: &mut BTreeMap<String, Vec<u8>>,
    report: &mut ConversionReport,
) -> Result<(), String> {
    let any_legacy = root
        .get("motion")
        .and_then(Value::as_object)
        .is_some_and(|motion| {
            MOTION_TRANSITIONS.iter().any(|slot| {
                motion
                    .get(*slot)
                    .and_then(Value::as_object)
                    .is_some_and(|transition| has_non_null(transition, "effect"))
            })
        });

    if !any_legacy {
        return Ok(());
    }

    let mut bundle: Option<ThemeBundleSpec> = None;
    let mut bundle_dirty = false;

    for transition_name in MOTION_TRANSITIONS {
        let Some(raw_effect) = root
            .get("motion")
            .and_then(Value::as_object)
            .and_then(|motion| motion.get(transition_name))
            .and_then(Value::as_object)
            .and_then(|transition| transition.get("effect"))
            .filter(|v| !v.is_null())
            .cloned()
        else {
            continue;
        };

        let (kind, values) = parse_legacy_window_effect(transition_name, &raw_effect)?;
        let has_effect_material = root
            .get("motion")
            .and_then(Value::as_object)
            .and_then(|motion| motion.get(transition_name))
            .and_then(Value::as_object)
            .is_some_and(|transition| has_non_null(transition, "effect_material"));

        if !has_effect_material {
            if is_unlit_burn(kind, values) {
                if let Some(transition) = root
                    .get_mut("motion")
                    .and_then(Value::as_object_mut)
                    .and_then(|motion| motion.get_mut(transition_name))
                    .and_then(Value::as_object_mut)
                {
                    transition.remove("effect");
                }
                report.record_converted(format!(
                    "stripped legacy motion.{transition_name}.effect (unlit burn)"
                ));
                report.warnings.push(format!(
                    "Legacy motion.{transition_name}.effect (burn) uses the plain unlit burn branch (spread/flame/smoke/shimmer/ash/brown are all 0 or omitted), which the shipped fire burn WGSL shader does not draw; it was removed because Theme no longer reads motion.*.effect. Author a custom window_effect WGSL material to migrate it."
                ));
                continue;
            }
            let (wgsl, quality_cost, uses_clock) = kind.template();
            let digest = sha256_hex(wgsl);
            let base_id = format!("legacy-window-{}", kind.name());

            let target_bundle = match bundle.as_mut() {
                Some(existing) => existing,
                None => bundle.insert(load_bundle_or_default(root)?),
            };
            let (material_id, override_uniforms) = if let Some(existing) =
                target_bundle.materials.iter_mut().find(|material| {
                    material.role == BundleMaterialRole::WindowEffect && material.sha256 == digest
                }) {
                if uses_clock && !existing.uses_clock {
                    existing.uses_clock = true;
                    bundle_dirty = true;
                }
                let override_uniforms =
                    (!uniforms_equal(&existing.uniforms, &values)).then_some(values);
                (existing.id.clone(), override_uniforms)
            } else {
                if target_bundle.materials.len() >= MAX_BUNDLE_MATERIALS {
                    return Err(format!(
                        "Cannot add window_effect material for motion.{transition_name}: bundle already has {MAX_BUNDLE_MATERIALS} materials."
                    ));
                }
                let (id, wgsl_path) =
                    allocate_material_id_and_path(target_bundle, sidecars, &base_id);
                target_bundle.materials.push(BundleMaterial {
                    id: id.clone(),
                    role: BundleMaterialRole::WindowEffect,
                    wgsl_path: wgsl_path.clone(),
                    sha256: digest.clone(),
                    ping_pong_id: None,
                    ping_pong_format: None,
                    ping_pong_scale: None,
                    read_ping_pong_id: None,
                    quality_cost,
                    kept_under_reduce_motion: false,
                    uniforms: values,
                    uses_clock,
                    uses_pointer: false,
                    uses_rain: false,
                    reads_screen: false,
                });
                bundle_dirty = true;
                sidecars.insert(wgsl_path.clone(), wgsl.to_vec());
                report.emitted_materials.push(EmittedMaterial {
                    id: id.clone(),
                    role: BundleMaterialRole::WindowEffect,
                    wgsl_path: wgsl_path.clone(),
                    sha256: digest,
                    byte_len: wgsl.len(),
                });
                (id, None)
            };

            let effect_material = EffectMaterial {
                id: MaterialName::new(&material_id)?,
                uniforms: override_uniforms,
                margin: window_effect_margin(kind, values),
                origin_uniform: kind.origin_slot(),
                hold_uniform: None,
                front: window_effect_front(kind, values, FRONT_REF_ORIGIN, FRONT_REF_SIZE),
            };
            let effect_material_val = serde_json::to_value(effect_material)
                .map_err(|error| format!("Could not serialize effect_material: {error}"))?;
            if let Some(transition) = root
                .get_mut("motion")
                .and_then(Value::as_object_mut)
                .and_then(|motion| motion.get_mut(transition_name))
                .and_then(Value::as_object_mut)
            {
                transition.insert("effect_material".to_owned(), effect_material_val);
            }
            report.record_converted(format!(
                "motion.{transition_name}.effect ({}) -> effect_material ({material_id})",
                kind.name()
            ));
        }

        if let Some(transition) = root
            .get_mut("motion")
            .and_then(Value::as_object_mut)
            .and_then(|motion| motion.get_mut(transition_name))
            .and_then(Value::as_object_mut)
        {
            transition.remove("effect");
        }
        report.record_converted(format!(
            "stripped legacy motion.{transition_name}.effect ({})",
            kind.name()
        ));
    }

    if bundle_dirty {
        if let Some(updated_bundle) = bundle {
            store_bundle(root, &updated_bundle)?;
        }
    }

    Ok(())
}
