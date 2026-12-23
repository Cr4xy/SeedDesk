//! Standalone legacy external theme converter (`seeddesk-theme-convert`).
//!
//! Upgrades legacy `theme.json` files (built-in `skins`, `icons.pointer.shapes`,
//! `reactions`, `scenes`, `particles` `prism` sprites, `living_background`,
//! `effect`, and `motion.*.effect`) into self-contained Theme Bundle 2.0 and
//! declarative JSON manifests, driven strictly by raw JSON field values (never
//! by the theme's `name`). This SeedDesk's `Theme` reads none of the legacy
//! fields, so every one is removed from the raw JSON before the result is
//! parsed; what has no declarative equivalent is reported for manual migration.

mod cli;
mod materials;
mod reaction_recipes;
mod scenes;
pub(crate) mod skin_recipes;

#[cfg(test)]
mod theme_convert_tests;

pub use cli::{main, run_cli_args};

use crate::appearance::theme::bundle::BundleMaterialRole;
use crate::appearance::theme::icons::CursorPack;
use crate::appearance::theme::particles::{
    CustomSprite, MAX_CUSTOM_SPRITES, MAX_THEME_CUSTOM_SPRITE_VERTICES,
};
use crate::appearance::theme::repository::MAX_THEME_BYTES;
use crate::appearance::theme::{readability, Theme, ORIGINAL_NAME};
use crate::appearance::Accent;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Legacy standard pointer name.
const LEGACY_STANDARD_POINTER: &str = "standard";

/// Host reactive backgrounds older themes named, which no declarative form reproduces.
const REACTIVE_BACKGROUNDS: [&str; 15] = [
    "wave_field",
    "flow_print",
    "dimensions",
    "route",
    "puppet",
    "optics",
    "contours",
    "braid",
    "strings",
    "granular",
    "growth",
    "flock",
    "inlay",
    "magnetism",
    "photogram",
];

/// Host window bends older themes named beside the transitions.
const LEGACY_WINDOW_BENDS: [&str; 3] = ["window_drag", "window_fabric", "window_concertina"];
/// Original pointer outline width used as the minimum when validating packs.
const DEFAULT_POINTER_OUTLINE: f32 = 1.25;

const MUTATOR_REACTION_EVENTS: [&str; 5] =
    ["gate_passed", "gate_failed", "merged", "question", "flaky"];

const DESKTOP_REACTION_EVENTS: [&str; 5] = [
    "device_connected",
    "device_removed",
    "screenshot",
    "volume",
    "battery_low",
];

/// Built-in declarative cursor pack reproducing the legacy `"angular"` pointer.
const ANGULAR_PACK_JSON: &str = r#"{
  "line_style": "cut",
  "roles": {
    "arrow": {
      "shapes": [
        { "kind": "path", "d": "M 0 0 L 14 14 L 6.2 12.6 L 0 20 Z" }
      ]
    }
  }
}"#;

/// Built-in declarative cursor pack reproducing the legacy `"cathedral"` pointer.
const CATHEDRAL_PACK_JSON: &str = r#"{
  "line_style": "cut",
  "roles": {
    "arrow": {
      "shapes": [
        { "kind": "path", "d": "M 0 0 L 7.4 5.6 L 13.8 12.6 L 8 13.1 L 10.8 18.2 L 9.2 22.8 L 6.2 18.8 L 4.6 14.5 L 0 19.4 L 0.4 9.8 Z" },
        { "kind": "path", "d": "M 3.5 6.8 L 6.7 9.5 L 5.2 12.1 L 2.6 9.7 Z", "cut": true }
      ]
    },
    "text": {
      "shapes": [
        { "kind": "path", "d": "M -0.9 -7 H 0.9 V 7 H -0.9 Z" },
        { "kind": "path", "d": "M -4 -8.4 L 0 -6.2 L 4 -8.4 L 0 -9.8 Z" },
        { "kind": "path", "d": "M -4 8.4 L 0 9.8 L 4 8.4 L 0 6.2 Z" },
        { "kind": "path", "d": "M 0 -2.2 L 2 0 L 0 2.2 L -2 0 Z" }
      ]
    },
    "crosshair": {
      "shapes": [
        { "kind": "path", "d": "M -10.2 0 L -6.2 -1.7 L -3.4 0 L -6.2 1.7 Z" },
        { "kind": "path", "d": "M 10.2 0 L 6.2 -1.7 L 3.4 0 L 6.2 1.7 Z" },
        { "kind": "path", "d": "M 0 -10.2 L -1.7 -6.2 L 0 -3.4 L 1.7 -6.2 Z" },
        { "kind": "path", "d": "M 0 10.2 L -1.7 6.2 L 0 3.4 L 1.7 6.2 Z" }
      ]
    },
    "double_arrow": {
      "shapes": [
        { "kind": "path", "d": "M -11.2 0 L -5 -5.6 L -6 -1.6 H -2.8 L 0 -3.6 L 2.8 -1.6 H 6 L 5 -5.6 L 11.2 0 L 5 5.6 L 6 1.6 H 2.8 L 0 3.6 L -2.8 1.6 H -6 L -5 5.6 Z" },
        { "kind": "path", "d": "M 0 -1.4 L 1.4 0 L 0 1.4 L -1.4 0 Z", "cut": true }
      ]
    }
  }
}"#;

