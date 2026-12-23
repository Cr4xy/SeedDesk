//! Unit tests for the legacy external theme converter (`theme_convert`).
//!
//! All legacy fixtures are built and inspected as raw `serde_json::Value` so
//! `theme_convert` and its tests stay decoupled from legacy `Theme` structs.

use super::*;
use crate::appearance::skin::recipe::SkinRecipe;
use crate::appearance::skin::Kind;
use crate::appearance::theme::bundle::{
    BundleAccentFrame, BundleAccentPlinth, BundleAccentSpec, BundleAsset, BundleAssetKind,
    BundleBackgroundImage, BundleFonts, BundleMaterial, BundleMaterialRole, BundleWasmModule,
    ThemeBundleSpec, WasmDecorationLayer, WasmOriginPolicy, BUNDLE_SCHEMA,
};
use crate::appearance::theme::bundle_assets::sha256_hex;
use crate::appearance::theme::icons::CursorPack;
use crate::appearance::theme::particles::CustomSprite;
use crate::appearance::theme::published::Published;
use crate::appearance::theme::reactions::MutatorEvent;
use crate::appearance::theme::repository::{self, MAX_THEME_BYTES};
use crate::appearance::theme::scenes::Moment;
use crate::appearance::theme::{readability, Color, Theme, SHIPPED};
use crate::appearance::Accent;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nonce = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "seeddesk-theme-convert-{prefix}-{}-{nonce}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn original_json(name: &str, label: &str) -> Value {
    let mut val = serde_json::to_value(Theme::original()).expect("serialize original theme");
    val["name"] = json!(name);
    val["label"] = json!(label);
    val
}

fn legacy_living_bg_json(name: &str) -> Value {
    let parameters = match name {
        "starfield" => json!({
            "density": 0.25,
            "speed": 12.0,
            "twinkle": 0.5,
            "star": "#dceeff",
            "nebula": "#243b6b",
            "nebula_strength": 0.2,
            "horizon": 0.2,
        }),
        "desk_light" => json!({
            "light": "#fff2d6",
            "strength": 0.22,
            "shade": 0.14,
            "lamp": "#ffd68a",
            "streaks": 0.25,
            "grain": 0.04,
        }),
        "lava" => json!({
            "blob": "#c84824",
            "glow": "#ff8c38",
            "size": 0.11,
            "speed": 0.8,
            "beams": 0.12,
            "shag": 0.05,
        }),
        "lagoon" => json!({
            "sky": "#3e7ca8",
            "haze": "#c8a98a",
            "sun": "#f4d08c",
            "speed": 0.6,
        }),
        "kintsugi" => json!({
            "gold": "#d4a843",
            "amber": "#8b5a2b",
            "scale": 3.5,
            "vein": 0.02,
            "sheen": 0.18,
            "dust": 0.25,
            "speed": 0.6,
        }),
        "vitrail" => json!({
            "sapphire": "#1b3a78",
            "ruby": "#8f1d38",
            "emerald": "#1c6b4a",
            "glow": 0.24,
            "speed": 0.5,
        }),
        other => panic!("unexpected living_background fixture {other:?}"),
    };
    json!({ "name": name, "parameters": parameters })
}

fn legacy_screen_effect_json(name: &str) -> Value {
    let parameters = match name {
        "scanlines" => json!({ "strength": 0.15, "period": 4.0, "speed": 0.0 }),
        "vignette" => json!({
            "strength": 0.18,
            "radius": 0.55,
            "softness": 0.45,
            "colour": "#000000",
        }),
        "cathedral" => json!({
            "strength": 0.08,
            "arch": 0.30,
            "filigree": 0.16,
            "shadow": "#040712",
            "gold": "#b88a2e",
        }),
        "grain" => json!({ "strength": 0.06, "size": 2, "speed": 0.0 }),
        other => panic!("unexpected screen effect fixture {other:?}"),
    };
    json!({ "name": name, "parameters": parameters })
}

fn legacy_window_effect_json(name: &str) -> Value {
    let parameters = match name {
        "burn" => json!({
            "ember": "#f07828",
            "scorch": "#231610",
            "edge": 0.14,
            "grain": 36.0,
            "spread": 0.8,
            "flame": 0.6,
            "smoke": 0.4,
            "shimmer": 1.5,
            "ash": 0.5,
            "brown": 0.5,
        }),
        "wipe" => json!({
            "direction": 1,
            "edge": "#d8a860",
            "glow": 0.4,
            "width": 32.0,
            "shade": 0.25,
        }),
        "hologram" => json!({
            "tint": "#60d8ff",
            "bands": 12.0,
            "strength": 0.45,
            "edge": 24.0,
        }),
        "slices" => json!({
            "height": 18.0,
            "spread": 0.35,
            "glow": "#80c8ff",
            "fringe": 12.0,
        }),
        "glitch" => json!({
            "width": 32.0,
            "height": 12.0,
            "tint": "#68e0c8",
            "jitter": 0.4,
        }),
        "materialise" => json!({
            "glow": "#90e0ff",
            "grain": 14.0,
            "edge": 0.15,
        }),
        "fold" => json!({
            "across": 3,
            "down": 2,
            "shade": 0.25,
            "crease": "#241d15",
        }),
        "prism" => json!({
            "sapphire": "#1b3a78",
            "ruby": "#8f1d38",
            "gold": "#d4a843",
            "shard": 44.0,
            "dispersion": 6.0,
            "lead": 2.5,
            "glint": 0.6,
            "spread": 0.5,
        }),
        other => panic!("unexpected window effect fixture {other:?}"),
    };
    json!({ "name": name, "parameters": parameters })
}

fn minimal_emitter_json(sprite: &str) -> Value {
    json!({
        "sprite": sprite,
        "burst": 4,
        "life_ms": [400, 800],
        "speed": [20.0, 60.0],
        "direction": -90.0,
        "spread": 60.0,
        "gravity": [0.0, 20.0],
        "drag": 0.5,
        "size": [6.0, 2.0],
        "colours": ["#78beff"],
        "fade": [0.1, 0.2],
    })
}

fn sample_reaction_json(act: &str) -> Value {
    json!({
        "act": act,
        "duration_ms": 600,
        "colours": ["#5ab4ff", "#ffbe5a"],
    })
}

fn sample_personality_json(style: &str) -> Value {
    json!({
        "style": style,
        "duration_ms": 700,
        "colours": ["#64c8ff", "#ffd278"],
    })
}

fn reveal_json(duration_ms: u32, effect: Option<Value>, deform: Option<Value>) -> Value {
    let mut obj = json!({
        "duration_ms": duration_ms,
        "easing": "linear",
        "opacity": 0.0,
        "scale": 1.0,
        "offset": [0.0, 0.0],
    });
    if let Some(effect) = effect {
        obj["effect"] = effect;
    }
    if let Some(deform) = deform {
        obj["deform"] = deform;
    }
    obj
}

fn minimise_json(effect: Option<Value>, deform: Option<Value>) -> Value {
    let mut obj = json!({
        "duration_ms": 260,
        "easing": "smoothstep",
        "opacity": 0.0,
        "scale": 0.6,
        "toward_button": 0.8,
    });
    if let Some(effect) = effect {
        obj["effect"] = effect;
    }
    if let Some(deform) = deform {
        obj["deform"] = deform;
    }
    obj
}

fn morph_json(effect: Option<Value>, deform: Option<Value>) -> Value {
    let mut obj = json!({
        "duration_ms": 240,
        "easing": "ease_out_quad",
        "hold_ms": 60,
        "opacity": 0.9,
        "scale": 1.0,
        "offset": [0.0, 0.0],
        "anchor": [0.5, 0.5],
    });
    if let Some(effect) = effect {
        obj["effect"] = effect;
    }
    if let Some(deform) = deform {
        obj["deform"] = deform;
    }
    obj
}

fn synthetic_kinegram_json() -> Value {
    json!({
        "pitch": 12,
        "poses": 4,
        "colours": [
            "#101010", "#202020", "#303030", "#404040",
            "#505050", "#606060", "#707070", "#808080"
        ],
        "layers": [
            {
                "ink": 1,
                "poses": [
                    [[10, 10], [40, 10], [25, 40]],
                    [[14, 10], [44, 10], [29, 40]],
                    [[18, 10], [48, 10], [33, 40]],
                    [[22, 10], [52, 10], [37, 40]]
                ]
            }
        ]
    })
}

fn synthetic_mechanism_json() -> Value {
    json!({
        "teeth": [10, 12, 14],
        "flywheel_teeth": 16,
        "inertia": 1.0,
        "backlash": 0.2,
        "drag": 2.0,
        "drive": 18.0,
        "colours": ["#111111", "#888888", "#ccaa44", "#ffffff"],
        "gain": 0.08,
        "resonance_hz": 520,
    })
}

fn assert_converted_valid_and_readable(
    converted: &ConvertedTheme,
    check_repository: bool,
) -> Theme {
    assert!(
        converted.theme_json.len() <= MAX_THEME_BYTES,
        "converted theme exceeded 512 KiB: {}",
        converted.theme_json.len()
    );
    let parsed = Theme::parse(&converted.theme_json).expect("converted theme parses");
    assert_eq!(parsed.validate(), Ok(()));
    if check_repository {
        repository::validate_theme(&parsed.name, &converted.theme_json)
            .expect("passes repository source + readability validation");
    } else {
        let resolved = parsed.clone().resolved(Accent::ORIGINAL);
        assert!(readability::unmeasurable(&resolved).is_empty());
        assert!(readability::high_contrast_problems(&resolved).is_empty());
    }

    // Verify Published round-trip retains every declarative layer.
    let published = Published {
        accent: Accent::ORIGINAL,
        theme: parsed.clone(),
    };
    let pub_bytes = published.to_bytes().expect("publishable");
    let read_back = Published::read(&pub_bytes)
        .expect("published reads back")
        .theme;
    assert_eq!(read_back.skin_recipes, parsed.skin_recipes);
    assert_eq!(read_back.icons, parsed.icons);
    assert_eq!(read_back.scenes, parsed.scenes);
    assert_eq!(read_back.reactions, parsed.reactions);
    assert_eq!(read_back.particles, parsed.particles);

    // Every emitted sidecar matches its declared bundle material SHA-256 and UTF-8 WGSL.
    if let Some(bundle) = &parsed.bundle {
        for emitted in &converted.report.emitted_materials {
            let bytes = converted
                .sidecar_files
                .get(&emitted.wgsl_path)
                .unwrap_or_else(|| panic!("missing sidecar {:?}", emitted.wgsl_path));
            assert_eq!(bytes.len(), emitted.byte_len);
            assert_eq!(sha256_hex(bytes), emitted.sha256);
            assert!(std::str::from_utf8(bytes).is_ok());
            let declared = bundle
                .materials
                .iter()
                .find(|m| m.id == emitted.id)
                .unwrap_or_else(|| panic!("missing material {:?}", emitted.id));
            assert_eq!(declared.role, emitted.role);
            assert_eq!(declared.wgsl_path, emitted.wgsl_path);
            assert_eq!(declared.sha256, emitted.sha256);
        }
    }
    parsed
}

