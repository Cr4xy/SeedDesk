//! Pre-resolved theme published alongside preferences so applications built before a theme or some
//! of its roles existed can still draw it.

use super::daylight::Step;
use super::{named, Reactions, SkinRecipes, Theme, FILE_SCHEMA};
use crate::appearance::{Accent, Preferences};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The version of the published document's format. A reader refuses a
/// document of another version and resolves the theme itself instead.
pub const PUBLISHED_SCHEMA: u32 = 1;

pub const MAX_PUBLISHED_BYTES: u64 = 4 * 1024 * 1024;

/// Resolved theme published in theme.json beside preferences.json with its source theme name and
/// accent.
/// Readers only apply it while Published::describes matches preferences, preventing stale documents
/// from overriding the active choice.
#[derive(Clone, Debug, PartialEq)]
pub struct Published {
    pub accent: Accent,
    pub theme: Theme,
}

// A theme file cannot write a NaN, so every length one holds equals itself.
impl Eq for Published {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document<T> {
    schema: u32,
    accent: Accent,
    theme: T,
}

impl Published {
    /// What the generation publishes for `preferences`: this build's own copy
    /// of the chosen theme, or Original in place of one it does not ship,
    /// with the accent resolved into it.
    #[must_use]
    pub fn of(preferences: &Preferences) -> Self {
        Self::of_at(preferences, Step::DAY)
    }

    /// Resolves preferences at daylight step, forcing day mode under high contrast.
    #[must_use]
    pub fn of_at(preferences: &Preferences, step: Step) -> Self {
        let theme = Theme::chosen(preferences, None);
        let step = if preferences.high_contrast {
            Step::DAY
        } else {
            step
        };
        // A theme is validated as it is read, and its every step with it.
        let theme = theme.clone().at_daylight(step).unwrap_or(theme);
        Self {
            accent: preferences.accent,
            theme,
        }
    }