/// Declarative custom particle sprite reproducing the legacy `"prism"` sprite.
const PRISM_SPRITE_JSON: &str = r#"{
  "shapes": [
    { "kind": "polygon", "points": [[0.0, -0.96], [0.768, 0.0], [0.0, 0.96], [-0.768, 0.0]] },
    { "kind": "polygon", "points": [[0.0, 0.0], [-0.768, 0.0], [0.0, -0.96]], "tone": "highlight", "opacity": 0.43 },
    { "kind": "polygon", "points": [[0.0, 0.0], [0.768, 0.0], [0.0, 0.96]], "tone": "shade", "opacity": 0.89 },
    { "kind": "circle", "center": [-0.14, -0.22], "radius": 0.27, "tone": "highlight", "opacity": 0.27 },
    { "kind": "circle", "center": [-0.14, -0.22], "radius": 0.21, "tone": "highlight", "opacity": 0.43 },
    { "kind": "circle", "center": [-0.14, -0.22], "radius": 0.15, "tone": "highlight", "opacity": 0.79 },
    { "kind": "circle", "center": [-0.14, -0.22], "radius": 0.09, "tone": "highlight", "opacity": 0.6 },
    { "kind": "polygon", "points": [[0.0, -0.96], [0.768, 0.0], [0.0, 0.96], [-0.768, 0.0], [0.0, -0.96], [0.0, -0.672], [-0.537, 0.0], [0.0, 0.672], [0.537, 0.0], [0.0, -0.672]], "tone": "rim", "opacity": 0.12 },
    { "kind": "polygon", "points": [[0.0, -0.96], [0.768, 0.0], [0.0, 0.96], [-0.768, 0.0], [0.0, -0.96], [0.0, -0.736], [-0.589, 0.0], [0.0, 0.736], [0.589, 0.0], [0.0, -0.736]], "tone": "rim", "opacity": 0.29 },
    { "kind": "polygon", "points": [[0.0, -0.96], [0.768, 0.0], [0.0, 0.96], [-0.768, 0.0], [0.0, -0.96], [0.0, -0.8], [-0.64, 0.0], [0.0, 0.8], [0.64, 0.0], [0.0, -0.8]], "tone": "rim", "opacity": 0.41 },
    { "kind": "polygon", "points": [[0.0, -0.96], [0.768, 0.0], [0.0, 0.96], [-0.768, 0.0], [0.0, -0.96], [0.0, -0.864], [-0.691, 0.0], [0.0, 0.864], [0.691, 0.0], [0.0, -0.864]], "tone": "rim", "opacity": 0.32 }
  ],
  "tumble_shade": true
}"#;

/// One `.wgsl` bundle material emitted during conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmittedMaterial {
    pub id: String,
    pub role: BundleMaterialRole,
    pub wgsl_path: String,
    pub sha256: String,
    pub byte_len: usize,
}

/// Structured report of every conversion, emitted sidecar material, and
/// manual-migration note produced by [`convert_legacy_theme`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversionReport {
    /// Human-readable description of every field converted or stripped.
    pub converted: Vec<String>,
    /// Total number of fields converted or stripped (`0` indicates a no-op).
    pub converted_count: usize,
    /// Emitted `.wgsl` sidecar materials with bundle-relative paths and SHA-256
    /// digests.
    pub emitted_materials: Vec<EmittedMaterial>,
    /// Warnings and manual-migration notes for features that require custom
    /// WGSL or a custom Phase 3 World-VM WASM module.
    pub warnings: Vec<String>,
    /// `true` when compact JSON formatting was required to fit inside
    /// `MAX_THEME_BYTES` (512 KiB).
    pub used_compact_json: bool,
}

