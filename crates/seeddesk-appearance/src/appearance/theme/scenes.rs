//! Session transition scenes (lock, unlock, session_end, resume): purely decorative, never block
//! input or expose unlocked frames, capped at MAX_SCENE_MS, skipped under reduced motion and screen
//! captures/shares, and omitted when empty.
//!
//! A scene is a [`SceneTimeline`] the theme wrote down itself. A timeline this build cannot read
//! refuses the theme's file, as a mistake in one must be told; a published theme is read scene by
//! scene, and goes without that one.

pub mod timeline;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::Arc;
pub use timeline::SceneTimeline;

/// The longest a scene may run. A scene marks a moment; one that outstays
/// it starts to read as the desktop making a person wait.
pub const MAX_SCENE_MS: u32 = 1_000;

/// The shortest a scene may run and still be seen as one.
pub const MIN_SCENE_MS: u32 = 120;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenes {
    /// Played over the session as the lock screen lifts from it, after the
    /// person has been let in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlock: Option<Scene>,
    /// Played on the lock screen's curtain as it arrives: the curtain hides
    /// the session from the first frame, and the scene is drawn on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<Scene>,
    /// Played on the curtain that stands while the session ends — logging
    /// out, restarting or shutting down — once the person has confirmed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_end: Option<Scene>,
    /// Played as the screens come back after the machine slept: on the lock
    /// screen when the session locked as it slept, over the session
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<Scene>,
}

impl Scenes {
    pub const NONE: Self = Self {
        unlock: None,
        lock: None,
        session_end: None,
        resume: None,
    };

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::NONE
    }

    #[must_use]
    pub const fn at(&self, moment: Moment) -> Option<&Scene> {
        match moment {
            Moment::Unlock => self.unlock.as_ref(),
            Moment::Lock => self.lock.as_ref(),
            Moment::SessionEnd => self.session_end.as_ref(),
            Moment::Resume => self.resume.as_ref(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        for moment in Moment::ALL {
            if let Some(scene) = self.at(moment) {
                scene
                    .validate()
                    .map_err(|reason| format!("its {} scene {reason}", moment.name()))?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Moment {
    Unlock,
    Lock,
    SessionEnd,
    Resume,
}

impl Moment {
    pub const ALL: [Self; 4] = [Self::Unlock, Self::Lock, Self::SessionEnd, Self::Resume];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unlock => "unlock",
            Self::Lock => "lock",
            Self::SessionEnd => "session_end",
            Self::Resume => "resume",
        }
    }
}

/// A scene and how long it runs: the timeline the theme wrote for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub duration_ms: u32,
    /// Shared, as it is read anew for every frame.
    #[serde(
        serialize_with = "written_timeline",
        deserialize_with = "read_timeline"
    )]
    pub timeline: Arc<SceneTimeline>,
}

fn written_timeline<S: Serializer>(
    timeline: &Arc<SceneTimeline>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    timeline.as_ref().serialize(serializer)
}

fn read_timeline<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Arc<SceneTimeline>, D::Error> {
    SceneTimeline::deserialize(deserializer).map(Arc::new)
}

impl Scene {
    #[must_use]
    pub const fn duration_micros(&self) -> u64 {
        self.duration_ms as u64 * 1_000
    }

    #[must_use]
    pub fn in_bounds(&self) -> bool {
        self.validate().is_ok()
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_SCENE_MS..=MAX_SCENE_MS).contains(&self.duration_ms) {
            return Err(format!(
                "runs {} ms; a scene runs {MIN_SCENE_MS} to {MAX_SCENE_MS} ms",
                self.duration_ms
            ));
        }
        self.timeline
            .validate()
            .map_err(|reason| format!("has a timeline that {reason}"))
    }
}