#[test]
fn built_in_skin_recipes_validate_for_all_57_legacy_pairs() {
    let mut count = 0usize;
    for &(kind_name, variants) in skin_recipes::LEGACY_SKIN_KINDS {
        assert!(skin_recipes::built_in_skin_recipe_json(kind_name, "standard").is_none());
        assert!(
            skin_recipes::built_in_skin_recipe_json(kind_name, "nonexistent-variant").is_none()
        );
        let kind = Kind::named(kind_name).expect("known kind");
        if skin_recipes::is_protected_skin_kind(kind_name) {
            for &variant in variants.iter().skip(1) {
                assert!(skin_recipes::built_in_skin_recipe_json(kind_name, variant).is_none());
            }
            continue;
        }
        for &variant in variants.iter().skip(1) {
            let value = skin_recipes::built_in_skin_recipe_json(kind_name, variant)
                .unwrap_or_else(|| panic!("missing recipe for ({kind_name}, {variant})"));
            let recipe: SkinRecipe = serde_json::from_value(value)
                .unwrap_or_else(|err| panic!("deserialise ({kind_name}, {variant}): {err}"));
            recipe
                .validate(kind)
                .unwrap_or_else(|err| panic!("validate ({kind_name}, {variant}): {err}"));
            count += 1;
        }
    }
    assert_eq!(count, 57, "expected all 57 built-in (kind, variant) pairs");
    // Dead/unsupported pair like ("slider", "bevelled") must not produce a recipe.
    assert!(skin_recipes::built_in_skin_recipe_json("slider", "bevelled").is_none());
}

#[test]
fn built_in_scene_timelines_match_all_shipped_scenes() {
    let all = [
        "boot_readout",
        "crt_collapse",
        "crt_warmup",
        "book_open",
        "book_close",
        "curtains_open",
        "lights_dim",
        "lights_up",
        "rose_bloom",
        "rose_vespers",
    ];
    // The shipped themes carry the timelines their scene names were converted into.
    let mut shipped_timelines = Vec::new();
    for shipped in &SHIPPED[1..] {
        let theme = Theme::parse(shipped.file).expect("shipped theme parses");
        for moment in Moment::ALL {
            if let Some(scene) = theme.scenes.at(moment) {
                shipped_timelines.push(scene.timeline.clone());
            }
        }
    }
    for name in all {
        let built = scenes::built_in_scene_timeline(name).expect("built timeline");
        assert!(
            shipped_timelines.iter().any(|shipped| **shipped == built),
            "scene {name:?} should match a shipped theme's timeline"
        );
    }
    assert!(scenes::built_in_scene_timeline("unknown").is_none());
}

#[test]
fn built_in_pointer_packs_and_prism_sprite_match_shipped_themes() {
    let angular: CursorPack = serde_json::from_str(ANGULAR_PACK_JSON).expect("angular pack");
    let cathedral: CursorPack = serde_json::from_str(CATHEDRAL_PACK_JSON).expect("cathedral pack");
    let prism: CustomSprite = prism_custom_sprite().expect("prism sprite");

    let mut saw_angular = false;
    let mut saw_cathedral = false;
    let mut saw_prism = false;
    for shipped in &SHIPPED[1..] {
        let theme = Theme::parse(shipped.file).expect("shipped theme parses");
        saw_angular |= theme.icons.pointer.pack.as_ref() == Some(&angular);
        saw_cathedral |= theme.icons.pointer.pack.as_ref() == Some(&cathedral);
        if let Some(shipped_prism) = theme.particles.sprite("prism") {
            assert_eq!(shipped_prism, &prism);
            saw_prism = true;
        }
    }
    assert!(saw_angular && saw_cathedral && saw_prism);
}

#[test]
fn synthetic_unknown_name_legacy_theme_converts_every_legacy_field() {
    let mut theme = original_json("acme-custom-theme", "Acme Custom Theme");
    theme["skins"] = json!({
        "button": "bevelled",
        "slider": "bevelled", // dead pair: must NOT get a recipe
        "progress": "segmented",
        "focus_border": "brackets",
        "veil": "scanlines",
        "curtain": "grid",
        "title_bar": "readout",
        "title_button": "readout",
        "chat_bubble": "lotus",
    });
    theme["icons"]["pointer"]["shapes"] = json!("angular");
    theme["reactions"] = json!({
        "notification": sample_personality_json("transmission"),
        "mutator": {
            "gate_passed": sample_reaction_json("sweep"),
            "gate_failed": sample_reaction_json("alert"),
            "merged": sample_reaction_json("stamp"),
            "question": sample_reaction_json("groove"),
            "flaky": sample_reaction_json("scan"),
        },
        "desktop": {
            "device_connected": sample_reaction_json("flash"),
            "device_removed": sample_reaction_json("ripple"),
            "screenshot": sample_reaction_json("prism"),
        },
    });
    theme["scenes"] = json!({
        "unlock": { "name": "boot_readout", "duration_ms": 700 },
        "lock": { "name": "crt_collapse", "duration_ms": 500 },
        "session_end": { "name": "book_close", "duration_ms": 600 },
        "resume": { "name": "rose_bloom", "duration_ms": 650 },
    });
    theme["particles"] = json!({
        "window_open": [minimal_emitter_json("prism")],
        "click": [minimal_emitter_json("dot")],
    });
    theme["living_background"] = legacy_living_bg_json("starfield");
    theme["effect"] = json!([
        legacy_screen_effect_json("scanlines"),
        legacy_screen_effect_json("vignette"),
    ]);
    theme["motion"]["window_open"] =
        reveal_json(240, Some(legacy_window_effect_json("hologram")), None);
    theme["motion"]["window_close"] =
        reveal_json(900, Some(legacy_window_effect_json("burn")), None);
    theme["motion"]["window_minimise"] =
        minimise_json(Some(legacy_window_effect_json("slices")), None);
    theme["motion"]["window_unminimise"] =
        minimise_json(Some(legacy_window_effect_json("materialise")), None);
    theme["motion"]["window_maximise"] =
        morph_json(Some(legacy_window_effect_json("glitch")), None);
    theme["motion"]["window_restore"] = morph_json(Some(legacy_window_effect_json("fold")), None);

    let input = serde_json::to_vec_pretty(&theme).expect("serialize synthetic theme");
    let converted = convert_legacy_theme(&input).expect("conversion succeeds");
    let parsed = assert_converted_valid_and_readable(&converted, true);
    let out_val: Value = serde_json::from_str(&converted.theme_json).expect("output JSON");

    // Dead pair ("slider", "bevelled") must not receive a recipe.
    assert!(parsed.skin_recipes.get(Kind::Slider).is_none());
    assert!(parsed.skin_recipes.get(Kind::Button).is_some());
    assert!(parsed.skin_recipes.get(Kind::Progress).is_some());
    assert!(parsed.skin_recipes.get(Kind::FocusBorder).is_some());
    assert!(parsed.skin_recipes.get(Kind::Veil).is_some());
    assert!(parsed.skin_recipes.get(Kind::Curtain).is_some());
    assert!(parsed.skin_recipes.get(Kind::TitleBar).is_some());
    assert!(parsed.skin_recipes.get(Kind::TitleButton).is_some());
    assert!(parsed.skin_recipes.get(Kind::ChatBubble).is_some());

    // Every legacy field is gone from the output, whichever mode converted it.
    assert!(out_val.get("skins").is_none());
    assert!(out_val["icons"]["pointer"].get("shapes").is_none());
    assert!(out_val["reactions"]["notification"].get("style").is_none());
    for event in MutatorEvent::ALL {
        assert!(out_val["reactions"]["mutator"][event.name()]
            .get("act")
            .is_none());
    }
    for moment in Moment::ALL {
        assert!(out_val["scenes"][moment.name()].get("name").is_none());
    }
    assert_eq!(out_val["particles"]["window_open"][0]["sprite"], "dot");

    // Pointer pack, reactions, scenes, prism sprite emitted.
    assert!(parsed.icons.pointer.pack.is_some());
    assert!(parsed.reactions.notification.is_some());
    for event in MutatorEvent::ALL {
        assert!(parsed.reactions.mutator.get(event).is_some());
    }
    assert!(parsed.reactions.desktop.device_connected.is_some());
    assert!(parsed.reactions.desktop.device_removed.is_some());
    assert!(parsed.reactions.desktop.screenshot.is_some());
    for moment in Moment::ALL {
        assert!(parsed.scenes.at(moment).is_some());
    }
    assert!(parsed.particles.sprite("prism").is_some());
    assert_eq!(
        parsed.particles.events["window_open"][0]
            .custom_sprite
            .as_deref(),
        Some("prism")
    );
    assert!(parsed.particles.events["click"][0].custom_sprite.is_none());

    // Legacy living_background, screen effect, and motion.*.effect are stripped; bundle materials emitted.
    assert!(out_val.get("living_background").is_none_or(Value::is_null));
    assert!(out_val.get("effect").is_none_or(Value::is_null));
    assert!(out_val["motion"]["window_open"].get("effect").is_none());
    assert!(parsed.motion.window_open.unwrap().effect_material.is_some());
    assert_eq!(
        parsed
            .motion
            .window_close
            .unwrap()
            .effect_material
            .unwrap()
            .origin_uniform,
        Some(14)
    );
    assert!(parsed
        .motion
        .window_maximise
        .unwrap()
        .effect_material
        .is_some());
    assert!(parsed
        .motion
        .window_restore
        .unwrap()
        .effect_material
        .is_some());
    let bundle = parsed.bundle.as_ref().expect("bundle created");
    assert_eq!(
        bundle
            .materials
            .iter()
            .filter(|m| m.role == BundleMaterialRole::LivingBackground)
            .count(),
        1
    );
    assert_eq!(
        bundle
            .materials
            .iter()
            .filter(|m| m.role == BundleMaterialRole::ScreenPost)
            .count(),
        2
    );
    assert_eq!(
        bundle
            .materials
            .iter()
            .filter(|m| m.role == BundleMaterialRole::WindowEffect)
            .count(),
        6
    );
    assert_eq!(converted.sidecar_files.len(), 9);
    // Converting ScreenPost emits exactly one Asset Repository `draw_overlay` permission warning.
    assert_eq!(
        converted
            .report
            .warnings
            .iter()
            .filter(|w| w.contains("draw_overlay") && w.contains("seeddesk-asset.toml"))
            .count(),
        1,
        "expected one draw_overlay permission warning: {:?}",
        converted.report.warnings
    );

    // Every converted motion.*.effect is always stripped cleanly from the output.
    for slot in materials::MOTION_TRANSITIONS {
        assert!(
            out_val["motion"][slot]
                .get("effect")
                .is_none_or(Value::is_null),
            "expected stripped legacy effect on {slot}"
        );
    }
    assert!(out_val["icons"]["pointer"].get("shapes").is_none());
    assert!(parsed.icons.pointer.pack.is_some());
    assert!(out_val["reactions"]["notification"]
        .get("style")
        .is_none_or(Value::is_null));
    assert!(out_val["scenes"]["unlock"]
        .get("name")
        .is_none_or(Value::is_null));
    assert_eq!(out_val["particles"]["window_open"][0]["sprite"], "dot");
    assert_eq!(
        parsed.particles.events["window_open"][0]
            .custom_sprite
            .as_deref(),
        Some("prism")
    );
    assert!(parsed.motion.window_open.unwrap().effect_material.is_some());
    assert!(out_val.get("skins").is_none());
}