impl ConversionReport {
    pub(crate) fn record_converted(&mut self, entry: String) {
        self.converted.push(entry);
        self.converted_count += 1;
    }
}

/// Self-validated output of [`convert_legacy_theme`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertedTheme {
    pub theme_json: String,
    pub sidecar_files: BTreeMap<String, Vec<u8>>,
    pub report: ConversionReport,
}

/// Upgrades a legacy external `theme.json` byte slice into a self-contained
/// Theme Bundle 2.0 + declarative JSON manifest.
///
/// The conversion is pure, deterministic, bounded by [`MAX_THEME_BYTES`]
/// (512 KiB), driven strictly by raw JSON field values (never by `theme.name`),
/// and self-validated through [`Theme::parse`], [`Theme::validate`], and
/// high-contrast readability checks before returning `Ok`.
pub fn convert_legacy_theme(input_bytes: &[u8]) -> Result<ConvertedTheme, String> {
    if input_bytes.len() > MAX_THEME_BYTES {
        return Err(format!(
            "The input theme is {} bytes, exceeding the 512 KiB ({MAX_THEME_BYTES} byte) limit.",
            input_bytes.len()
        ));
    }
    let input_text = std::str::from_utf8(input_bytes)
        .map_err(|error| format!("The input theme is not valid UTF-8: {error}"))?;
    let parsed_value: Value = serde_json::from_str(input_text)
        .map_err(|error| format!("The theme file could not be read: {error}"))?;
    let Value::Object(mut root) = parsed_value else {
        return Err("The theme file could not be read: expected a JSON object.".to_owned());
    };
    if root.get("name").and_then(Value::as_str) == Some(ORIGINAL_NAME) {
        return Err(
            "Original cannot be converted; Original stays embedded and unchanged.".to_owned(),
        );
    }

    let mut sidecar_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut report = ConversionReport::default();

    collect_manual_migration_warnings(&root, &mut report);
    strip_unconvertible(&mut root, &mut report);
    convert_skins(&mut root, &mut report)?;
    convert_pointer_pack(&mut root, &mut report)?;
    convert_reactions(&mut root, &mut report);
    convert_scenes(&mut root, &mut report)?;
    convert_particles(&mut root, &mut report)?;
    materials::convert_living_background(&mut root, &mut sidecar_files, &mut report)?;
    materials::convert_screen_effect(&mut root, &mut sidecar_files, &mut report)?;
    materials::convert_window_effects(&mut root, &mut sidecar_files, &mut report)?;
    retire_converted(&mut root, &mut report);

    let candidate_json = serde_json::to_string(&Value::Object(root))
        .map_err(|error| format!("Could not serialize converted theme JSON: {error}"))?;

    // Post-conversion self-validation: parse, validate, and run readability on
    // the converted output before emitting.
    let parsed = Theme::parse(&candidate_json)?;
    parsed
        .validate()
        .map_err(|error| format!("Converted theme failed Theme::validate self-check: {error}"))?;

    let (theme_json, used_compact_json) = serialize_within_limit(&parsed)?;
    report.used_compact_json = used_compact_json;

    // Verify the final formatted string parses and validates cleanly.
    let reparsed = Theme::parse(&theme_json)
        .map_err(|error| format!("Converted theme failed Theme::parse self-check: {error}"))?;
    reparsed
        .validate()
        .map_err(|error| format!("Converted theme failed Theme::validate self-check: {error}"))?;

    let resolved = reparsed.resolved(Accent::ORIGINAL);
    let mut problems = readability::unmeasurable(&resolved);
    problems.extend(readability::high_contrast_problems(&resolved));
    if !problems.is_empty() {
        return Err(format!(
            "Converted theme failed readability checks:\n{}",
            problems.into_iter().take(16).collect::<Vec<_>>().join("\n")
        ));
    }

    Ok(ConvertedTheme {
        theme_json,
        sidecar_files,
        report,
    })
}

