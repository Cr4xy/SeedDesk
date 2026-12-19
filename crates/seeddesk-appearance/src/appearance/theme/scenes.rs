//! Session transition scenes (lock, unlock, session_end, resume): purely decorative, never block
//! input or expose unlocked frames, capped at MAX_SCENE_MS, skipped under reduced motion and screen
//! captures/shares, and forward-compatible (unknown names no-op; omitted when empty).

use serde::{Deserialize, Serialize};

/// The longest a scene may run. A scene marks a moment; one that outstays
/// it starts to read as the desktop making a person wait.
pub const MAX_SCENE_MS: u32 = 1_000;

/// The shortest a scene may run and still be seen as one.
pub const MIN_SCENE_MS: u32 = 120;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    pub const fn at(&self, moment: Moment) -> Option<Scene> {
        match moment {
            Moment::Unlock => self.unlock,
            Moment::Lock => self.lock,
            Moment::SessionEnd => self.session_end,
            Moment::Resume => self.resume,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        for moment in Moment::ALL {
            if let Some(scene) = self.at(moment) {
                if !scene.in_bounds() {
                    return Err(format!(
                        "its {} scene runs {} ms; a scene runs {MIN_SCENE_MS} to {MAX_SCENE_MS} ms",
                        moment.name(),
                        scene.duration_ms
                    ));
                }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub name: SceneName,
    pub duration_ms: u32,
}

impl Scene {
    #[must_use]
    pub const fn duration_micros(self) -> u64 {
        self.duration_ms as u64 * 1_000
    }

    #[must_use]
    pub const fn in_bounds(self) -> bool {
        self.duration_ms >= MIN_SCENE_MS && self.duration_ms <= MAX_SCENE_MS
    }
}

/// The scenes this build draws. Each is drawn in the theme's own colours:
/// its curtain, its lock text, its focus ring and its panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneName {
    /// A terminal's boot readout typed line by line over the curtain as it
    /// rises off the screen, a line of light sweeping along its foot.
    BootReadout,
    /// A cathode-ray tube switching off: the picture squeezed to a line of
    /// light, the line drawn in to a point, the point fading.
    CrtCollapse,
    /// A cathode-ray tube warming up: a point of light drawn out to a line,
    /// the line opening into the picture.
    CrtWarmup,
    /// A book opening at its spine: the sheet over the screen split down
    /// the middle, each half turned back like a cover.
    BookOpen,
    /// A book closing: two pages folding in to the spine over the curtain.
    BookClose,
    CurtainsOpen,
    LightsDim,
    LightsUp,
    /// A cathedral rose window blooming outward in twelve jewel petals and
    /// golden sunbeam bands as the session opens.
    RoseBloom,
    /// Twelve leaded stained-glass petals folding inward around a glowing
    /// central rose medallion before settling into candlelit vespers.
    RoseVespers,
    /// A scene a newer SeedDesk draws, which this build does not carry. It
    /// draws nothing.
    #[serde(other)]
    Unknown,
}