#[test]
fn all_six_living_backgrounds_and_remaining_window_effects_convert_cleanly() {
    for (idx, bg_name) in [
        "starfield",
        "desk_light",
        "lava",
        "lagoon",
        "kintsugi",
        "vitrail",
    ]
    .into_iter()
    .enumerate()
    {
        let mut theme = original_json(&format!("acme-bg-{idx}"), &format!("Acme Bg {idx}"));
        theme["living_background"] = legacy_living_bg_json(bg_name);
        if bg_name == "vitrail" {
            theme["icons"]["pointer"]["shapes"] = json!("cathedral");
            theme["reactions"] = json!({
                "notification": sample_personality_json("stained_glass"),
            });
            theme["effect"] = json!([legacy_screen_effect_json("cathedral")]);
            theme["motion"]["window_open"] =
                reveal_json(200, Some(legacy_window_effect_json("wipe")), None);
            theme["motion"]["window_close"] =
                reveal_json(500, Some(legacy_window_effect_json("prism")), None);
        } else if bg_name == "lava" {
            theme["reactions"] = json!({
                "notification": sample_personality_json("cushion"),
            });
        } else if bg_name == "desk_light" {
            theme["reactions"] = json!({
                "notification": sample_personality_json("sticky_note"),
            });
        }
        let bytes = serde_json::to_vec(&theme).expect("json");
        let converted =
            convert_legacy_theme(&bytes).unwrap_or_else(|err| panic!("bg {bg_name} failed: {err}"));
        let parsed = assert_converted_valid_and_readable(&converted, true);
        let out_val: Value = serde_json::from_str(&converted.theme_json).expect("output JSON");
        assert!(out_val.get("living_background").is_none_or(Value::is_null));
        let bg_mat = parsed
            .bundle
            .as_ref()
            .unwrap()
            .materials
            .iter()
            .find(|m| m.role == BundleMaterialRole::LivingBackground)
            .expect("living_background material emitted");
        if bg_name == "desk_light" {
            assert!(!bg_mat.uses_clock && bg_mat.uses_rain);
        } else {
            assert!(bg_mat.uses_clock);
        }
        if bg_name == "vitrail" {
            assert!(parsed.icons.pointer.pack.is_some());
            assert!(out_val.get("effect").is_none_or(Value::is_null));
            assert_eq!(
                parsed
                    .bundle
                    .as_ref()
                    .unwrap()
                    .materials
                    .iter()
                    .filter(|m| m.role == BundleMaterialRole::ScreenPost)
                    .count(),
                1
            );
            assert!(parsed
                .motion
                .window_open
                .unwrap()
                .effect_material
                .unwrap()
                .front
                .is_some());
            assert_eq!(
                parsed
                    .motion
                    .window_close
                    .unwrap()
                    .effect_material
                    .unwrap()
                    .origin_uniform,
                Some(14)
            );
        }
    }

    // Still lagoon (speed == 0.0) emits non-clock lagoon shader.
    let mut still_lagoon = original_json("acme-still-lagoon", "Acme Still Lagoon");
    let mut spec = legacy_living_bg_json("lagoon");
    spec["parameters"]["speed"] = json!(0.0);
    still_lagoon["living_background"] = spec;
    let converted = convert_legacy_theme(&serde_json::to_vec(&still_lagoon).unwrap())
        .expect("still lagoon converts");
    let parsed = assert_converted_valid_and_readable(&converted, true);
    let mat = &parsed.bundle.as_ref().unwrap().materials[0];
    assert!(!mat.uses_clock, "still lagoon must set uses_clock: false");
    assert_eq!(
        mat.sha256,
        sha256_hex(include_bytes!(
            "../../themes/concertina/materials/concertina-lagoon.wgsl"
        ))
    );
}

/// The legacy names each probed shipped theme was converted from: its `skins`, pointer `shapes`,
/// notification `style`, reaction `act`s and scene `name`s, as they stood beside the declarative
/// layers the converter wrote for them.
const SHIPPED_LEGACY_NAMES: &str = r##"{
  "vitrail": {
    "skins": {
      "bar": "vitrail",
      "bar_button": "vitrail",
      "title_bar": "vitrail",
      "title_button": "vitrail",
      "button": "vitrail",
      "field": "vitrail",
      "check_box": "vitrail",
      "switch": "vitrail",
      "slider": "vitrail",
      "tab": "vitrail",
      "scrollbar": "vitrail",
      "progress": "vitrail",
      "menu_panel": "vitrail",
      "menu_item": "vitrail",
      "dialog": "vitrail",
      "tooltip": "vitrail",
      "card": "vitrail",
      "notification": "vitrail",
      "popup": "vitrail",
      "lock_field": "vitrail",
      "chat_bubble": "vitrail",
      "focus_border": "vitrail",
      "capture_outline": "vitrail",
      "curtain": "vitrail",
      "veil": "frosted"
    },
    "shapes": "cathedral",
    "style": "stained_glass",
    "acts": {
      "mutator": {
        "gate_passed": "prism",
        "gate_failed": "alert",
        "merged": "prism",
        "question": "prism",
        "flaky": "alert"
      },
      "desktop": {
        "device_connected": "prism",
        "device_removed": "ripple",
        "screenshot": "prism",
        "volume": "ripple",
        "battery_low": "alert"
      }
    },
    "scenes": {
      "unlock": "rose_bloom",
      "lock": "rose_vespers",
      "session_end": "rose_vespers",
      "resume": "rose_bloom"
    },
    "motion_effects": {
      "window_open": {
        "name": "prism",
        "parameters": {
          "sapphire": "#3f7cff",
          "ruby": "#e84878",
          "gold": "#ffd566",
          "shard": 44.0,
          "dispersion": 9.5,
          "lead": 2.2,
          "glint": 0.85,
          "spread": 0.72
        }
      },
      "window_close": {
        "name": "prism",
        "parameters": {
          "sapphire": "#4c88ff",
          "ruby": "#f2487c",
          "gold": "#ffd96e",
          "shard": 36.0,
          "dispersion": 12.5,
          "lead": 2.4,
          "glint": 0.95,
          "spread": 0.9
        }
      }
    }
  },
  "paper": {
    "skins": { "title_bar": "tape" },
    "shapes": "standard",
    "style": "sticky_note",
    "acts": {
      "mutator": {
        "gate_passed": "stamp",
        "gate_failed": "stamp",
        "merged": "stamp",
        "question": "stamp",
        "flaky": "stamp"
      },
      "desktop": {
        "device_connected": "ripple",
        "device_removed": "ripple",
        "screenshot": "flash",
        "volume": "sweep",
        "battery_low": "alert"
      }
    },
    "scenes": {
      "unlock": "book_open",
      "lock": "book_close",
      "session_end": "book_close",
      "resume": "lights_up"
    },
    "motion_effects": {
      "window_open": {
        "name": "wipe",
        "parameters": { "direction": 0, "edge": "#fffaf0", "glow": 0.0, "width": 28, "shade": 0.35 }
      },
      "window_close": {
        "name": "burn",
        "parameters": {
          "ember": "#ff9929", "scorch": "#2f1d0f", "edge": 0.14, "grain": 36,
          "spread": 1, "flame": 0.85, "smoke": 0.5, "shimmer": 3, "ash": 0.5, "brown": 0.7
        }
      },
      "window_minimise": {
        "name": "wipe",
        "parameters": { "direction": 0.0, "edge": "#fffaf0", "glow": 0.0, "shade": 0.35, "width": 28.0 }
      },
      "window_unminimise": {
        "name": "wipe",
        "parameters": { "direction": 0.0, "edge": "#fffaf0", "glow": 0.0, "shade": 0.35, "width": 28.0 }
      },
      "window_maximise": {
        "name": "fold",
        "parameters": { "across": 3.0, "crease": "#8f8574", "down": 2.0, "shade": 0.32 }
      },
      "window_restore": {
        "name": "fold",
        "parameters": { "across": 3.0, "crease": "#8f8574", "down": 2.0, "shade": 0.32 }
      }
    }
  },
  "sci-fi": {
    "skins": {
      "focus_border": "brackets",
      "capture_outline": "brackets",
      "progress": "segmented",
      "veil": "frosted",
      "curtain": "grid",
      "title_bar": "readout",
      "title_button": "readout"
    },
    "shapes": "angular",
    "style": "transmission",
    "acts": {
      "mutator": {
        "gate_passed": "sweep",
        "gate_failed": "alert",
        "merged": "sweep",
        "question": "scan",
        "flaky": "alert"
      },
      "desktop": {
        "device_connected": "ripple",
        "device_removed": "ripple",
        "screenshot": "scan",
        "volume": "sweep",
        "battery_low": "alert"
      }
    },
    "scenes": {
      "unlock": "boot_readout",
      "lock": "crt_collapse",
      "session_end": "crt_collapse",
      "resume": "crt_warmup"
    },
    "motion_effects": {
      "window_open": {
        "name": "hologram",
        "parameters": { "bands": 5.0, "edge": 28.0, "strength": 0.75, "tint": "#5ee6ff" }
      },
      "window_minimise": {
        "name": "slices",
        "parameters": { "fringe": 26.0, "glow": "#7ff6ff", "height": 6.0, "spread": 0.6 }
      },
      "window_unminimise": {
        "name": "materialise",
        "parameters": { "edge": 0.3, "glow": "#c8fbff", "grain": 4.0 }
      },
      "window_maximise": {
        "name": "hologram",
        "parameters": { "bands": 5.0, "edge": 28.0, "strength": 0.75, "tint": "#5ee6ff" }
      },
      "window_restore": {
        "name": "hologram",
        "parameters": { "bands": 5.0, "edge": 28.0, "strength": 0.75, "tint": "#5ee6ff" }
      }
    }
  },
  "concertina": {
    "skins": {
      "title_bar": "woven",
      "bar": "woven",
      "menu_panel": "woven",
      "card": "woven",
      "notification": "woven"
    },
    "shapes": "angular",
    "style": "sticky_note",
    "acts": {
      "mutator": {
        "gate_passed": "stamp",
        "gate_failed": "stamp",
        "merged": "stamp",
        "question": "stamp",
        "flaky": "stamp"
      },
      "desktop": {
        "device_connected": "ripple",
        "device_removed": "ripple",
        "screenshot": "flash",
        "volume": "sweep",
        "battery_low": "alert"
      }
    },
    "scenes": {}
  },
  "sailcloth": {
    "skins": {
      "button": "woven",
      "field": "woven",
      "tab": "woven",
      "menu_panel": "woven",
      "card": "woven",
      "title_bar": "woven",
      "bar": "woven",
      "bar_button": "woven",
      "notification": "woven",
      "popup": "woven",
      "progress": "segmented"
    },
    "shapes": "angular",
    "style": "cushion",
    "acts": {
      "mutator": {
        "gate_passed": "sweep",
        "gate_failed": "alert",
        "merged": "sweep",
        "question": "alert",
        "flaky": "alert"
      },
      "desktop": {
        "device_connected": "ripple",
        "device_removed": "ripple",
        "screenshot": "flash",
        "volume": "sweep",
        "battery_low": "alert"
      }
    },
    "scenes": {}
  },
  "cyanotype": {
    "skins": { "focus_border": "brackets", "progress": "segmented" },
    "shapes": "angular",
    "style": "cushion",
    "acts": {
      "mutator": {
        "gate_passed": "sweep",
        "gate_failed": "sweep",
        "merged": "scan",
        "question": "scan",
        "flaky": "sweep"
      },
      "desktop": {
        "device_connected": "ripple",
        "device_removed": "ripple",
        "screenshot": "scan",
        "volume": "sweep",
        "battery_low": "alert"
      }
    },
    "scenes": {},
    "motion_effects": {
      "window_open": {
        "name": "wipe",
        "parameters": { "direction": 0, "edge": "#b9f5ff", "glow": 0.0, "width": 42, "shade": 0.2 }
      }
    }
  },
  "afterglow": {
    "skins": { "capture_outline": "brackets" },
    "shapes": "standard",
    "style": "cushion",
    "acts": {
      "mutator": {
        "gate_passed": "sweep",
        "merged": "ripple",
        "gate_failed": "alert",
        "question": "ripple",
        "flaky": "alert"
      },
      "desktop": {
        "volume": "ripple",
        "device_connected": "ripple",
        "device_removed": "ripple",
        "screenshot": "scan",
        "battery_low": "alert"
      }
    },
    "scenes": { "unlock": "lights_up", "session_end": "lights_dim" },
    "motion_effects": {
      "window_open": {
        "name": "wipe",
        "parameters": { "direction": 1, "edge": "#ffb588", "glow": 0.68, "width": 24, "shade": 0.16 }
      },
      "window_close": {
        "name": "slices",
        "parameters": { "height": 26, "spread": 0.42, "glow": "#ff8a83", "fringe": 13 }
      }
    }
  },
  "kintsugi": {
    "skins": {
      "title_bar": "kintsugi",
      "title_button": "kintsugi",
      "capture_outline": "brackets",
      "veil": "frosted"
    },
    "shapes": "standard",
    "style": "cushion",
    "acts": {
      "mutator": {
        "gate_passed": "sweep",
        "gate_failed": "alert",
        "merged": "ripple",
        "question": "ripple",
        "flaky": "alert"
      },
      "desktop": {
        "device_connected": "sweep",
        "device_removed": "ripple",
        "screenshot": "flash",
        "volume": "ripple",
        "battery_low": "alert"
      }
    },
    "scenes": {
      "unlock": "lights_up",
      "lock": "lights_dim",
      "session_end": "lights_dim",
      "resume": "lights_up"
    },
    "motion_effects": {
      "window_open": {
        "name": "materialise",
        "parameters": { "glow": "#ffd466", "grain": 14.0, "edge": 0.24 }
      },
      "window_close": {
        "name": "materialise",
        "parameters": { "glow": "#ebb446", "grain": 16.0, "edge": 0.26 }
      }
    }
  },
  "conversation-pit": {
    "skins": {
      "button": "bevelled",
      "field": "bevelled",
      "tab": "bevelled",
      "scrollbar": "bevelled",
      "title_bar": "walnut"
    },
    "shapes": "standard",
    "style": "cushion",
    "acts": {
      "mutator": {
        "gate_passed": "groove",
        "gate_failed": "alert",
        "merged": "groove",
        "question": "ripple",
        "flaky": "groove"
      },
      "desktop": {
        "device_connected": "ripple",
        "device_removed": "ripple",
        "screenshot": "flash",
        "volume": "groove",
        "battery_low": "alert"
      }
    },
    "scenes": {
      "unlock": "curtains_open",
      "lock": "lights_dim",
      "session_end": "lights_dim",
      "resume": "lights_up"
    }
  }
}"##;