fn serialize_within_limit(theme: &Theme) -> Result<(String, bool), String> {
    let mut pretty = serde_json::to_string_pretty(theme)
        .map_err(|error| format!("Could not serialize converted theme: {error}"))?;
    pretty.push('\n');
    if pretty.len() <= MAX_THEME_BYTES {
        return Ok((pretty, false));
    }
    let mut compact = serde_json::to_string(theme)
        .map_err(|error| format!("Could not serialize converted theme compactly: {error}"))?;
    compact.push('\n');
    if compact.len() <= MAX_THEME_BYTES {
        return Ok((compact, true));
    }
    Err(format!(
        "Converted theme is {} bytes even when compact, exceeding the 512 KiB ({MAX_THEME_BYTES} byte) limit.",
        compact.len()
    ))
}

fn has_non_null(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key).is_some_and(|value| !value.is_null())
}

fn convert_skins(
    root: &mut Map<String, Value>,
    report: &mut ConversionReport,
) -> Result<(), String> {
    let Some(skins_snapshot) = root.get("skins").and_then(Value::as_object).cloned() else {
        return Ok(());
    };

    for &(kind_name, allowed_variants) in skin_recipes::LEGACY_SKIN_KINDS {
        let variant = skins_snapshot
            .get(kind_name)
            .and_then(Value::as_str)
            .and_then(|named| {
                allowed_variants
                    .iter()
                    .copied()
                    .find(|&known| known == named)
            })
            .unwrap_or(skin_recipes::STANDARD);
        if variant == skin_recipes::STANDARD {
            continue;
        }
        if skin_recipes::is_protected_skin_kind(kind_name) {
            report.warnings.push(format!(
                "skins.{kind_name} ({variant}) is a protected control that SeedDesk always draws itself; no skin_recipes entry can be emitted."
            ));
            continue;
        }
        let already_authored = root
            .get("skin_recipes")
            .and_then(Value::as_object)
            .is_some_and(|recipes| has_non_null(recipes, kind_name));
        if !already_authored {
            let recipe_val = skin_recipes::built_in_skin_recipe_json(kind_name, variant)
                .ok_or_else(|| {
                    format!(
                        "Internal error: missing built-in skin recipe for {kind_name} ({variant})."
                    )
                })?;
            let recipes_obj = match root.get_mut("skin_recipes").and_then(Value::as_object_mut) {
                Some(existing) => existing,
                None => {
                    root.insert("skin_recipes".to_owned(), Value::Object(Map::new()));
                    root.get_mut("skin_recipes")
                        .and_then(Value::as_object_mut)
                        .expect("skin_recipes just inserted")
                }
            };
            recipes_obj.insert(kind_name.to_owned(), recipe_val);
            report.record_converted(format!(
                "skins.{kind_name} ({variant}) -> skin_recipes.{kind_name}"
            ));
        }
    }
    Ok(())
}

fn convert_pointer_pack(
    root: &mut Map<String, Value>,
    report: &mut ConversionReport,
) -> Result<(), String> {
    let Some(pointer) = root
        .get_mut("icons")
        .and_then(Value::as_object_mut)
        .and_then(|icons| icons.get_mut("pointer"))
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    let Some(shapes) = pointer
        .get("shapes")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(());
    };
    let known_pack = match shapes.as_str() {
        "angular" => Some(ANGULAR_PACK_JSON),
        "cathedral" => Some(CATHEDRAL_PACK_JSON),
        _ => None,
    };
    let outline = pointer
        .get("outline")
        .and_then(Value::as_f64)
        .map_or(DEFAULT_POINTER_OUTLINE, |value| value as f32);

    if !has_non_null(pointer, "pack") {
        if let Some(pack_json) = known_pack {
            let pack: CursorPack = serde_json::from_str(pack_json)
                .map_err(|error| format!("Internal error parsing built-in cursor pack: {error}"))?;
            pack.validate_with_outline(outline.max(DEFAULT_POINTER_OUTLINE))?;
            let pack_val = serde_json::to_value(&pack)
                .map_err(|error| format!("Internal error serializing cursor pack: {error}"))?;
            pointer.insert("pack".to_owned(), pack_val);
            report.record_converted(format!(
                "icons.pointer.shapes ({shapes}) -> icons.pointer.pack"
            ));
        } else if shapes != LEGACY_STANDARD_POINTER {
            report.warnings.push(format!(
                "Unknown legacy icons.pointer.shapes {shapes:?} has no built-in CursorPack equivalent; the standard pointer is drawn instead."
            ));
        }
    }
    Ok(())
}

