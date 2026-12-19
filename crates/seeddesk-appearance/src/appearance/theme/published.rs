//! Pre-resolved theme published alongside preferences so applications built before a theme or some
//! of its roles existed can still draw it.

use super::daylight::Step;
use super::{named, Theme, FILE_SCHEMA};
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
        let mut bytes = serde_json::to_vec_pretty(&Document {
            schema: PUBLISHED_SCHEMA,
            accent: self.accent,
            theme: &self.theme,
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
        let base = named(name).unwrap_or_else(Theme::original);
        let mut merged = serde_json::to_value(&base)
            .map_err(|error| format!("The theme could not be written down: {error}"))?;
        let Value::Object(target) = &mut merged else {
            return Err("A theme is always written as an object.".into());
        };
        written.remove("daylight");
        target.remove("daylight");
        take_backgrounds(target, &mut written);
        // Do not fall back to local kinegram plates if the published one is missing or unreadable.
        target.remove("kinegram");
        if let Some(print) = written.remove("kinegram").filter(|v| {
            super::kinegram::Kinegram::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
        }) {
            target.insert("kinegram".into(), print);
        }
        let skins = written.remove("skins").map(chosen_variants);
        let effect = written.remove("effect").map(drawable_effect);
        let scenes = written.remove("scenes").map(playable_scenes);
        known_window_parameters(&mut written);
        let reactions = written
            .remove("reactions")
            .map(|reactions| super::Reactions::readable(&reactions));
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
                for event in super::sounds::Event::ALL {
                    // A sound a newer SeedDesk writes in a form this build
                    // cannot read, such as a waveform it lacks, keeps this
                    // build's own rather than refusing the whole theme.
                    if let Some(sound) = sounds.get(event.name()).filter(|sound| {
                        serde_json::from_value::<super::sounds::Sound>((*sound).clone()).is_ok()
                    }) {
                        target_sounds.insert(event.name().into(), sound.clone());
                    }
                }
                // The bed and keystrokes are taken whole on the same terms;
                // a theme published without them has none.
                let ambient = sounds.get("ambient").filter(|ambient| {
                    serde_json::from_value::<super::sounds::Ambient>((*ambient).clone()).is_ok()
                });
                let typing = sounds.get("typing").filter(|typing| {
                    serde_json::from_value::<super::sounds::Typing>((*typing).clone()).is_ok()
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
        overlay(target, written);
        if let Some(skins) = skins {
            target.insert("skins".into(), Value::Object(skins));
        }
        if let Some(effect) = effect {
            target.insert("effect".into(), effect);
        }
        if let Some(scenes) = scenes {
            target.insert("scenes".into(), scenes);
        }
        // Reactions replace the base whole rather than merging, so a document without reactions
        // reacts to nothing regardless of the base.
        target.insert(
            "reactions".into(),
            serde_json::to_value(reactions.unwrap_or_default())
                .map_err(|error| format!("The theme could not be written down: {error}"))?,
        );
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
        // A face a newer SeedDesk bundles is each surface's own here.
        theme.typography.faces = theme.typography.faces.drawable();
        theme.validate()?;
        Ok(Self {
            accent: document.accent,
            theme,
        })
    }
}

/// Extracts string skin-variant entries, skipping non-string or newer richer forms so unknown
/// entries fall back to standard.
fn chosen_variants(written: Value) -> Map<String, Value> {
    let Value::Object(entries) = written else {
        return Map::new();
    };
    entries
        .into_iter()
        .filter(|(_, variant)| variant.is_string())
        .collect()
}

/// A published screen effect as this build draws it: the layers whole when
/// this build has every effect and parameter they name, and no effect
/// otherwise.
fn drawable_effect(written: Value) -> Value {
    match serde_json::from_value::<Vec<crate::appearance::effect::Layer>>(written.clone()) {
        Ok(layers) if crate::appearance::effect::validate(&layers).is_ok() => written,
        _ => Value::Null,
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

/// Strips unknown window-effect parameters (new parameters must be optional), leaving unknown
/// effects intact for `take_readable_motion` to skip.
fn known_window_parameters(written: &mut Map<String, Value>) {
    use crate::appearance::window_effect::Kind;
    let Some(Value::Object(motion)) = written.get_mut("motion") else {
        return;
    };
    for transition in motion.values_mut() {
        let Some(Value::Object(effect)) = transition.get_mut("effect") else {
            continue;
        };
        let Some(kind) = effect
            .get("name")
            .and_then(Value::as_str)
            .and_then(Kind::named)
        else {
            continue;
        };
        if let Some(Value::Object(parameters)) = effect.get_mut("parameters") {
            parameters.retain(|name, _| kind.parameters().iter().any(|known| known.name == name));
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

/// Never fall back to local backgrounds; keep all readable ones so `Theme::validate` still rejects
/// conflicts.
fn take_backgrounds(target: &mut Map<String, Value>, written: &mut Map<String, Value>) {
    use crate::appearance::living_background;
    let mut take = |key: &str, drawable: fn(&Value) -> bool| {
        target.remove(key);
        if let Some(value) = written.remove(key).filter(drawable) {
            target.insert(key.into(), value);
        }
    };
    take("desktop_print", |v| {
        super::DesktopPrint::deserialize(v).is_ok()
    });
    take("living_background", |v| {
        living_background::Spec::deserialize(v)
            .is_ok_and(|spec| living_background::validate(&spec).is_ok())
    });
    take("wave_field", |v| {
        living_background::WaveField::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("flow_print", |v| {
        super::flow_print::FlowPrint::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("dimensions", |v| {
        super::dimensions::Dimensions::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("route", |v| {
        super::route::Route::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("puppet", |v| {
        super::puppet::Puppet::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("flock", |v| {
        super::flock::Flock::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("granular", |v| {
        super::granular::Granular::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("inlay", |v| {
        super::inlay::Inlay::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("optics", |v| {
        super::optics::Optics::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("braid", |v| {
        super::braid::Braid::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("photogram", |v| {
        super::photogram::Photogram::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("contours", |v| {
        super::contours::Contours::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("growth", |v| {
        super::growth::Growth::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("magnetism", |v| {
        super::magnetism::Magnetism::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
    });
    take("strings", |v| {
        super::strings::Strings::deserialize(v).is_ok_and(|spec| spec.validate().is_ok())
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