/// Takes the declarative layers out of a shipped theme's raw JSON and puts back the legacy names
/// they were converted from ([`SHIPPED_LEGACY_NAMES`]), as an older SeedDesk wrote the theme.
fn restore_legacy_names(obj: &mut serde_json::Map<String, Value>, shipped_name: &str) {
    let legacy_names: Value =
        serde_json::from_str(SHIPPED_LEGACY_NAMES).expect("legacy names read");
    let names = &legacy_names[shipped_name];
    assert!(
        names.is_object(),
        "no legacy names recorded for {shipped_name}"
    );
    obj.remove("skin_recipes");
    obj.insert("skins".to_owned(), names["skins"].clone());
    if let Some(pointer) = obj
        .get_mut("icons")
        .and_then(Value::as_object_mut)
        .and_then(|icons| icons.get_mut("pointer"))
        .and_then(Value::as_object_mut)
    {
        pointer.remove("pack");
        pointer.insert("shapes".to_owned(), names["shapes"].clone());
    }
    if let Some(reactions) = obj.get_mut("reactions").and_then(Value::as_object_mut) {
        if let Some(notification) = reactions
            .get_mut("notification")
            .and_then(Value::as_object_mut)
        {
            notification.remove("recipe");
            notification.insert("style".to_owned(), names["style"].clone());
        }
        for part in ["mutator", "desktop"] {
            if let Some(events) = reactions.get_mut(part).and_then(Value::as_object_mut) {
                for (event, reaction) in events.iter_mut() {
                    if let Some(reaction_obj) = reaction.as_object_mut() {
                        reaction_obj.remove("recipe");
                        let act = &names["acts"][part][event.as_str()];
                        assert!(act.is_string(), "{shipped_name}: no act for {part}.{event}");
                        reaction_obj.insert("act".to_owned(), act.clone());
                    }
                }
            }
        }
    }
    if let Some(scenes_obj) = obj.get_mut("scenes").and_then(Value::as_object_mut) {
        for (moment, scene) in scenes_obj.iter_mut() {
            if let Some(scene_obj) = scene.as_object_mut() {
                scene_obj.remove("timeline");
                let name = &names["scenes"][moment.as_str()];
                assert!(
                    name.is_string(),
                    "{shipped_name}: no scene name for {moment}"
                );
                scene_obj.insert("name".to_owned(), name.clone());
            }
        }
    }
    if let Some(particles_obj) = obj.get_mut("particles").and_then(Value::as_object_mut) {
        particles_obj.remove("sprites");
        for emitters in particles_obj.values_mut() {
            if let Some(list) = emitters.as_array_mut() {
                for emitter in list {
                    if let Some(emitter_obj) = emitter.as_object_mut() {
                        // The prism sprite was named by the emitter itself.
                        if emitter_obj.remove("custom_sprite") == Some(json!("prism")) {
                            emitter_obj.insert("sprite".to_owned(), json!("prism"));
                        }
                    }
                }
            }
        }
    }
    if let Some(motion_obj) = obj.get_mut("motion").and_then(Value::as_object_mut) {
        let motion_effects = names.get("motion_effects").and_then(Value::as_object);
        for slot in materials::MOTION_TRANSITIONS {
            if let Some(transition) = motion_obj.get_mut(slot).and_then(Value::as_object_mut) {
                transition.remove("effect_material");
                if let Some(effect) = motion_effects.and_then(|map| map.get(slot)) {
                    transition.insert("effect".to_owned(), effect.clone());
                }
            }
        }
    }
}