    #[must_use]
    pub fn describes(&self, preferences: &Preferences) -> bool {
        self.accent == preferences.accent && self.theme.name == preferences.theme.as_str()
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        // Omit `bundle` from published theme.json: applications never consume
        // bundles from the published file, and `Published::read`'s object
        // overlay replaces arrays whole so newer fields inside
        // `bundle.materials` would trigger `deny_unknown_fields` on older
        // builds and refuse the whole published theme.
        let without_bundle;
        let theme = if self.theme.bundle.is_some() {
            without_bundle = Theme {
                bundle: None,
                ..self.theme.clone()
            };
            &without_bundle
        } else {
            &self.theme
        };
        let mut bytes = serde_json::to_vec_pretty(&Document {
            schema: PUBLISHED_SCHEMA,
            accent: self.accent,
            theme,
        })
        .map_err(|error| format!("The theme could not be written down: {error}"))?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Overlays published values onto the local base theme; strips `daylight` because the publisher
    /// already turned the palette.
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let document: Document<Value> = serde_json::from_slice(bytes)
            .map_err(|error| format!("The published theme could not be read: {error}"))?;
        if document.schema != PUBLISHED_SCHEMA {
            return Err("The published theme was written by another SeedDesk version.".into());
        }
        let Value::Object(mut written) = document.theme else {
            return Err("The published theme holds no theme.".into());
        };
        let name = written
            .get("name")
            .and_then(Value::as_str)
            .ok_or("The published theme has no name.")?;
        let known = named(name);
        let unknown = known.is_none();
        let mut base = known.unwrap_or_else(Theme::original);
        // Never fall back to local recipes or reactions: controls would disagree with the
        // desktop's, and a document without reactions reacts to nothing. What the document has of
        // them is set on the merged theme as it was read, and judged there with everything else.
        base.skin_recipes = SkinRecipes::default();
        base.reactions = Reactions::NONE;
        let mut merged = serde_json::to_value(&base)
            .map_err(|error| format!("The theme could not be written down: {error}"))?;
        let Value::Object(target) = &mut merged else {
            return Err("A theme is always written as an object.".into());
        };
        written.remove("daylight");
        target.remove("daylight");
        // Applications never consume bundles from published theme.json; keep
        // this build's own base bundle so newer bundle fields inside arrays
        // never trip `deny_unknown_fields`.
        written.remove("bundle");
        // Strip what older SeedDesk builds published and this one no longer reads, so
        // `deny_unknown_fields` never refuses their documents.
        strip_retired(&mut written);
        // Original's values for these belong on Original's grounds. A theme this build does not
        // ship, published without them, gets ones chosen for its own grounds as it is read.
        if unknown {
            let published = written
                .get("palette")
                .and_then(|palette| palette.get("widgets"));
            if let Some(widgets) = target
                .get_mut("palette")
                .and_then(|palette| palette.get_mut("widgets"))
                .and_then(Value::as_object_mut)
            {
                for role in super::widgets::MAY_BE_LEFT_OUT {
                    // `overlay` fills only what stands here, so one it was published with stays.
                    if published.is_none_or(|published| published.get(role).is_none()) {
                        widgets.remove(role);
                    }
                }
            }
        }
        // Never inherit or key-merge a local `icons.pointer.pack`: extract it before `overlay`
        // and install it whole afterwards only if it deserializes and validates cleanly.
        let written_pointer_pack = detach_pointer_pack(target, &mut written);
        // A layout is taken whole or not at all: one half-read would mix this build's arrangement
        // with the publisher's, and one this build cannot read leaves Original's. Never fall back
        // to the local theme's, which the desktop is not drawing.
        target.remove("layout");
        if let Some(layout) = written.remove("layout").filter(|layout| {
            super::layout::ShellLayout::deserialize(layout)
                .is_ok_and(|read| read.validate().is_ok())
        }) {
            target.insert("layout".into(), layout);
        }
        // One this build cannot draw leaves its control to the standard skin.
        let recipes = written
            .remove("skin_recipes")
            .map(SkinRecipes::readable)
            .unwrap_or_default();
        let scenes = written.remove("scenes").map(playable_scenes);
        known_window_parameters(&mut written);
        let reactions = written
            .remove("reactions")
            .map(|reactions| Reactions::readable(&reactions))
            .unwrap_or_default();
        // Particles are taken whole, as far as this build can draw them: an
        // emitter a newer SeedDesk writes in a form this one cannot read is
        // passed over rather than refusing the theme.
        let particles = written
            .remove("particles")
            .map(super::particles::Particles::drawable);
        // A sound is a tagged definition, rather than a bag of colour roles:
        // switching from silent to synthesis must carry the whole variant.
        if let Some(sounds) = written.remove("sounds") {
            let Value::Object(sounds) = sounds else {
                return Err("The published theme's sounds could not be read.".into());
            };
            if let Some(Value::Object(target_sounds)) = target.get_mut("sounds") {
                let base_bundle = base.bundle.as_ref();
                let sample_known = |sound: &super::sounds::Sound| -> bool {
                    if unknown {
                        return true;
                    }
                    match sound {
                        super::sounds::Sound::Sample { asset, .. } => {
                            base_bundle.is_some_and(|bundle| bundle.audio_asset(asset).is_some())
                        }
                        _ => true,
                    }
                };
                for event in super::sounds::Event::ALL {
                    // A sound a newer SeedDesk writes in a form this build
                    // cannot read — such as a waveform it lacks or a sample
                    // asset absent from this build's shipped bundle — keeps
                    // this build's own rather than refusing the whole theme.
                    if let Some(sound) = sounds.get(event.name()).filter(|sound| {
                        serde_json::from_value::<super::sounds::Sound>((*sound).clone())
                            .is_ok_and(|parsed| sample_known(&parsed))
                    }) {
                        target_sounds.insert(event.name().into(), sound.clone());
                    }
                }
                // The bed and keystrokes are taken whole on the same terms;
                // a theme published without them has none.
                let ambient = sounds.get("ambient").filter(|ambient| {
                    serde_json::from_value::<super::sounds::Ambient>((*ambient).clone()).is_ok_and(
                        |parsed| {
                            parsed
                                .layers
                                .iter()
                                .all(|layer| layer.sounds.iter().all(&sample_known))
                        },
                    )
                });
                let typing = sounds.get("typing").filter(|typing| {
                    serde_json::from_value::<super::sounds::Typing>((*typing).clone()).is_ok_and(
                        |parsed| {
                            sample_known(&parsed.ordinary)
                                && [&parsed.enter, &parsed.backspace, &parsed.space]
                                    .into_iter()
                                    .flatten()
                                    .all(&sample_known)
                        },
                    )
                });
                for (name, value) in [("ambient", ambient), ("typing", typing)] {
                    match value {
                        Some(value) => target_sounds.insert(name.into(), value.clone()),
                        None if sounds.contains_key(name) => None,
                        None => target_sounds.remove(name),
                    };
                }
            }
        }
        // Transitions are taken atomically (including ones absent from this build's base);
        // unreadable newer definitions keep this build's own rather than refusing the theme.
        if let (Some(Value::Object(motion)), Some(Value::Object(base))) =
            (written.remove("motion"), target.get_mut("motion"))
        {
            take_readable_motion(base, motion);
        }
        make_room_for_pointer_decorations(target, &written);
        overlay(target, written);
        install_readable_pointer_pack(target, written_pointer_pack);
        if let Some(scenes) = scenes {
            target.insert("scenes".into(), scenes);
        }
        if let Some(particles) = particles {
            target.insert(
                "particles".into(),
                serde_json::to_value(particles)
                    .map_err(|error| format!("The theme could not be written down: {error}"))?,
            );
        }
        // The roles were read for this build's format, whichever the
        // publisher wrote them in.
        target.insert("schema".into(), Value::from(FILE_SCHEMA));
        let mut theme: Theme = serde_json::from_value(merged)
            .map_err(|error| format!("The published theme could not be read: {error}"))?;
        theme.skin_recipes = recipes;
        theme.reactions = reactions;
        // A face a newer SeedDesk bundles is each surface's own here.
        theme.typography.faces = theme.typography.faces.drawable();
        // Only the desktop draws a window's effect, from its own bundle: a material this build's
        // bundle lacks leaves its transition without one rather than refusing the whole theme. The
        // bundle of a theme this build does not ship is in the catalogue, against which
        // `Theme::chosen` holds the materials named here.
        if !unknown {
            theme.motion = theme.motion.with_effects_of(theme.bundle.as_ref());
        }
        theme.validate_published()?;
        Ok(Self {
            accent: document.accent,
            theme,
        })
    }
}

/// Top-level fields older SeedDesk builds published that this one neither reads nor draws.
const RETIRED_FIELDS: [&str; 20] = [
    "desktop_print",
    "effect",
    "skins",
    "living_background",
    "kinegram",
    "wave_field",
    "flow_print",
    "dimensions",
    "route",
    "puppet",
    "flock",
    "granular",
    "inlay",
    "optics",
    "braid",
    "photogram",
    "contours",
    "growth",
    "magnetism",
    "strings",
];

/// Window bends older SeedDesk builds published beside the transitions.
const RETIRED_MOTION: [&str; 3] = ["window_drag", "window_fabric", "window_concertina"];

/// Removes every field an older SeedDesk build published and this one no longer reads: the
/// retired top-level fields, the bar's gear train, the reactions' named acts and styles, the
/// scenes' names, the pointer's named shapes, the old window bends, the transitions' shell
/// flourishes and the prism sprite's name where the emitter carries its own sprite. What remains
/// is read as this build writes it.
fn strip_retired(written: &mut Map<String, Value>) {
    for field in RETIRED_FIELDS {
        written.remove(field);
    }
    if let Some(Value::Object(reactions)) = written.get_mut("reactions") {
        reactions.remove("mechanism");
        if let Some(Value::Object(notification)) = reactions.get_mut("notification") {
            notification.remove("style");
        }
        for part in ["mutator", "desktop"] {
            if let Some(Value::Object(events)) = reactions.get_mut(part) {
                for reaction in events.values_mut() {
                    if let Value::Object(reaction) = reaction {
                        reaction.remove("act");
                    }
                }
            }
        }
    }
    if let Some(Value::Object(scenes)) = written.get_mut("scenes") {
        for scene in scenes.values_mut() {
            if let Value::Object(scene) = scene {
                scene.remove("name");
            }
        }
    }
    if let Some(Value::Object(pointer)) = written
        .get_mut("icons")
        .and_then(|icons| icons.get_mut("pointer"))
    {
        pointer.remove("shapes");
    }
    if let Some(Value::Object(motion)) = written.get_mut("motion") {
        for field in RETIRED_MOTION {
            motion.remove(field);
        }
        for transition in motion.values_mut() {
            if let Value::Object(transition) = transition {
                transition.remove("deform");
                transition.remove("effect");
                transition.remove("flourish");
            }
        }
    }
    if let Some(Value::Object(particles)) = written.get_mut("particles") {
        for emitters in particles.values_mut() {
            let Value::Array(emitters) = emitters else {
                continue;
            };
            for emitter in emitters {
                let Value::Object(emitter) = emitter else {
                    continue;
                };
                if emitter.get("sprite").and_then(Value::as_str) == Some("prism")
                    && emitter.contains_key("custom_sprite")
                {
                    emitter.insert("sprite".into(), Value::from("dot"));
                }
            }
        }
    }
}

/// A published theme's scenes as this build plays them: every moment it
/// knows whose scene it can read and whose duration is within bounds.
fn playable_scenes(written: Value) -> Value {
    let Value::Object(entries) = written else {
        return Value::Object(Map::new());
    };
    let playable = super::scenes::Moment::ALL
        .into_iter()
        .filter_map(|moment| {
            let scene = entries.get(moment.name())?;
            serde_json::from_value::<super::scenes::Scene>(scene.clone())
                .ok()
                .filter(|read| read.in_bounds())
                .map(|_| (moment.name().to_owned(), scene.clone()))
        })
        .collect();
    Value::Object(playable)
}

/// Strips an `effect_material` this build cannot read or would refuse, so that the rest of its
/// transition still reads.
fn known_window_parameters(written: &mut Map<String, Value>) {
    let Some(Value::Object(motion)) = written.get_mut("motion") else {
        return;
    };
    for transition in motion.values_mut() {
        if let Value::Object(transition) = transition {
            let unreadable = transition.get("effect_material").is_some_and(|material| {
                serde_json::from_value::<super::effect_material::EffectMaterial>(material.clone())
                    .map_or(true, |material| material.validate().is_err())
            });
            if unreadable {
                transition.remove("effect_material");
            }
        }
    }
}

/// Takes every transition of a published `motion` into `base`, this build's
/// own, whole: each is tried in turn, and one this build does not know, or
/// cannot read, is passed over.
fn take_readable_motion(base: &mut Map<String, Value>, written: Map<String, Value>) {
    for (key, value) in written {
        let mut tried = base.clone();
        tried.insert(key, value);
        if serde_json::from_value::<super::motion::Motion>(Value::Object(tried.clone())).is_ok() {
            *base = tried;
        }
    }
}

fn detach_pointer_pack(
    target: &mut Map<String, Value>,
    written: &mut Map<String, Value>,
) -> Option<Value> {
    if let Some(pointer) = target
        .get_mut("icons")
        .and_then(|icons| icons.get_mut("pointer"))
        .and_then(Value::as_object_mut)
    {
        pointer.remove("pack");
    }
    written
        .get_mut("icons")
        .and_then(|icons| icons.get_mut("pointer"))
        .and_then(Value::as_object_mut)
        .and_then(|pointer| pointer.remove("pack"))
        .filter(|value| !value.is_null())
}

fn install_readable_pointer_pack(target: &mut Map<String, Value>, written_pack: Option<Value>) {
    let Some(pack_value) = written_pack else {
        return;
    };
    let Some(pointer) = target
        .get_mut("icons")
        .and_then(|icons| icons.get_mut("pointer"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let outline = pointer
        .get("outline")
        .and_then(Value::as_f64)
        .map_or(super::icons::Pointer::ORIGINAL.outline, |value| {
            value as f32
        });
    let effective_outline = outline.max(super::icons::Pointer::ORIGINAL.outline);
    if super::icons::CursorPack::deserialize(&pack_value)
        .is_ok_and(|pack| pack.validate_with_outline(effective_outline).is_ok())
    {
        pointer.insert("pack".into(), pack_value);
    }
}

/// Sets each pointer decoration the base has none of and this build can draw, as [`overlay`] fills
/// only what the base holds: a theme this build does not ship keeps those it was published with.
fn make_room_for_pointer_decorations(
    target: &mut Map<String, Value>,
    written: &Map<String, Value>,
) {
    use super::pointer_flair::{Click, Reticle, Trail};
    let Some(published) = written.get("icons").and_then(|icons| icons.get("pointer")) else {
        return;
    };
    let Some(pointer) = target
        .get_mut("icons")
        .and_then(|icons| icons.get_mut("pointer"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let mut take = |key: &str, drawable: fn(&Value) -> bool| {
        if pointer.contains_key(key) {
            return;
        }
        if let Some(value) = published.get(key).filter(|value| drawable(value)) {
            pointer.insert(key.into(), value.clone());
        }
    };
    take("click", |v| {
        Click::deserialize(v).is_ok_and(|click| click.validate().is_ok())
    });
    take("trail", |v| {
        Trail::deserialize(v).is_ok_and(|trail| trail.validate().is_ok())
    });
    take("reticle", |v| {
        Reticle::deserialize(v).is_ok_and(|reticle| reticle.validate().is_ok())
    });
}

fn overlay(target: &mut Map<String, Value>, written: Map<String, Value>) {
    for (key, value) in written {
        let Some(slot) = target.get_mut(&key) else {
            continue;
        };
        match (slot, value) {
            (Value::Object(inner), Value::Object(value)) => overlay(inner, value),
            (slot, value) => *slot = value,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::skin::Kind;
    use serde_json::json;

    fn published(name: &str) -> Published {
        Published {
            accent: Accent::ORIGINAL,
            theme: named(name).expect("it ships"),
        }
    }

    fn written(published: &Published) -> Value {
        serde_json::from_slice(&published.to_bytes().expect("it writes down")).expect("it is JSON")
    }

    fn read(document: &Value) -> Published {
        Published::read(document.to_string().as_bytes()).expect("the rest is still drawn")
    }

    /// Lit and dark nine times in what is a second or less.
    fn strobe() -> Value {
        json!([{ "draw": [{ "fill": { "color": { "fade": [{ "literal": "#ffffff" }, { "max": [
            { "sin": { "mul": ["progress", { "mul": [2, "pi"] }, 9] } }, 0] }] } } }] }])
    }

    #[test]
    fn whatever_was_tampered_with_is_refused_in_a_file_and_left_out_of_what_is_published() {
        let whole = published("vitrail");
        let document = written(&whole);
        let wide = json!([[-25, -2], [25, -2], [25, 2], [-25, 2]]);
        type Taken = fn(&mut Theme);
        let tampered: [(&str, Value, Taken); 5] = [
            (
                "/reactions/mutator/merged",
                json!({ "duration_ms": 900, "recipe": { "steps": strobe() } }),
                |theme| theme.reactions.mutator.merged = None,
            ),
            (
                "/reactions/desktop/volume/duration_ms",
                json!(60_000),
                |theme| theme.reactions.desktop.volume = None,
            ),
            (
                "/reactions/notification",
                json!({ "duration_ms": 900, "recipe": { "over": strobe() } }),
                |theme| theme.reactions.notification = None,
            ),
            ("/skin_recipes/button/ops/0/draw", json!({}), |theme| {
                let kept = Kind::ALL.into_iter().filter(|kind| *kind != Kind::Button);
                let recipes = &theme.skin_recipes;
                theme.skin_recipes = kept
                    .filter_map(|kind| Some((kind, recipes.get(kind)?.clone())))
                    .fold(SkinRecipes::default(), |all, (kind, recipe)| {
                        all.with(kind, recipe)
                    });
            }),
            (
                "/icons/pointer/pack/roles/arrow/shapes",
                json!([{ "kind": "polygon", "points": wide }]),
                |theme| theme.icons.pointer.pack = None,
            ),
        ];
        // The second time round everything else is known to be calm.
        for _ in 0..2 {
            assert_eq!(read(&document).theme.reactions, whole.theme.reactions);
            for (at, value, take) in &tampered {
                let mut file = serde_json::to_value(&whole.theme).expect("it writes down");
                Theme::parse(&file.to_string()).expect("as it ships");
                *file.pointer_mut(at).expect("it stands there") = value.clone();
                Theme::parse(&file.to_string()).expect_err(at);

                let mut published = document.clone();
                *published["theme"].pointer_mut(at).expect("it stands there") = value.clone();
                let mut left = read(&document).theme;
                take(&mut left);
                assert_eq!(read(&published).theme, left, "{at}");
            }
        }
    }

    /// A document an older SeedDesk published still carries what this build no longer reads: the
    /// skins it named, its screen effect and desktop backgrounds, the named acts, styles and scenes,
    /// the pointer's named shapes, the old window bends and the prism sprite. It is read as the
    /// same document without them.
    #[test]
    fn a_document_an_older_seeddesk_published_reads_as_it_does_without_what_was_retired() {
        let document = written(&published("vitrail"));
        let mut older = document.clone();
        let theme = older["theme"]
            .as_object_mut()
            .expect("a theme is an object");
        theme.insert(
            "skins".into(),
            json!({ "button": "vitrail", "title_bar": "vitrail" }),
        );
        theme.insert("effect".into(), Value::Null);
        theme.insert(
            "kinegram".into(),
            json!({ "motif": "rose", "colours": ["#3f7cff", "#e84878"] }),
        );
        theme.insert(
            "wave_field".into(),
            json!({ "crest": "#95cdd2", "swell": "#276781", "trough": "#010e23",
                "speed": 47.0, "damping": 1.5, "displacement": 0.25 }),
        );
        let theme = &mut older["theme"];
        theme["reactions"]["mutator"]["merged"]["act"] = json!("sweep");
        theme["reactions"]["notification"]["style"] = json!("stained_glass");
        theme["scenes"]["unlock"]["name"] = json!("rose_bloom");
        theme["icons"]["pointer"]["shapes"] = json!("cathedral");
        theme["motion"]["window_drag"] = json!({ "stiffness": 0.5, "damping": 0.3, "reach": 24 });
        theme["motion"]["window_open"]["deform"] =
            json!({ "name": "genie", "parameters": { "pinch": 0.5 } });
        theme["motion"]["window_open"]["effect"] = json!({ "name": "wipe", "parameters": { "direction": 0, "edge": "#ffffff", "glow": 0.5, "width": 12, "shade": 0.2 } });
        theme["motion"]["window_minimise"]["flourish"] = json!("cathedral");
        theme["motion"]["window_maximise"]["flourish"] = json!("cathedral");
        let emitter = &mut theme["particles"]["window_open"][0];
        assert_eq!(
            emitter["custom_sprite"], "prism",
            "Vitrail throws its own prism"
        );
        emitter["sprite"] = json!("prism");
        assert_ne!(older, document);

        assert_eq!(read(&older), read(&document));
    }

    /// Older published themes carrying pre-recipe reactions, pre-timeline scenes,
    /// `reactions.mechanism`, or a bare `prism` particle emitter without `custom_sprite` still
    /// load cleanly: `reactions.mechanism` is stripped, drawless pre-recipe reactions and
    /// pre-timeline scenes are dropped individually without disturbing sibling entries, and a bare
    /// `prism` emitter degrades to `Sprite::Unknown` rather than drawing a dot.
    #[test]
    fn older_published_pre_recipe_reactions_pre_timeline_scenes_mechanism_and_bare_prism_read_cleanly(
    ) {
        use crate::appearance::theme::particles::Sprite;

        let base = written(&published("vitrail"));
        let expected_base = read(&base);
        assert!(expected_base.theme.reactions.notification.is_some());
        assert!(expected_base.theme.reactions.mutator.merged.is_some());
        assert!(expected_base.theme.reactions.mutator.gate_passed.is_some());
        assert!(expected_base.theme.reactions.desktop.volume.is_some());
        assert!(expected_base.theme.reactions.desktop.screenshot.is_some());
        assert!(expected_base.theme.scenes.unlock.is_some());
        assert!(expected_base.theme.scenes.lock.is_some());

        // 1. `reactions.mechanism` alone is stripped cleanly with zero change to the theme.
        let mut with_mechanism = base.clone();
        with_mechanism["theme"]["reactions"]["mechanism"] = json!({
            "teeth": [10, 12, 14],
            "flywheel_teeth": 16,
            "inertia": 1.0,
            "backlash": 0.2,
            "drag": 2.0,
            "drive": 18.0,
            "colours": ["#111111", "#888888", "#ccaa44", "#ffffff"],
            "gain": 0.08,
            "resonance_hz": 520,
        });
        assert_eq!(read(&with_mechanism), expected_base);

        // 2. Pre-recipe reactions (`style`/`act` without `recipe`) are dropped individually while
        //    sibling reactions with recipes remain intact.
        let mut pre_recipe = base.clone();
        pre_recipe["theme"]["reactions"]["notification"] = json!({
            "style": "stained_glass",
            "duration_ms": 700,
        });
        pre_recipe["theme"]["reactions"]["mutator"]["merged"] = json!({
            "act": "sweep",
            "duration_ms": 600,
        });
        pre_recipe["theme"]["reactions"]["desktop"]["volume"] = json!({
            "act": "flash",
            "duration_ms": 500,
        });
        let read_pre_recipe = read(&pre_recipe).theme;
        assert!(read_pre_recipe.reactions.notification.is_none());
        assert!(read_pre_recipe.reactions.mutator.merged.is_none());
        assert!(read_pre_recipe.reactions.desktop.volume.is_none());
        assert_eq!(
            read_pre_recipe.reactions.mutator.gate_passed,
            expected_base.theme.reactions.mutator.gate_passed
        );
        assert_eq!(
            read_pre_recipe.reactions.desktop.screenshot,
            expected_base.theme.reactions.desktop.screenshot
        );

        // 3. Pre-timeline scenes (`name` + `duration_ms` without `timeline`) are dropped
        //    individually while sibling scenes with timelines remain intact.
        let mut pre_timeline = base.clone();
        pre_timeline["theme"]["scenes"]["unlock"] = json!({
            "name": "rose_bloom",
            "duration_ms": 600,
        });
        let read_pre_timeline = read(&pre_timeline).theme;
        assert!(read_pre_timeline.scenes.unlock.is_none());
        assert_eq!(
            read_pre_timeline.scenes.lock,
            expected_base.theme.scenes.lock
        );

        // 4. Legacy `sprite: "prism"` WITHOUT `custom_sprite` is NOT rewritten to `dot`; it reads
        //    as `Sprite::Unknown` (drawing nothing) while preserving the rest of the theme.
        let mut bare_prism = base.clone();
        let emitter = bare_prism["theme"]["particles"]["window_open"][0]
            .as_object_mut()
            .expect("emitter object");
        emitter.remove("custom_sprite");
        emitter.insert("sprite".into(), json!("prism"));
        let read_bare_prism = read(&bare_prism).theme;
        let read_emitter = &read_bare_prism.particles.events["window_open"][0];
        assert_eq!(read_emitter.sprite, Sprite::Unknown);
        assert_eq!(read_emitter.custom_sprite, None);
    }

    fn numbers(written: &Value, at: &str, all: &mut Vec<String>) {
        match written {
            Value::Object(entries) => {
                for (key, value) in entries {
                    numbers(value, &format!("{at}/{key}"), all);
                }
            }
            Value::Array(entries) => {
                for (index, value) in entries.iter().enumerate() {
                    numbers(value, &format!("{at}/{index}"), all);
                }
            }
            Value::Number(_) => all.push(at.to_owned()),
            _ => {}
        }
    }

    /// What is taken over as it was read could be written down and read again: no number too large
    /// for the theme's own gets past the reading of it.
    #[test]
    fn no_number_past_all_bounds_is_taken_over() {
        let theme = named("vitrail").expect("it ships");
        let mut refused = 0;
        let written = serde_json::to_value(&theme.skin_recipes).expect("it writes down");
        for (kind, recipe) in written.as_object().expect("recipes by kind") {
            let mut all = Vec::new();
            numbers(recipe, "", &mut all);
            for at in all {
                let mut changed = json!({ kind: recipe });
                *changed[kind].pointer_mut(&at).expect("it stands there") = json!(1e39);
                assert!(SkinRecipes::readable(changed).is_empty(), "{kind}{at}");
                refused += 1;
            }
        }
        let written = serde_json::to_value(&theme.reactions).expect("it writes down");
        let mut all = Vec::new();
        numbers(&written, "", &mut all);
        for at in all {
            let mut changed = written.clone();
            *changed.pointer_mut(&at).expect("it stands there") = json!(1e39);
            assert_ne!(Reactions::readable(&changed), theme.reactions, "{at}");
            let read = Reactions::readable(&changed);
            let again = serde_json::to_value(&read).expect("it writes down");
            assert_eq!(
                Reactions::deserialize(&again).expect("it reads again"),
                read,
                "{at}"
            );
            refused += 1;
        }
        assert!(refused > 0);
    }
}