fn convert_reactions(root: &mut Map<String, Value>, report: &mut ConversionReport) {
    let Some(reactions) = root.get_mut("reactions").and_then(Value::as_object_mut) else {
        return;
    };

    if let Some(notification) = reactions
        .get_mut("notification")
        .and_then(Value::as_object_mut)
    {
        let style = notification
            .get("style")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if !has_non_null(notification, "recipe") {
            match style.as_deref() {
                Some(style_name) => {
                    if let Some(recipe) = reaction_recipes::built_in_notification_recipe(style_name)
                    {
                        notification.insert("recipe".to_owned(), recipe);
                        report.record_converted(format!(
                            "reactions.notification.style ({style_name}) -> reactions.notification.recipe"
                        ));
                    } else {
                        report.warnings.push(
                            "reactions.notification names an unknown style without a recipe; cannot auto-convert."
                                .to_owned(),
                        );
                    }
                }
                None => {
                    report.warnings.push(
                        "reactions.notification names an unknown style without a recipe; cannot auto-convert."
                            .to_owned(),
                    );
                }
            }
        }
    }

    if let Some(mutator) = reactions.get_mut("mutator").and_then(Value::as_object_mut) {
        for event in MUTATOR_REACTION_EVENTS {
            if let Some(reaction) = mutator.get_mut(event).and_then(Value::as_object_mut) {
                convert_one_reaction("mutator", event, reaction, report);
            }
        }
    }

    if let Some(desktop) = reactions.get_mut("desktop").and_then(Value::as_object_mut) {
        for event in DESKTOP_REACTION_EVENTS {
            if let Some(reaction) = desktop.get_mut(event).and_then(Value::as_object_mut) {
                convert_one_reaction("desktop", event, reaction, report);
            }
        }
    }
}

fn convert_one_reaction(
    part: &str,
    event: &str,
    reaction: &mut Map<String, Value>,
    report: &mut ConversionReport,
) {
    let act = reaction
        .get("act")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if !has_non_null(reaction, "recipe") {
        match act.as_deref() {
            Some(act_name) => {
                if let Some(recipe) = reaction_recipes::built_in_reaction_recipe(act_name) {
                    reaction.insert("recipe".to_owned(), recipe);
                    report.record_converted(format!(
                        "reactions.{part}.{event}.act ({act_name}) -> reactions.{part}.{event}.recipe"
                    ));
                } else {
                    report.warnings.push(format!(
                        "reactions.{part}.{event} names an unknown act without a recipe; cannot auto-convert."
                    ));
                }
            }
            None => {
                report.warnings.push(format!(
                    "reactions.{part}.{event} names an unknown act without a recipe; cannot auto-convert."
                ));
            }
        }
    }
}

fn convert_scenes(
    root: &mut Map<String, Value>,
    report: &mut ConversionReport,
) -> Result<(), String> {
    let Some(scenes_obj) = root.get_mut("scenes").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    for moment in scenes::SCENE_MOMENTS {
        let Some(scene) = scenes_obj.get_mut(moment).and_then(Value::as_object_mut) else {
            continue;
        };
        let name = scene.get("name").and_then(Value::as_str).map(str::to_owned);
        if !has_non_null(scene, "timeline") {
            match name.as_deref().and_then(scenes::built_in_scene_timeline) {
                Some(timeline) => {
                    let timeline_val = serde_json::to_value(&timeline).map_err(|error| {
                        format!("Internal error serializing scene timeline: {error}")
                    })?;
                    scene.insert("timeline".to_owned(), timeline_val);
                    report.record_converted(format!(
                        "scenes.{moment}.name ({}) -> scenes.{moment}.timeline",
                        name.as_deref().unwrap_or("")
                    ));
                }
                None => {
                    report.warnings.push(format!(
                        "scenes.{moment} names an unknown scene without a timeline; cannot auto-convert."
                    ));
                }
            }
        }
    }
    Ok(())
}

fn prism_custom_sprite() -> Result<CustomSprite, String> {
    let sprite: CustomSprite = serde_json::from_str(PRISM_SPRITE_JSON)
        .map_err(|error| format!("Internal error parsing built-in prism sprite: {error}"))?;
    sprite.validate()?;
    Ok(sprite)
}