/// Each probed shipped theme as an older SeedDesk wrote it: its declarative layers taken out and the
/// legacy names they were converted from put back.
#[test]
fn stripped_shipped_themes_under_random_probe_names_upgrade_cleanly() {
    let targets = [
        "vitrail",
        "paper",
        "sci-fi",
        "concertina",
        "sailcloth",
        "cyanotype",
        "afterglow",
        "kintsugi",
        "conversation-pit",
    ];
    for (idx, shipped_name) in targets.iter().enumerate() {
        let shipped = SHIPPED
            .iter()
            .find(|entry| entry.name == *shipped_name)
            .unwrap_or_else(|| panic!("shipped theme {shipped_name} not found"));
        let original = Theme::parse(shipped.file).expect("shipped theme parses");
        let mut legacy: Value = serde_json::from_str(shipped.file).expect("shipped JSON");
        let obj = legacy.as_object_mut().expect("theme object");
        obj.insert("name".to_owned(), json!(format!("external-probe-{idx}")));
        obj.insert("label".to_owned(), json!(format!("External Probe {idx}")));
        restore_legacy_names(obj, shipped_name);
        // Drop migrated materials from bundle (keeping non-material assets like
        // Paper's audio/fonts or Vitrail's wasm, and dropping empty bundles).
        let mut drop_bundle = false;
        if let Some(bundle_obj) = obj.get_mut("bundle").and_then(Value::as_object_mut) {
            if let Some(mats) = bundle_obj
                .get_mut("materials")
                .and_then(Value::as_array_mut)
            {
                mats.retain(|m| {
                    !matches!(
                        m.get("role").and_then(Value::as_str),
                        Some("living_background" | "screen_post" | "window_effect")
                    )
                });
            }
            let empty_arr = |key: &str| {
                bundle_obj
                    .get(key)
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
            };
            let missing_opt = |key: &str| bundle_obj.get(key).is_none_or(Value::is_null);
            let empty_fonts = bundle_obj
                .get("fonts")
                .and_then(Value::as_object)
                .is_none_or(|fonts| fonts.values().all(Value::is_null));
            if empty_arr("assets")
                && empty_arr("materials")
                && missing_opt("wasm")
                && missing_opt("accent")
                && missing_opt("background_image")
                && empty_fonts
            {
                drop_bundle = true;
            }
        }
        if drop_bundle {
            obj.remove("bundle");
        }

        let has_builtin_wasm = obj
            .get("bundle")
            .and_then(|b| b.get("wasm"))
            .and_then(|w| w.get("origin"))
            .and_then(|o| o.get("kind"))
            .and_then(Value::as_str)
            == Some("built_in");

        let legacy_bytes = serde_json::to_vec(&legacy).expect("serialize legacy snapshot");
        let converted = convert_legacy_theme(&legacy_bytes)
            .unwrap_or_else(|err| panic!("converting stripped {shipped_name} failed: {err}"));
        let upgraded = assert_converted_valid_and_readable(&converted, !has_builtin_wasm);

        // Declarative layers must match the shipped theme's authoritative layers!
        assert_eq!(
            upgraded.skin_recipes, original.skin_recipes,
            "{shipped_name}"
        );
        assert_eq!(
            upgraded.icons.pointer.pack, original.icons.pointer.pack,
            "{shipped_name}"
        );
        assert_eq!(upgraded.reactions, original.reactions, "{shipped_name}");
        assert_eq!(upgraded.scenes, original.scenes, "{shipped_name}");
        assert_eq!(upgraded.particles, original.particles, "{shipped_name}");

        // Every transition an older build named a window effect for now has a validated
        // effect_material. Transitions drawn through shaders no older build had (Sci-Fi's CRT
        // close, Kintsugi's brackets, Conversation Pit's cushion, Vitrail's clasps) had no legacy
        // name to convert from, so the upgrade leaves them plain.
        let legacy_names: Value =
            serde_json::from_str(SHIPPED_LEGACY_NAMES).expect("legacy names read");
        let legacy_slots = legacy_names[shipped_name]["motion_effects"]
            .as_object()
            .map(|effects| effects.keys().cloned().collect::<BTreeSet<_>>())
            .unwrap_or_default();
        let slots = |theme: &Theme| {
            theme
                .motion
                .effect_materials()
                .map(|(slot, _)| slot.to_owned())
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(slots(&upgraded), legacy_slots, "{shipped_name}");
        assert!(
            legacy_slots.is_subset(&slots(&original)),
            "{shipped_name}: every legacy effect stands for one the shipped theme draws"
        );
        if *shipped_name == "sci-fi" {
            assert_eq!(
                original.motion.effect_materials().count(),
                legacy_slots.len() + 1,
                "Sci-Fi draws its CRT close through a material no older build named"
            );
        }
    }
}

#[test]
fn conversion_is_idempotent_and_preserves_custom_overrides() {
    let mut theme = original_json("acme-idempotent", "Acme Idempotent");
    theme["skins"] = json!({
        "button": "bevelled",
        "progress": "segmented",
    });
    // Pre-author a custom button recipe that must NOT be overwritten.
    let custom_button_recipe_val = json!({
        "ops": [{ "draw": "standard" }]
    });
    let custom_button_recipe: SkinRecipe =
        serde_json::from_value(custom_button_recipe_val.clone()).expect("custom button recipe");
    theme["skin_recipes"] = json!({ "button": custom_button_recipe_val });

    // Pre-author a custom cursor pack alongside legacy "angular".
    let custom_pack: CursorPack = serde_json::from_str(CATHEDRAL_PACK_JSON).expect("custom pack");
    theme["icons"]["pointer"]["shapes"] = json!("angular");
    theme["icons"]["pointer"]["pack"] = serde_json::to_value(&custom_pack).unwrap();

    // Pre-author a custom sprite under key "prism" alongside a prism emitter.
    let custom_sprite_val = json!({
        "shapes": [{ "kind": "circle", "center": [0.0, 0.0], "radius": 0.5 }]
    });
    let custom_sprite: CustomSprite =
        serde_json::from_value(custom_sprite_val.clone()).expect("custom sprite");
    theme["particles"] = json!({
        "sprites": { "prism": custom_sprite_val },
        "click": [minimal_emitter_json("prism")],
    });

    theme["living_background"] = legacy_living_bg_json("lava");
    theme["effect"] = json!([legacy_screen_effect_json("vignette")]);
    theme["motion"]["window_open"] =
        reveal_json(200, Some(legacy_window_effect_json("wipe")), None);

    let input = serde_json::to_vec(&theme).expect("serialize");
    let first = convert_legacy_theme(&input).expect("first run succeeds");
    assert!(first.report.converted_count > 0);
    let parsed_first = assert_converted_valid_and_readable(&first, true);
    // Custom button recipe, custom cursor pack, and custom "prism" sprite preserved untouched.
    assert_eq!(
        parsed_first.skin_recipes.get(Kind::Button),
        Some(&custom_button_recipe)
    );
    assert!(parsed_first.skin_recipes.get(Kind::Progress).is_some());
    assert_eq!(parsed_first.icons.pointer.pack.as_ref(), Some(&custom_pack));
    assert_eq!(parsed_first.particles.sprite("prism"), Some(&custom_sprite));
    // Converter allocated a fresh key for the prism emitter instead of clobbering "prism".
    let allocated_key = parsed_first.particles.events["click"][0]
        .custom_sprite
        .as_deref()
        .expect("prism emitter got custom_sprite");
    assert_ne!(allocated_key, "prism");

    // Second run is a complete no-op (conversion is idempotent).
    let second = convert_legacy_theme(first.theme_json.as_bytes()).expect("second run succeeds");
    assert_eq!(second.report.converted_count, 0);
    assert!(second.sidecar_files.is_empty());
    assert!(second.report.emitted_materials.is_empty());
    assert_eq!(
        Theme::parse(&second.theme_json).unwrap(),
        Theme::parse(&first.theme_json).unwrap()
    );
}

#[test]
fn existing_bundle_fields_are_preserved_without_clobbering() {
    let hash = "a".repeat(64);
    let mut theme = original_json("acme-hybrid-bundle", "Acme Hybrid Bundle");
    theme["effect"] = json!([legacy_screen_effect_json("vignette")]);
    theme["motion"]["window_open"] =
        reveal_json(200, Some(legacy_window_effect_json("wipe")), None);
    theme["motion"]["window_close"] =
        reveal_json(220, Some(legacy_window_effect_json("wipe")), None);

    let existing_surface = BundleMaterial {
        id: "legacy-post-vignette".to_owned(), // deliberate ID collision test
        role: BundleMaterialRole::SurfaceMaterial,
        wgsl_path: "materials/legacy-post-vignette.wgsl".to_owned(),
        sha256: hash.clone(),
        ping_pong_id: None,
        ping_pong_format: None,
        ping_pong_scale: None,
        read_ping_pong_id: None,
        quality_cost: 2,
        kept_under_reduce_motion: true,
        uniforms: [0.0; 16],
        uses_clock: false,
        uses_pointer: false,
        uses_rain: false,
        reads_screen: false,
    };
    let existing_assets = vec![
        BundleAsset {
            id: "my-font".to_owned(),
            kind: BundleAssetKind::Font,
            path: "fonts/my.ttf".to_owned(),
            sha256: hash.clone(),
            max_bytes: 1024,
        },
        BundleAsset {
            id: "my-emblem".to_owned(),
            kind: BundleAssetKind::Svg,
            path: "assets/emblem.svg".to_owned(),
            sha256: hash.clone(),
            max_bytes: 2048,
        },
    ];
    let existing_wasm = BundleWasmModule {
        path: "wasm/world.wasm".to_owned(),
        sha256: hash.clone(),
        max_fuel_per_frame: 500_000,
        max_memory_bytes: 65_536,
        origin: WasmOriginPolicy::PrecompiledWithApproval {
            artifact_sha256: hash.clone(),
            source_url: "https://example.invalid/theme".to_owned(),
        },
        uses_pointer: false,
        deforms_windows: false,
        chrome_slots: Vec::new(),
        links_controls: false,
        allowed_layers: vec![WasmDecorationLayer::Background],
    };
    let existing_accent = BundleAccentSpec {
        emblem_asset: Some("my-emblem".to_owned()),
        emblem_opacity: 0.2,
        frame: Some(BundleAccentFrame {
            path: "M 0 0 L 100 0 L 100 100 L 0 100 Z".to_owned(),
            color: Color::rgb(200, 180, 120),
            width: 1.5,
        }),
        plinth: Some(BundleAccentPlinth {
            color: Color::rgb(30, 34, 48),
            roughness: 0.6,
            pointer_light: None,
        }),
    };
    let existing_fonts = BundleFonts {
        interface: Some("my-font".to_owned()),
        heading: None,
        display: None,
        monospace: None,
    };
    let bundle = ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: existing_assets.clone(),
        materials: vec![existing_surface.clone()],
        wasm: Some(existing_wasm.clone()),
        accent: Some(existing_accent.clone()),
        background_image: None,
        fonts: existing_fonts.clone(),
    };
    theme["bundle"] = serde_json::to_value(&bundle).expect("serialize bundle");

    let converted =
        convert_legacy_theme(&serde_json::to_vec(&theme).unwrap()).expect("hybrid bundle converts");
    let parsed = assert_converted_valid_and_readable(&converted, true);
    let bundle = parsed.bundle.as_ref().expect("bundle present");
    assert_eq!(bundle.assets, existing_assets);
    assert_eq!(bundle.wasm.as_ref(), Some(&existing_wasm));
    assert_eq!(bundle.accent.as_ref(), Some(&existing_accent));
    assert_eq!(bundle.fonts, existing_fonts);
    assert_eq!(bundle.materials[0], existing_surface);
    // Colliding ID disambiguated cleanly (legacy-post-vignette-2), and two identical
    // Wipe transitions share one single WindowEffect WGSL material!
    assert!(bundle
        .materials
        .iter()
        .any(|m| m.id == "legacy-post-vignette-2"));
    assert_eq!(
        bundle
            .materials
            .iter()
            .filter(|m| m.role == BundleMaterialRole::WindowEffect)
            .count(),
        1
    );
    assert_eq!(
        parsed
            .motion
            .window_open
            .unwrap()
            .effect_material
            .unwrap()
            .id,
        parsed
            .motion
            .window_close
            .unwrap()
            .effect_material
            .unwrap()
            .id
    );
}

#[test]
fn original_malformed_and_oversized_inputs_are_rejected() {
    let original_bytes = SHIPPED[0].file.as_bytes();
    let err = convert_legacy_theme(original_bytes).expect_err("original must be rejected");
    assert!(err.contains("Original"), "{err}");

    let err =
        convert_legacy_theme(b"{not valid json").expect_err("malformed json must be rejected");
    assert!(err.contains("could not be read"), "{err}");

    let err = convert_legacy_theme(&[0xff, 0xfe]).expect_err("invalid utf-8 must be rejected");
    assert!(err.contains("UTF-8"), "{err}");

    let oversized = vec![b' '; MAX_THEME_BYTES + 1];
    let err = convert_legacy_theme(&oversized).expect_err("oversized input must be rejected");
    assert!(err.contains("512 KiB"), "{err}");
}

#[test]
fn phase3_reactive_features_and_unconverted_effects_emit_warnings_without_breaking_validity() {
    // 1. Unconverted screen effect layer (`grain`) is removed with a warning, while `vignette`
    //    converts cleanly to `screen_post`.
    let mut mixed_effect = original_json("acme-mixed-effect", "Acme Mixed Effect");
    mixed_effect["effect"] = json!([
        legacy_screen_effect_json("vignette"),
        legacy_screen_effect_json("grain"),
    ]);
    let res = convert_legacy_theme(&serde_json::to_vec(&mixed_effect).unwrap())
        .expect("mixed effect converts");
    assert_converted_valid_and_readable(&res, true);
    let mixed_val: Value = serde_json::from_str(&res.theme_json).expect("mixed JSON");
    assert!(mixed_val.get("effect").is_none_or(Value::is_null));
    assert!(res
        .report
        .warnings
        .iter()
        .any(|w| w.contains("\"grain\"") && w.contains("it is removed")));
    assert_eq!(
        res.report
            .emitted_materials
            .iter()
            .filter(|m| m.role == BundleMaterialRole::ScreenPost)
            .count(),
        1
    );

    // 2. Reactive background (`wave_field`) + `reactions.mechanism` + `window_fabric`
    //    produce explicit manual-migration notes and are removed.
    let mut reactive = original_json("acme-reactive", "Acme Reactive");
    reactive["wave_field"] = json!({
        "crest": "#95cdd2",
        "swell": "#276781",
        "trough": "#010e23",
        "speed": 47.0,
        "damping": 1.35,
        "displacement": 0.23,
    });
    reactive["reactions"] = json!({
        "mechanism": synthetic_mechanism_json(),
    });
    reactive["motion"]["window_fabric"] = json!({
        "warp": 0.5,
        "weft": 0.5,
        "shear": 0.3,
        "bending": 0.2,
        "damping": 0.4,
        "reach": 24.0,
        "shade": 0.12,
    });
    let res = convert_legacy_theme(&serde_json::to_vec(&reactive).unwrap())
        .expect("reactive theme converts");
    assert_converted_valid_and_readable(&res, true);
    let reactive_val: Value = serde_json::from_str(&res.theme_json).expect("reactive JSON");
    assert!(reactive_val.get("wave_field").is_none());
    assert!(reactive_val["reactions"].get("mechanism").is_none());
    assert!(reactive_val["motion"].get("window_fabric").is_none());
    assert!(res.report.warnings.iter().any(|w| w.contains("wave_field")));
    assert!(res
        .report
        .warnings
        .iter()
        .any(|w| w.contains("reactions.mechanism")));
    assert!(res
        .report
        .warnings
        .iter()
        .any(|w| w.contains("motion.window_fabric")));

    // 3. Inline synthetic `kinegram` is named for manual migration and removed first, so it no
    //    longer stands in the way of the bundle materials converted beside it.
    let mut kine = original_json("acme-kinegram", "Acme Kinegram");
    kine["kinegram"] = synthetic_kinegram_json();
    kine["motion"]["window_open"] = reveal_json(200, Some(legacy_window_effect_json("wipe")), None);
    let res =
        convert_legacy_theme(&serde_json::to_vec(&kine).unwrap()).expect("kinegram stays valid");
    let parsed = assert_converted_valid_and_readable(&res, true);
    let kine_val: Value = serde_json::from_str(&res.theme_json).expect("kinegram JSON");
    assert!(kine_val.get("kinegram").is_none());
    assert!(parsed.motion.window_open.unwrap().effect_material.is_some());
    assert!(parsed.bundle.is_some());
    assert!(res.report.warnings.iter().any(|w| w.contains("kinegram")));
}

