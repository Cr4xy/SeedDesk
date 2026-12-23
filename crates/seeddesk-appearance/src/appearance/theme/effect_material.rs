//! How a window's transition names a [`BundleMaterialRole::WindowEffect`] material of its own
//! theme bundle. The reference is plain data: the engine learns from it which shader to run, with
//! which uniforms, how far past the window it draws, and where its front stands.

use super::bundle::{validate_id, BundleMaterialRole, ThemeBundleSpec, MAX_BUNDLE_ID_BYTES};
use serde::de::{self, Deserializer};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

/// The farthest past its window an effect may draw, in logical pixels each way. Matches the
/// renderer protocol's `MAX_SURFACE_EFFECT_MARGIN`.
pub const MAX_EFFECT_MARGIN: f32 = 256.0;

/// The largest magnitude of one uniform: the desktop carries them in 1/1024 as whole numbers.
pub const MAX_EFFECT_UNIFORM: f32 = 1_000_000.0;

/// The farthest outside the window, as a share of it, a front may be said to stand.
const MAX_FRONT_SHARE: f32 = 4.0;

/// A bundle material's name, held in place so that a transition stays a plain value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MaterialName {
    bytes: [u8; MAX_BUNDLE_ID_BYTES],
    length: u8,
}

impl MaterialName {
    pub fn new(name: &str) -> Result<Self, String> {
        validate_id(name, "material")?;
        let mut bytes = [0; MAX_BUNDLE_ID_BYTES];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        Ok(Self {
            bytes,
            length: u8::try_from(name.len())
                .map_err(|_| "The bundle material name is too long.".to_owned())?,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.length)]).unwrap_or_default()
    }
}

impl std::fmt::Debug for MaterialName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(f)
    }
}

impl Serialize for MaterialName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for MaterialName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(&String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

/// Which way a straight front travels through its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontAxis {
    /// A level line, its place measured down from the window's top.
    Down,
    /// An upright line, its place measured across from the window's left.
    Across,
}

/// Where an effect's visible front stands as its transition runs, which particles follow. `at` gives its place at progress 0 and at progress 1, as a share of the window; it
/// moves evenly between them and stops at the window's edges.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectFront {
    /// A straight line.
    Line { axis: FrontAxis, at: [f32; 2] },
    /// A ring round the point the transition started from; 1 is the window's farthest corner.
    Ring { at: [f32; 2] },
}

impl EffectFront {
    /// The front's place at `progress`, as a share from 0 to 1.
    #[must_use]
    pub fn share(self, progress: f32) -> f32 {
        let (Self::Line { at, .. } | Self::Ring { at }) = self;
        (at[0] + (at[1] - at[0]) * progress).clamp(0.0, 1.0)
    }

    fn validate(self) -> Result<(), String> {
        let (Self::Line { at, .. } | Self::Ring { at }) = self;
        if at
            .iter()
            .all(|share| share.is_finite() && share.abs() <= MAX_FRONT_SHARE)
        {
            Ok(())
        } else {
            Err(format!(
                "needs its effect_material's front from -{MAX_FRONT_SHARE} to {MAX_FRONT_SHARE}"
            ))
        }
    }
}

/// A transition drawn through one of its theme bundle's `window_effect` materials.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectMaterial {
    /// The `window_effect` material of the theme's own bundle.
    pub id: MaterialName,
    /// The sixteen uniforms this transition hands the shader, in place of the material's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uniforms: Option<[f32; 16]>,
    /// How far past the window the shader draws: left, top, right and bottom in logical pixels.
    #[serde(default, skip_serializing_if = "is_no_margin")]
    pub margin: [f32; 4],
    /// The first of the two uniforms the shell overwrites with the point the transition starts
    /// from, as shares of the window from its top left. Unless written, every uniform stays as
    /// the theme wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_uniform: Option<u8>,
    /// The uniform the shell overwrites with how long, in seconds, a morph holds before it
    /// travels: its theme's `hold_ms` plus however long it goes on waiting for the window's
    /// program to draw it at its new size. Zero on every other transition. A shader timing its
    /// travel on the effect clock reads it so a slow program never cuts the travel short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_uniform: Option<u8>,
    /// Where the effect's front stands; without one nothing can ride it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front: Option<EffectFront>,
}

fn is_no_margin(margin: &[f32; 4]) -> bool {
    margin.iter().all(|side| *side == 0.0)
}

impl EffectMaterial {
    /// `uniforms` with the hold this transition has so far, in seconds, written into its
    /// `hold_uniform`; unchanged unless it names one.
    #[must_use]
    pub fn uniforms_holding(&self, mut uniforms: [f32; 16], hold_seconds: f32) -> [f32; 16] {
        if let Some(slot) = self
            .hold_uniform
            .and_then(|slot| uniforms.get_mut(usize::from(slot)))
        {
            *slot = hold_seconds.clamp(0.0, MAX_EFFECT_UNIFORM);
        }
        uniforms
    }