fn allocate_sprite_key(sprites: &BTreeMap<String, CustomSprite>, desired: &CustomSprite) -> String {
    if let Some((existing_key, _)) = sprites.iter().find(|(_, existing)| *existing == desired) {
        return existing_key.clone();
    }
    if !sprites.contains_key("prism") {
        return "prism".to_owned();
    }
    let mut suffix = 2_u32;
    loop {
        let key = format!("legacy-prism-{suffix}");
        if !sprites.contains_key(&key) {
            return key;
        }
        suffix += 1;
    }
}

fn convert_particles(
    root: &mut Map<String, Value>,
    report: &mut ConversionReport,
) -> Result<(), String> {
    let Some(particles) = root.get_mut("particles").and_then(Value::as_object_mut) else {
        return Ok(());
    };

    let mut event_keys: Vec<String> = particles
        .keys()
        .filter(|key| key.as_str() != "sprites")
        .cloned()
        .collect();
    event_keys.sort();

    let needs_prism_sprite = event_keys.iter().any(|event| {
        particles
            .get(event)
            .and_then(Value::as_array)
            .is_some_and(|emitters| {
                emitters.iter().any(|emitter| {
                    emitter.as_object().is_some_and(|obj| {
                        obj.get("sprite").and_then(Value::as_str) == Some("prism")
                            && !has_non_null(obj, "custom_sprite")
                    })
                })
            })
    });

    if needs_prism_sprite {
        let mut sprites: BTreeMap<String, CustomSprite> = match particles.get("sprites") {
            Some(value) if !value.is_null() => serde_json::from_value(value.clone())
                .map_err(|error| format!("Could not read particles.sprites: {error}"))?,
            _ => BTreeMap::new(),
        };
        let prism = prism_custom_sprite()?;
        let key = allocate_sprite_key(&sprites, &prism);
        if !sprites.contains_key(&key) {
            if sprites.len() >= MAX_CUSTOM_SPRITES {
                return Err(format!(
                    "Cannot add declarative prism custom sprite: particles.sprites already holds {MAX_CUSTOM_SPRITES} sprites."
                ));
            }
            let current_vertices: usize = sprites
                .values()
                .map(|sprite| sprite.expanded_vertex_count().unwrap_or(0))
                .sum();
            let added_vertices = prism.expanded_vertex_count()?;
            if current_vertices.saturating_add(added_vertices) > MAX_THEME_CUSTOM_SPRITE_VERTICES {
                return Err(format!(
                    "Cannot add declarative prism custom sprite: theme vertex budget ({MAX_THEME_CUSTOM_SPRITE_VERTICES}) would be exceeded."
                ));
            }
            sprites.insert(key.clone(), prism);
            let sprites_val = serde_json::to_value(&sprites)
                .map_err(|error| format!("Could not serialize particles.sprites: {error}"))?;
            particles.insert("sprites".to_owned(), sprites_val);
            report.record_converted(format!(
                "particles.sprites.{key} emitted for prism emitters"
            ));
        }

        for event in &event_keys {
            if let Some(emitters) = particles.get_mut(event).and_then(Value::as_array_mut) {
                for (index, emitter) in emitters.iter_mut().enumerate() {
                    if let Some(obj) = emitter.as_object_mut() {
                        if obj.get("sprite").and_then(Value::as_str) == Some("prism")
                            && !has_non_null(obj, "custom_sprite")
                        {
                            obj.insert("custom_sprite".to_owned(), Value::String(key.clone()));
                            report.record_converted(format!(
                                "particles.{event}[{index}].sprite (prism) -> custom_sprite ({key})"
                            ));
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

/// Emits clear manual-migration notes for Phase 3 reactive / host-driven
/// features that cannot be auto-converted without a custom WASM module.
fn collect_manual_migration_warnings(root: &Map<String, Value>, report: &mut ConversionReport) {
    for field in REACTIVE_BACKGROUNDS {
        if has_non_null(root, field) {
            report.warnings.push(format!(
                "Field {field:?} is a host reactive background that cannot be auto-converted; replace it with a custom Theme Bundle 2.0 World-VM WebAssembly module to make the theme fully self-contained."
            ));
        }
    }
    if has_non_null(root, "kinegram") {
        report.warnings.push(
            "Field \"kinegram\" is a host reactive title-bar print that cannot be auto-converted; replace it with a custom Theme Bundle 2.0 WebAssembly module."
                .to_owned(),
        );
    }
    if root
        .get("reactions")
        .and_then(Value::as_object)
        .is_some_and(|reactions| has_non_null(reactions, "mechanism"))
    {
        report.warnings.push(
            "Field \"reactions.mechanism\" is a host linked-control gear train that cannot be auto-converted; replace it with a custom Theme Bundle 2.0 WebAssembly module."
                .to_owned(),
        );
    }
    if let Some(motion) = root.get("motion").and_then(Value::as_object) {
        if has_non_null(motion, "window_drag") {
            report.warnings.push(
                "Field \"motion.window_drag\" is a host drag-wobble window deformation that cannot be auto-converted; replace it with a custom Theme Bundle 2.0 World-VM WebAssembly module exporting eval_window_lattice."
                    .to_owned(),
            );
        }
        if has_non_null(motion, "window_fabric") {
            report.warnings.push(
                "Field \"motion.window_fabric\" is a host window-deformation physics simulation that cannot be auto-converted."
                    .to_owned(),
            );
        }
        if has_non_null(motion, "window_concertina") {
            report.warnings.push(
                "Field \"motion.window_concertina\" is a host contact-folding window simulation that cannot be auto-converted."
                    .to_owned(),
            );
        }
        for (slot, transition) in motion {
            if transition
                .as_object()
                .is_some_and(|transition| has_non_null(transition, "deform"))
            {
                report.warnings.push(format!(
                    "Field \"motion.{slot}.deform\" is a host window-deformation lattice that cannot be auto-converted; replace it with a custom Theme Bundle 2.0 World-VM WebAssembly module exporting eval_window_lattice."
                ));
            }
        }
    }
    if root
        .get("bundle")
        .and_then(Value::as_object)
        .and_then(|bundle| bundle.get("wasm"))
        .and_then(Value::as_object)
        .and_then(|wasm| wasm.get("origin"))
        .and_then(Value::as_object)
        .and_then(|origin| origin.get("kind"))
        .and_then(Value::as_str)
        == Some("built_in")
    {
        report.warnings.push(
            "bundle.wasm.origin is \"built_in\", which is accepted only for themes compiled into SeedDesk; external/Asset Repository themes must use \"hermetic_source_build\" or \"precompiled_with_approval\"."
                .to_owned(),
        );
    }
}

/// Removes the legacy fields no declarative form reproduces, after
/// [`collect_manual_migration_warnings`] has named each for manual migration: the host reactive
/// backgrounds, the kinegram, the bar's gear train and the old window bends.
fn strip_unconvertible(root: &mut Map<String, Value>, report: &mut ConversionReport) {
    for field in REACTIVE_BACKGROUNDS.into_iter().chain(["kinegram"]) {
        if root.remove(field).is_some() {
            report.record_converted(format!("removed legacy {field}"));
        }
    }
    if let Some(reactions) = root.get_mut("reactions").and_then(Value::as_object_mut) {
        if reactions.remove("mechanism").is_some() {
            report.record_converted("removed legacy reactions.mechanism".to_owned());
        }
    }
    if let Some(motion) = root.get_mut("motion").and_then(Value::as_object_mut) {
        for field in LEGACY_WINDOW_BENDS {
            if motion.remove(field).is_some() {
                report.record_converted(format!("removed legacy motion.{field}"));
            }
        }
        for (slot, transition) in motion.iter_mut() {
            if let Some(transition) = transition.as_object_mut() {
                if transition.remove("deform").is_some() {
                    report.record_converted(format!("removed legacy motion.{slot}.deform"));
                }
                if let Some(flourish) = transition.remove("flourish") {
                    let name = flourish.as_str().unwrap_or("");
                    report.record_converted(format!(
                        "removed legacy motion.{slot}.flourish ({name})"
                    ));
                    report.warnings.push(format!(
                        "Legacy motion.{slot}.flourish ({name}) was removed: SeedDesk no longer \
                         draws shell flourishes. Draw it in the transition's window_effect WGSL \
                         material, or as particles, to keep it."
                    ));
                }
            }
        }
    }
}

/// Removes every remaining legacy field once its declarative or bundle form has been written:
/// `skins`, `icons.pointer.shapes`, the reactions' `style` and `act`, the scenes' `name`, the
/// `prism` sprite's name, and whatever of `effect` and `living_background` could not be turned
/// into bundle materials. A reaction or scene that gained no recipe or timeline is left out,
/// as this SeedDesk draws nothing else.
fn retire_converted(root: &mut Map<String, Value>, report: &mut ConversionReport) {
    if let Some(skins) = root.remove("skins") {
        if skins.as_object().is_some_and(|skins| !skins.is_empty()) {
            report.record_converted("stripped legacy skins".to_owned());
        }
    }
    if let Some(pointer) = root
        .get_mut("icons")
        .and_then(Value::as_object_mut)
        .and_then(|icons| icons.get_mut("pointer"))
        .and_then(Value::as_object_mut)
    {
        if let Some(shapes) = pointer.remove("shapes") {
            let name = shapes.as_str().unwrap_or("");
            if name != LEGACY_STANDARD_POINTER {
                report.record_converted(format!("stripped legacy icons.pointer.shapes ({name})"));
            }
        }
    }
    if let Some(reactions) = root.get_mut("reactions").and_then(Value::as_object_mut) {
        if let Some(notification) = reactions
            .get_mut("notification")
            .and_then(Value::as_object_mut)
        {
            if let Some(style) = notification.remove("style") {
                let name = style.as_str().unwrap_or("");
                report.record_converted(format!(
                    "stripped legacy reactions.notification.style ({name})"
                ));
            }
            if !has_non_null(notification, "recipe") {
                reactions.remove("notification");
                report.warnings.push(
                    "reactions.notification was left out: it has no recipe to draw.".to_owned(),
                );
            }
        }
        for part in ["mutator", "desktop"] {
            let Some(events) = reactions.get_mut(part).and_then(Value::as_object_mut) else {
                continue;
            };
            let mut drawless = Vec::new();
            for (event, reaction) in events.iter_mut() {
                let Some(reaction) = reaction.as_object_mut() else {
                    continue;
                };
                if let Some(act) = reaction.remove("act") {
                    let name = act.as_str().unwrap_or("");
                    report.record_converted(format!(
                        "stripped legacy reactions.{part}.{event}.act ({name})"
                    ));
                }
                if !has_non_null(reaction, "recipe") {
                    drawless.push(event.clone());
                }
            }
            for event in drawless {
                events.remove(&event);
                report.warnings.push(format!(
                    "reactions.{part}.{event} was left out: it has no recipe to draw."
                ));
            }
        }
    }
    if let Some(scenes_obj) = root.get_mut("scenes").and_then(Value::as_object_mut) {
        let mut drawless = Vec::new();
        for (moment, scene) in scenes_obj.iter_mut() {
            let Some(scene) = scene.as_object_mut() else {
                continue;
            };
            if let Some(name) = scene.remove("name") {
                let name = name.as_str().unwrap_or("");
                report.record_converted(format!("stripped legacy scenes.{moment}.name ({name})"));
            }
            if !has_non_null(scene, "timeline") {
                drawless.push(moment.clone());
            }
        }
        for moment in drawless {
            scenes_obj.remove(&moment);
            report.warnings.push(format!(
                "scenes.{moment} was left out: it has no timeline to play."
            ));
        }
    }
    if let Some(particles) = root.get_mut("particles").and_then(Value::as_object_mut) {
        for (event, emitters) in particles.iter_mut() {
            let Some(emitters) = emitters.as_array_mut() else {
                continue;
            };
            for (index, emitter) in emitters.iter_mut().enumerate() {
                let Some(emitter) = emitter.as_object_mut() else {
                    continue;
                };
                if emitter.get("sprite").and_then(Value::as_str) == Some("prism")
                    && has_non_null(emitter, "custom_sprite")
                {
                    emitter.insert("sprite".to_owned(), Value::String("dot".to_owned()));
                    report.record_converted(format!(
                        "stripped legacy particles.{event}[{index}].sprite (prism) -> dot"
                    ));
                }
            }
        }
    }
    for field in ["effect", "living_background"] {
        match root.remove(field) {
            Some(Value::Null) | None => {}
            Some(_) => report.warnings.push(format!(
                "Legacy {field} could not be converted into Theme Bundle 2.0 materials and was removed; author a custom bundle material to restore it."
            )),
        }
    }
    if let Some(motion) = root.get_mut("motion").and_then(Value::as_object_mut) {
        for (slot, transition) in motion.iter_mut() {
            if let Some(transition) = transition.as_object_mut() {
                if let Some(effect) = transition.remove("effect") {
                    if !effect.is_null() {
                        report.record_converted(format!("stripped legacy motion.{slot}.effect"));
                    }
                }
            }
        }
    }
}