#[test]
fn raw_json_legacy_conversion_warns_on_deform_window_drag_and_concertina() {
    // Exercise legacy raw JSON conversion end-to-end with `motion.window_drag`,
    // `motion.*.deform` across all 6 transition slots, `skins`, `living_background`,
    // `effect`, `scenes.*.name`, `icons.pointer.shapes`, `reactions.{act,style,mechanism}`,
    // and `wave_field`.
    let mut raw = original_json("acme-raw-legacy", "Acme Raw Legacy");
    raw["skins"] = json!({
        "button": "vitrail",
        "lock_field": "vitrail",
    });
    raw["icons"]["pointer"]["shapes"] = json!("cathedral");
    raw["reactions"] = json!({
        "mechanism": synthetic_mechanism_json(),
        "notification": sample_personality_json("cushion"),
        "mutator": {
            "gate_passed": sample_reaction_json("sweep"),
        },
        "desktop": {
            "screenshot": sample_reaction_json("flash"),
        },
    });
    raw["scenes"] = json!({
        "unlock": { "name": "book_open", "duration_ms": 400 },
    });
    raw["living_background"] = legacy_living_bg_json("lava");
    raw["effect"] = json!([legacy_screen_effect_json("vignette")]);
    raw["motion"]["window_drag"] = json!({
        "stiffness": 0.4,
        "damping": 0.3,
        "reach": 24.0,
    });
    let sample_deform = json!({
        "name": "genie",
        "parameters": { "lag": 0.8, "pinch": 0.08 },
    });
    raw["motion"]["window_open"] = reveal_json(
        240,
        Some(legacy_window_effect_json("wipe")),
        Some(sample_deform.clone()),
    );
    raw["motion"]["window_close"] = reveal_json(240, None, Some(sample_deform.clone()));
    raw["motion"]["window_minimise"] = minimise_json(None, Some(sample_deform.clone()));
    raw["motion"]["window_unminimise"] = minimise_json(None, Some(sample_deform.clone()));
    raw["motion"]["window_maximise"] = morph_json(None, Some(sample_deform.clone()));
    raw["motion"]["window_restore"] = morph_json(None, Some(sample_deform));

    let converted = convert_legacy_theme(&serde_json::to_vec(&raw).expect("serialize raw"))
        .expect("raw legacy json converts cleanly");
    let parsed = assert_converted_valid_and_readable(&converted, true);
    assert!(parsed.skin_recipes.get(Kind::Button).is_some());
    assert!(parsed.skin_recipes.get(Kind::LockField).is_none());
    assert!(parsed.icons.pointer.pack.is_some());
    assert!(parsed.scenes.unlock.is_some());
    assert!(parsed.reactions.notification.is_some());
    assert!(parsed.reactions.mutator.gate_passed.is_some());
    assert!(parsed.reactions.desktop.screenshot.is_some());
    assert!(parsed.motion.window_open.unwrap().effect_material.is_some());

    let warnings = &converted.report.warnings;
    assert!(
        warnings.iter().any(|w| w.contains("motion.window_drag")),
        "missing motion.window_drag warning: {warnings:?}"
    );
    for slot in materials::MOTION_TRANSITIONS {
        let needle = format!("motion.{slot}.deform");
        assert!(
            warnings.iter().any(|w| w.contains(&needle)),
            "missing {needle} warning: {warnings:?}"
        );
    }
    assert!(warnings.iter().any(|w| w.contains("reactions.mechanism")));
    assert!(warnings.iter().any(|w| w.contains("skins.lock_field")));
    // Each bend, deformer and gear train named above is removed from the output.
    let raw_val: Value = serde_json::from_str(&converted.theme_json).expect("raw output JSON");
    assert!(raw_val["motion"].get("window_drag").is_none());
    for slot in materials::MOTION_TRANSITIONS {
        assert!(raw_val["motion"][slot].get("deform").is_none(), "{slot}");
    }
    assert!(raw_val["reactions"].get("mechanism").is_none());
    assert!(raw_val.get("skins").is_none());

    // Separately cover `motion.window_concertina` (mutually exclusive with
    // `window_drag`) alongside a reactive background (`wave_field`, mutually
    // exclusive with `living_background`).
    let mut concertina = original_json("acme-concertina", "Acme Concertina");
    concertina["wave_field"] = json!({
        "crest": "#95cdd2",
        "swell": "#276781",
        "trough": "#010e23",
        "speed": 40.0,
        "damping": 1.5,
        "displacement": 0.2,
    });
    concertina["motion"]["window_concertina"] = json!({
        "panels": 6,
        "compression": 0.45,
        "reach": 48.0,
        "shade": 0.2,
    });
    let concertina_res = convert_legacy_theme(&serde_json::to_vec(&concertina).unwrap())
        .expect("concertina converts");
    assert_converted_valid_and_readable(&concertina_res, true);
    assert!(concertina_res
        .report
        .warnings
        .iter()
        .any(|w| w.contains("wave_field")));
    assert!(concertina_res
        .report
        .warnings
        .iter()
        .any(|w| w.contains("motion.window_concertina")));
}

#[test]
fn cli_writes_bundle_atomically_and_enforces_safety_guards() {
    let tmp = TempDir::new("cli");
    let mut theme = original_json("acme-cli-theme", "Acme CLI Theme");
    theme["skins"] = json!({ "button": "bevelled" });
    theme["living_background"] = legacy_living_bg_json("lava");
    theme["motion"]["window_open"] =
        reveal_json(200, Some(legacy_window_effect_json("wipe")), None);
    let input_path = tmp.path().join("legacy-theme.json");
    seeddesk_atomic_file::write(&input_path, serde_json::to_vec_pretty(&theme).unwrap())
        .expect("write input theme");

    // 1. Dry-run creates nothing.
    let dry_out = tmp.path().join("dry-out");
    let summary = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        dry_out.as_os_str().to_owned(),
        OsString::from("--dry-run"),
    ])
    .expect("dry run succeeds");
    assert!(summary.contains("Dry run"), "{summary}");
    assert!(!dry_out.exists(), "dry run must not create output-dir");

    // 2. Real write emits theme.json + materials/*.wgsl atomically.
    let out_dir = tmp.path().join("bundle-out");
    let summary = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out_dir.as_os_str().to_owned(),
    ])
    .expect("cli conversion succeeds");
    assert!(summary.contains("Converted theme written"), "{summary}");
    let written_json = fs::read_to_string(out_dir.join("theme.json")).expect("read theme.json");
    let parsed = repository::validate_theme("acme-cli-theme", &written_json)
        .expect("cli output passes validate_theme");
    let bundle = parsed.bundle.as_ref().expect("bundle present");
    for mat in &bundle.materials {
        let bytes = fs::read(out_dir.join(&mat.wgsl_path)).expect("read wgsl sidecar");
        assert_eq!(sha256_hex(&bytes), mat.sha256);
    }

    // 3. Refuses to overwrite non-empty output-dir without --force.
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out_dir.as_os_str().to_owned(),
    ])
    .expect_err("non-empty output dir without --force must fail");
    assert!(err.contains("--force"), "{err}");

    // 4. Succeeds with --force (and rejects retired --strip-legacy flag).
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out_dir.as_os_str().to_owned(),
        OsString::from("--force"),
        OsString::from("--strip-legacy"),
    ])
    .expect_err("--strip-legacy flag is retired");
    assert!(err.contains("Unknown argument"), "{err}");

    run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out_dir.as_os_str().to_owned(),
        OsString::from("--force"),
    ])
    .expect("cli overwrite with --force succeeds");
    let stripped_json = fs::read_to_string(out_dir.join("theme.json")).expect("read stripped");
    let stripped_val: Value = serde_json::from_str(&stripped_json).expect("stripped JSON");
    assert!(stripped_val["motion"]["window_open"]
        .get("effect")
        .is_none_or(Value::is_null));

    // 5. Refuses symlink input and symlink output directory.
    let link_in = tmp.path().join("link-in.json");
    symlink(&input_path, &link_in).expect("create input symlink");
    let err = run_cli_args([
        OsString::from("--input"),
        link_in.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        tmp.path().join("from-link").as_os_str().to_owned(),
    ])
    .expect_err("symlink input must be refused");
    assert!(err.contains("symbolic link"), "{err}");

    let link_out = tmp.path().join("link-out");
    symlink(&out_dir, &link_out).expect("create output symlink");
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        link_out.as_os_str().to_owned(),
        OsString::from("--force"),
    ])
    .expect_err("symlink output dir must be refused");
    assert!(err.contains("symbolic link"), "{err}");

    // 6. Refuses directory as --input and oversized --input.
    let err = run_cli_args([
        OsString::from("--input"),
        out_dir.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        tmp.path().join("from-dir").as_os_str().to_owned(),
    ])
    .expect_err("directory input must be refused");
    assert!(err.contains("regular file"), "{err}");

    let big_in = tmp.path().join("oversized.json");
    seeddesk_atomic_file::write(&big_in, vec![b' '; MAX_THEME_BYTES + 1]).expect("write oversized");
    let err = run_cli_args([
        OsString::from("--input"),
        big_in.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        tmp.path().join("from-big").as_os_str().to_owned(),
    ])
    .expect_err("oversized file input must be refused");
    assert!(err.contains("512 KiB"), "{err}");
}