    /// The uniforms the shader is handed when the transition starts from `origin`.
    #[must_use]
    pub fn uniforms_from(&self, material: [f32; 16], origin: [f32; 2]) -> [f32; 16] {
        let mut uniforms = self.uniforms.unwrap_or(material);
        if let Some(pair) = self
            .origin_uniform
            .map(usize::from)
            .and_then(|slot| uniforms.get_mut(slot..slot + 2))
        {
            pair.copy_from_slice(&origin.map(|share| share.clamp(0.0, 1.0)));
        }
        uniforms
    }

    /// What can be checked without the bundle it names a material of.
    pub(super) fn validate(&self) -> Result<(), String> {
        if !self
            .uniforms
            .iter()
            .flatten()
            .all(|value| value.is_finite() && value.abs() <= MAX_EFFECT_UNIFORM)
        {
            return Err(format!(
                "needs its effect_material's uniforms finite and within {MAX_EFFECT_UNIFORM}"
            ));
        }
        if !self
            .margin
            .iter()
            .all(|side| side.is_finite() && (0.0..=MAX_EFFECT_MARGIN).contains(side))
        {
            return Err(format!(
                "needs its effect_material's margin from 0 to {MAX_EFFECT_MARGIN} pixels"
            ));
        }
        if self.origin_uniform.is_some_and(|slot| slot > 14) {
            return Err("needs its effect_material's origin_uniform from 0 to 14".into());
        }
        if let Some(hold) = self.hold_uniform {
            if hold > 15 {
                return Err("needs its effect_material's hold_uniform from 0 to 15".into());
            }
            if self
                .origin_uniform
                .is_some_and(|origin| hold == origin || hold == origin + 1)
            {
                return Err(
                    "needs its effect_material's hold_uniform apart from the two origin_uniform \
                     fills"
                        .into(),
                );
            }
        }
        self.front.map_or(Ok(()), EffectFront::validate)
    }

    /// Whether `bundle` carries the material it names, as the role a window's effect takes.
    pub(super) fn validate_in(&self, bundle: Option<&ThemeBundleSpec>) -> Result<(), String> {
        let name = self.id.as_str();
        let Some(bundle) = bundle else {
            return Err(format!(
                "names the effect_material {name:?}, which needs a theme bundle"
            ));
        };
        match bundle.materials.iter().find(|material| material.id == name) {
            None => Err(format!(
                "names the effect_material {name:?}, which is not listed in bundle.materials"
            )),
            Some(material) if material.role != BundleMaterialRole::WindowEffect => Err(format!(
                "names the effect_material {name:?}, whose role is not window_effect"
            )),
            Some(material)
                if self.uniforms.is_none()
                    && !material
                        .uniforms
                        .iter()
                        .all(|value| value.abs() <= MAX_EFFECT_UNIFORM) =>
            {
                Err(format!(
                    "names the effect_material {name:?}, whose uniforms exceed {MAX_EFFECT_UNIFORM}"
                ))
            }
            Some(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn material(origin_uniform: Option<u8>, hold_uniform: Option<u8>) -> EffectMaterial {
        EffectMaterial {
            id: MaterialName::new("cushion").expect("named"),
            uniforms: None,
            margin: [0.0; 4],
            origin_uniform,
            hold_uniform,
            front: None,
        }
    }

    #[test]
    fn a_hold_uniform_carries_the_hold_and_leaves_every_other_uniform_alone() {
        let own = [3.0; 16];
        assert_eq!(material(None, None).uniforms_holding(own, 0.41), own);
        let held = material(None, Some(5)).uniforms_holding(own, 0.41);
        assert_eq!(held[5], 0.41);
        assert!(held
            .iter()
            .enumerate()
            .all(|(slot, value)| slot == 5 || *value == 3.0));
        assert_eq!(material(None, Some(5)).uniforms_holding(own, -1.0)[5], 0.0);
        assert_eq!(material(None, Some(15)).uniforms_holding(own, 0.2)[15], 0.2);
    }

    #[test]
    fn a_hold_uniform_stands_inside_the_sixteen_and_apart_from_the_origin() {
        assert!(material(None, Some(15)).validate().is_ok());
        assert!(material(Some(2), Some(4)).validate().is_ok());
        for (origin, hold) in [(None, 16), (Some(2), 2), (Some(2), 3)] {
            assert!(
                material(origin, Some(hold)).validate().is_err(),
                "{origin:?} {hold}"
            );
        }
    }
}