#[test]
fn unlit_burn_is_stripped_with_manual_migration_warning() {
    // Plain unlit burn: required ember/scorch/edge/grain only; spread/flame/smoke/shimmer/ash/brown are all omitted (0).
    let unlit_burn = json!({
        "name": "burn",
        "parameters": {
            "ember": "#f07828",
            "scorch": "#231610",
            "edge": 0.08,
            "grain": 32.0,
        },
    });
    let mut theme = original_json("acme-unlit-burn", "Acme Unlit Burn");
    theme["motion"]["window_close"] = reveal_json(500, Some(unlit_burn), None);
    let bytes = serde_json::to_vec(&theme).expect("serialize unlit burn");

    let converted = convert_legacy_theme(&bytes).expect("unlit burn theme converts cleanly");
    let parsed = assert_converted_valid_and_readable(&converted, true);
    let out_val: Value = serde_json::from_str(&converted.theme_json).expect("output JSON");
    assert!(
        out_val["motion"]["window_close"]
            .get("effect")
            .is_none_or(Value::is_null),
        "unlit burn must be stripped so output parses under Theme::parse"
    );
    assert!(
        parsed
            .motion
            .window_close
            .expect("window_close kept")
            .effect_material
            .is_none(),
        "unlit burn must not emit effect_material"
    );
    assert!(
        parsed.bundle.is_none(),
        "unlit burn must not create a bundle"
    );
    assert!(converted.sidecar_files.is_empty());
    assert!(
        converted
            .report
            .warnings
            .iter()
            .any(|w| w.contains("unlit") && w.contains("burn")),
        "expected unlit burn warning: {:?}",
        converted.report.warnings
    );

    // Contrasting lit burn (flame > 0) converts cleanly to paper-burn.wgsl.
    let lit_burn = json!({
        "name": "burn",
        "parameters": {
            "ember": "#f07828",
            "scorch": "#231610",
            "edge": 0.08,
            "grain": 32.0,
            "flame": 0.6,
        },
    });
    theme["motion"]["window_close"] = reveal_json(500, Some(lit_burn), None);
    let lit_converted =
        convert_legacy_theme(&serde_json::to_vec(&theme).expect("serialize lit burn"))
            .expect("lit burn converts");
    let lit_parsed = assert_converted_valid_and_readable(&lit_converted, true);
    assert!(lit_parsed
        .motion
        .window_close
        .unwrap()
        .effect_material
        .is_some());
    assert_eq!(
        lit_parsed.bundle.as_ref().unwrap().materials[0].sha256,
        sha256_hex(include_bytes!(
            "../../themes/paper/materials/paper-burn.wgsl"
        ))
    );
}

#[test]
fn rolling_scanlines_is_removed_with_warning_and_draw_overlay_is_scoped() {
    let mut rolling_scanlines = legacy_screen_effect_json("scanlines");
    rolling_scanlines["parameters"]["speed"] = json!(1.5);

    let mut theme = original_json("acme-rolling-scanlines", "Acme Rolling Scanlines");
    theme["effect"] = json!([rolling_scanlines, legacy_screen_effect_json("vignette")]);

    let converted = convert_legacy_theme(&serde_json::to_vec(&theme).expect("serialize"))
        .expect("rolling scanlines + vignette converts cleanly");
    let parsed = assert_converted_valid_and_readable(&converted, true);
    let out_val: Value = serde_json::from_str(&converted.theme_json).expect("output JSON");

    // Rolling scanlines is removed with legacy `effect`; vignette converts to ScreenPost.
    assert!(out_val.get("effect").is_none_or(Value::is_null));
    let screen_posts: Vec<_> = parsed
        .bundle
        .as_ref()
        .expect("bundle emitted for vignette")
        .materials
        .iter()
        .filter(|m| m.role == BundleMaterialRole::ScreenPost)
        .collect();
    assert_eq!(screen_posts.len(), 1);
    assert_eq!(screen_posts[0].id, "legacy-post-vignette");
    assert!(converted
        .report
        .warnings
        .iter()
        .any(|w| w.contains("scanlines") && w.contains("rolling") && w.contains("it is removed")));
    assert!(converted
        .report
        .warnings
        .iter()
        .any(|w| w.contains("draw_overlay")));

    // When no ScreenPost material is emitted (e.g., living_background only), no draw_overlay warning appears.
    let mut bg_only = original_json("acme-bg-only", "Acme Bg Only");
    bg_only["living_background"] = legacy_living_bg_json("lava");
    let bg_converted =
        convert_legacy_theme(&serde_json::to_vec(&bg_only).expect("serialize bg only"))
            .expect("bg-only converts");
    assert_converted_valid_and_readable(&bg_converted, true);
    assert!(!bg_converted
        .report
        .warnings
        .iter()
        .any(|w| w.contains("draw_overlay")));
}

#[test]
fn compact_json_fallback_keeps_large_converted_theme_under_512_kib() {
    // Strip declarative layers and bundle from the largest shipped theme and
    // rename it to an unknown external theme name: converting it back produces
    // > 512 KiB when pretty-printed, engaging the compact JSON fallback cleanly.
    let shipped = SHIPPED
        .iter()
        .find(|entry| entry.name == "vitrail")
        .expect("vitrail ships");
    let mut theme: Value = serde_json::from_str(shipped.file).expect("vitrail JSON");
    let obj = theme.as_object_mut().expect("theme object");
    obj.insert("name".to_owned(), json!("acme-large-declarative"));
    obj.insert("label".to_owned(), json!("Acme Large Declarative"));
    obj.remove("bundle");
    restore_legacy_names(obj, "vitrail");

    let input = serde_json::to_vec(&theme).expect("serialize legacy large theme");
    assert!(input.len() < MAX_THEME_BYTES);

    let converted =
        convert_legacy_theme(&input).expect("large theme converts via compact JSON fallback");
    assert!(
        converted.report.used_compact_json,
        "expected compact JSON fallback to engage"
    );
    assert!(converted.theme_json.len() <= MAX_THEME_BYTES);
    assert!(!converted.theme_json.contains("\n  "));

    let parsed = assert_converted_valid_and_readable(&converted, true);
    let pretty_len = serde_json::to_string_pretty(&parsed)
        .expect("pretty serialize")
        .len();
    assert!(
        pretty_len > MAX_THEME_BYTES,
        "test must genuinely exceed 512 KiB when pretty-printed (got {pretty_len})"
    );
}

#[test]
fn cli_help_exits_ok_and_invalid_args_fail_cleanly() {
    for flag in ["--help", "-h"] {
        let out = run_cli_args([OsString::from(flag)]).expect("help flag returns Ok");
        assert!(out.contains("Usage: seeddesk-theme-convert"), "{out}");
    }

    let cases: &[&[&str]] = &[
        &[],
        &["--input", "a.json"],
        &["--output-dir", "out"],
        &["--input"],
        &["--output-dir"],
        &["--input", "", "--output-dir", "out"],
        &["--input", "a.json", "--output-dir", ""],
        &[
            "--input",
            "a.json",
            "--input",
            "b.json",
            "--output-dir",
            "out",
        ],
        &[
            "--input",
            "a.json",
            "--output-dir",
            "out1",
            "--output-dir",
            "out2",
        ],
        &["--input", "a.json", "--output-dir", "out", "--bogus"],
    ];
    for args in cases {
        let err = run_cli_args(args.iter().map(OsString::from))
            .expect_err(&format!("expected error for args {args:?}"));
        assert!(err.contains("Usage:"), "missing usage for {args:?}: {err}");
    }
}

#[test]
fn cli_preserves_and_verifies_existing_bundle_sidecars_across_directories() {
    let tmp = TempDir::new("cli-sidecars");
    let src_dir = tmp.path().join("src-theme");
    fs::create_dir_all(src_dir.join("materials")).expect("create src materials");
    fs::create_dir_all(src_dir.join("assets")).expect("create src assets");
    fs::create_dir_all(src_dir.join("wasm")).expect("create src wasm");

    let custom_wgsl = b"// custom surface material\n";
    let custom_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"/>";
    let custom_font = b"OTTO-fake-font-bytes";
    let custom_tex = b"PNG-fake-texture-bytes";
    let custom_wasm = b"\x00asm\x01\x00\x00\x00";

    seeddesk_atomic_file::write(src_dir.join("materials/custom-surface.wgsl"), custom_wgsl)
        .expect("write custom wgsl");
    seeddesk_atomic_file::write(src_dir.join("assets/emblem.svg"), custom_svg)
        .expect("write custom svg");
    seeddesk_atomic_file::write(src_dir.join("assets/ui.ttf"), custom_font)
        .expect("write custom font");
    seeddesk_atomic_file::write(src_dir.join("assets/backdrop.png"), custom_tex)
        .expect("write custom tex");
    seeddesk_atomic_file::write(src_dir.join("wasm/deco.wasm"), custom_wasm)
        .expect("write custom wasm");

    let mut theme = original_json("acme-bundled-cli", "Acme Bundled CLI");
    theme["effect"] = json!([legacy_screen_effect_json("vignette")]);
    let bundle = ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![
            BundleAsset {
                id: "emblem".to_owned(),
                kind: BundleAssetKind::Svg,
                path: "assets/emblem.svg".to_owned(),
                sha256: sha256_hex(custom_svg),
                max_bytes: 4096,
            },
            BundleAsset {
                id: "ui-font".to_owned(),
                kind: BundleAssetKind::Font,
                path: "assets/ui.ttf".to_owned(),
                sha256: sha256_hex(custom_font),
                max_bytes: 4096,
            },
            BundleAsset {
                id: "backdrop".to_owned(),
                kind: BundleAssetKind::Texture,
                path: "assets/backdrop.png".to_owned(),
                sha256: sha256_hex(custom_tex),
                max_bytes: 4096,
            },
        ],
        materials: vec![BundleMaterial {
            id: "custom-surface".to_owned(),
            role: BundleMaterialRole::SurfaceMaterial,
            wgsl_path: "materials/custom-surface.wgsl".to_owned(),
            sha256: sha256_hex(custom_wgsl),
            ping_pong_id: None,
            ping_pong_format: None,
            ping_pong_scale: None,
            read_ping_pong_id: None,
            quality_cost: 2,
            kept_under_reduce_motion: true,
            uniforms: [0.0; 16],
            uses_clock: false,
            uses_pointer: false,
            uses_rain: false,
            reads_screen: false,
        }],
        wasm: Some(BundleWasmModule {
            path: "wasm/deco.wasm".to_owned(),
            sha256: sha256_hex(custom_wasm),
            max_fuel_per_frame: 100_000,
            max_memory_bytes: 65_536,
            origin: WasmOriginPolicy::PrecompiledWithApproval {
                artifact_sha256: sha256_hex(custom_wasm),
                source_url: "https://example.invalid/deco".to_owned(),
            },
            uses_pointer: false,
            deforms_windows: false,
            chrome_slots: Vec::new(),
            links_controls: false,
            allowed_layers: vec![WasmDecorationLayer::AmbientForeground],
        }),
        accent: Some(BundleAccentSpec {
            emblem_asset: Some("emblem".to_owned()),
            emblem_opacity: 0.2,
            frame: None,
            plinth: None,
        }),
        background_image: Some(BundleBackgroundImage {
            asset: "backdrop".to_owned(),
            rotate_portrait: false,
        }),
        fonts: BundleFonts {
            interface: Some("ui-font".to_owned()),
            heading: None,
            display: None,
            monospace: None,
        },
    };
    theme["bundle"] = serde_json::to_value(&bundle).expect("serialize bundle");

    let src_manifest = src_dir.join("theme.json");
    seeddesk_atomic_file::write(&src_manifest, serde_json::to_vec_pretty(&theme).unwrap())
        .expect("write src theme.json");

    // 1. First CLI conversion into a fresh output directory copies all 5 existing sidecars + emits vignette WGSL.
    let out1 = tmp.path().join("upgraded-1");
    let summary1 = run_cli_args([
        OsString::from("--input"),
        src_manifest.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out1.as_os_str().to_owned(),
    ])
    .expect("first bundled CLI conversion succeeds");
    assert!(
        summary1.contains("5 preserved bundle sidecar(s)"),
        "{summary1}"
    );
    assert_eq!(
        fs::read(out1.join("materials/custom-surface.wgsl")).unwrap(),
        custom_wgsl
    );
    assert_eq!(
        fs::read(out1.join("assets/emblem.svg")).unwrap(),
        custom_svg
    );
    assert_eq!(fs::read(out1.join("assets/ui.ttf")).unwrap(), custom_font);
    assert_eq!(
        fs::read(out1.join("assets/backdrop.png")).unwrap(),
        custom_tex
    );
    assert_eq!(fs::read(out1.join("wasm/deco.wasm")).unwrap(), custom_wasm);
    let parsed1 = Theme::parse(&fs::read_to_string(out1.join("theme.json")).unwrap())
        .expect("upgraded manifest parses");
    assert_eq!(parsed1.bundle.as_ref().unwrap().materials.len(), 2);

    // 2. Re-converting the already-bundled output into a brand-new directory preserves ALL 6 sidecars.
    let out2 = tmp.path().join("upgraded-2");
    let summary2 = run_cli_args([
        OsString::from("--input"),
        out1.join("theme.json").as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out2.as_os_str().to_owned(),
    ])
    .expect("re-conversion of bundled theme succeeds");
    assert!(summary2.contains("0 change(s)"), "{summary2}");
    assert!(
        summary2.contains("6 preserved bundle sidecar(s)"),
        "{summary2}"
    );
    let bundle2 = Theme::parse(&fs::read_to_string(out2.join("theme.json")).unwrap())
        .expect("re-converted manifest parses")
        .bundle
        .expect("bundle preserved");
    for mat in &bundle2.materials {
        let bytes = fs::read(out2.join(&mat.wgsl_path)).expect("material copied");
        assert_eq!(sha256_hex(&bytes), mat.sha256);
    }
    for asset in &bundle2.assets {
        let bytes = fs::read(out2.join(&asset.path)).expect("asset copied");
        assert_eq!(sha256_hex(&bytes), asset.sha256);
    }
    let wasm2 = bundle2.wasm.expect("wasm preserved");
    assert_eq!(
        sha256_hex(&fs::read(out2.join(&wasm2.path)).expect("wasm copied")),
        wasm2.sha256
    );

    // 3. Corrupted source sidecar (SHA-256 mismatch) fails cleanly without creating output dir.
    seeddesk_atomic_file::write(src_dir.join("assets/ui.ttf"), b"tampered-font-bytes")
        .expect("corrupt font");
    let bad_hash_out = tmp.path().join("bad-hash-out");
    let err = run_cli_args([
        OsString::from("--input"),
        src_manifest.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        bad_hash_out.as_os_str().to_owned(),
    ])
    .expect_err("SHA-256 mismatch on existing sidecar must fail");
    assert!(err.contains("SHA-256"), "{err}");
    assert!(!bad_hash_out.exists());

    // 4. Missing source sidecar fails cleanly without creating output dir.
    fs::remove_file(src_dir.join("assets/ui.ttf")).expect("remove font");
    let missing_out = tmp.path().join("missing-out");
    let err = run_cli_args([
        OsString::from("--input"),
        src_manifest.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        missing_out.as_os_str().to_owned(),
    ])
    .expect_err("missing existing sidecar must fail");
    assert!(err.contains("assets/ui.ttf"), "{err}");
    assert!(!missing_out.exists());

    // 5. Symlinked source sidecar inside input bundle is refused cleanly.
    let outside_font = tmp.path().join("outside.ttf");
    seeddesk_atomic_file::write(&outside_font, custom_font).expect("write outside font");
    symlink(&outside_font, src_dir.join("assets/ui.ttf")).expect("symlink source sidecar");
    let link_sidecar_out = tmp.path().join("link-sidecar-out");
    let err = run_cli_args([
        OsString::from("--input"),
        src_manifest.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        link_sidecar_out.as_os_str().to_owned(),
    ])
    .expect_err("symlinked source sidecar must be refused");
    assert!(err.contains("symbolic link"), "{err}");
    assert!(!link_sidecar_out.exists());
}

#[test]
fn cli_refuses_trailing_slash_symlinks_ancestors_in_dir_hazards_and_fifo() {
    let tmp = TempDir::new("cli-hardening");
    let mut theme = original_json("acme-cli-hardening", "Acme CLI Hardening");
    theme["living_background"] = legacy_living_bg_json("lava");
    let input_path = tmp.path().join("theme.json");
    seeddesk_atomic_file::write(&input_path, serde_json::to_vec_pretty(&theme).unwrap())
        .expect("write input theme");

    // 1. Trailing-slash symlink (`link/`), trailing `/.` (`link/.`), and symlinked ancestor (`link/sub`).
    let real_target = tmp.path().join("real-target");
    fs::create_dir_all(&real_target).expect("create real target");
    let link_dir = tmp.path().join("link-dir");
    symlink(&real_target, &link_dir).expect("create dir symlink");

    let mut link_slash = link_dir.as_os_str().to_owned();
    link_slash.push("/");
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        link_slash,
        OsString::from("--force"),
    ])
    .expect_err("trailing-slash symlink output-dir must be refused");
    assert!(err.contains("symbolic link"), "{err}");

    let mut link_dot = link_dir.as_os_str().to_owned();
    link_dot.push("/.");
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        link_dot,
        OsString::from("--force"),
    ])
    .expect_err("trailing /. symlink output-dir must be refused");
    assert!(err.contains("symbolic link"), "{err}");

    let nested_under_link = link_dir.join("nested-child");
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        nested_under_link.as_os_str().to_owned(),
    ])
    .expect_err("symlinked ancestor component in output-dir must be refused");
    assert!(err.contains("symbolic link"), "{err}");
    assert!(
        !real_target.join("nested-child").exists(),
        "must not create subdirectory through symlinked ancestor"
    );

    // 2. Symlink directory inside `--output-dir` (`out/materials -> outside`).
    let outside_dir = tmp.path().join("outside-materials");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let out_with_link_subdir = tmp.path().join("out-link-subdir");
    fs::create_dir_all(&out_with_link_subdir).expect("create out dir");
    symlink(&outside_dir, out_with_link_subdir.join("materials")).expect("symlink materials");
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out_with_link_subdir.as_os_str().to_owned(),
        OsString::from("--force"),
    ])
    .expect_err("symlink subdir inside output-dir must be refused");
    assert!(err.contains("symbolic link"), "{err}");
    assert!(
        fs::read_dir(&outside_dir).unwrap().next().is_none(),
        "must not write into symlinked outside directory"
    );

    // 3. Symlink file at `theme.json` inside `--output-dir` is refused before writing any sidecars.
    let outside_file = tmp.path().join("outside-manifest.json");
    seeddesk_atomic_file::write(&outside_file, b"sentinel").expect("write outside sentinel");
    let out_with_link_manifest = tmp.path().join("out-link-manifest");
    fs::create_dir_all(&out_with_link_manifest).expect("create out dir");
    symlink(&outside_file, out_with_link_manifest.join("theme.json")).expect("symlink theme.json");
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out_with_link_manifest.as_os_str().to_owned(),
        OsString::from("--force"),
    ])
    .expect_err("symlink theme.json inside output-dir must be refused");
    assert!(err.contains("symbolic link"), "{err}");
    assert_eq!(fs::read(&outside_file).unwrap(), b"sentinel");
    assert!(
        !out_with_link_manifest.join("materials").exists(),
        "preflight must reject symlink theme.json before creating materials/"
    );

    // 4. Non-directory `materials` file inside `--output-dir` is refused.
    let out_with_file_materials = tmp.path().join("out-file-materials");
    fs::create_dir_all(&out_with_file_materials).expect("create out dir");
    seeddesk_atomic_file::write(out_with_file_materials.join("materials"), b"not a dir")
        .expect("write regular file named materials");
    let err = run_cli_args([
        OsString::from("--input"),
        input_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        out_with_file_materials.as_os_str().to_owned(),
        OsString::from("--force"),
    ])
    .expect_err("non-directory materials inside output-dir must be refused");
    assert!(err.contains("not a directory"), "{err}");

    // 5. FIFO input is refused immediately without blocking.
    let fifo_path = tmp.path().join("input.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("spawn mkfifo");
    assert!(status.success(), "mkfifo failed");
    let err = run_cli_args([
        OsString::from("--input"),
        fifo_path.as_os_str().to_owned(),
        OsString::from("--output-dir"),
        tmp.path().join("from-fifo").as_os_str().to_owned(),
    ])
    .expect_err("FIFO input must be refused immediately");
    assert!(err.contains("regular file"), "{err}");
}

#[test]
fn motion_deform_is_stripped_and_warned_across_all_motion_slots() {
    let mut theme = original_json("acme-non-window-deform", "Acme Non-Window Deform");
    theme["motion"]["menu_open"] = reveal_json(
        180,
        None,
        Some(json!({ "name": "genie", "parameters": { "pinch": 0.4 } })),
    );
    theme["motion"]["window_open"] = reveal_json(
        220,
        None,
        Some(json!({ "name": "genie", "parameters": { "pinch": 0.5 } })),
    );

    let input = serde_json::to_vec(&theme).expect("serialize");
    let converted = convert_legacy_theme(&input).expect("conversion succeeds");
    assert_converted_valid_and_readable(&converted, true);
    let out_val: Value = serde_json::from_str(&converted.theme_json).expect("output JSON");
    assert!(out_val["motion"]["menu_open"].get("deform").is_none());
    assert!(out_val["motion"]["window_open"].get("deform").is_none());
    assert!(
        converted
            .report
            .warnings
            .iter()
            .any(|w| w.contains("motion.menu_open.deform")),
        "expected warning for motion.menu_open.deform: {:?}",
        converted.report.warnings
    );
    assert!(
        converted
            .report
            .converted
            .iter()
            .any(|c| c.contains("removed legacy motion.menu_open.deform")),
        "expected converted record for motion.menu_open.deform: {:?}",
        converted.report.converted
    );
}

/// An older build's shell flourishes are stripped from every transition with a warning naming
/// each one, and the upgraded theme reads without them.
#[test]
fn legacy_flourishes_are_stripped_with_a_warning() {
    let mut theme = original_json("acme-flourish", "Acme Flourish");
    let mut opening = reveal_json(200, None, None);
    opening["flourish"] = json!("paper_roll");
    theme["motion"]["window_open"] = opening;
    let mut minimise = minimise_json(None, None);
    minimise["flourish"] = json!("beam");
    theme["motion"]["window_minimise"] = minimise;
    let input = serde_json::to_vec(&theme).expect("serialize");
    assert!(
        Theme::parse(std::str::from_utf8(&input).expect("UTF-8")).is_err(),
        "this build refuses a flourish it no longer draws"
    );
    let converted = convert_legacy_theme(&input).expect("conversion succeeds");
    assert_converted_valid_and_readable(&converted, true);
    let written: Value = serde_json::from_str(&converted.theme_json).expect("JSON");
    for slot in ["window_open", "window_minimise"] {
        assert!(written["motion"][slot].get("flourish").is_none(), "{slot}");
    }
    for (slot, name) in [("window_open", "paper_roll"), ("window_minimise", "beam")] {
        assert!(
            converted
                .report
                .warnings
                .iter()
                .any(|warning| warning.contains(&format!("motion.{slot}.flourish ({name})"))),
            "{slot}: {:?}",
            converted.report.warnings
        );
    }
}
