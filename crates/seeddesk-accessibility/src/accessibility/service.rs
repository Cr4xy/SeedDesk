//! Desktop accessibility service over the service relay for Settings; high contrast and pointer
//! size are appearance preferences routed through the appearance service instead.

use super::dwell::{DwellControl, DwellSettings, DwellStatus};
use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "accessibility";
pub const VERSION: u32 = 1;
/// The screen magnifications, in percent, the desktop's keys step through
/// and Settings offers.
pub const ZOOM_STEPS: [u32; 6] = [150, 200, 300, 400, 600, 800];
/// The moments, in milliseconds, Settings offers for bounce keys: how long
/// after a key is let go another press of it is ignored.
pub const BOUNCE_DELAYS_MS: [u32; 3] = [300, 500, 1000];
/// The moments, in milliseconds, Settings offers for slow keys: how long a
/// key is held before it counts.
pub const SLOW_DELAYS_MS: [u32; 3] = [300, 600, 1000];

/// What steers the magnified viewport. Pointer remains the default for saved
/// preferences and consumers which do not yet name a follow choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomFollow {
    #[default]
    Pointer,
    KeyboardFocus,
    TextCaret,
}

/// The current tracking result, distinct from the stored follow choice. When
/// geometry is absent the desktop retains pointer magnification and reports
/// why it cannot follow; a control's label or window never supplies a caret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomTracking {
    #[default]
    Disabled,
    Pointer,
    Following,
    Unavailable,
    Offscreen,
}

/// Which release a bounced press is measured from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BounceBehavior {
    #[default]
    LastReleased,
    EachKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub service: String,
    pub version: u32,
    /// What to change; none only asks where things stand.
    pub change: Option<Change>,
}

impl Request {
    pub fn new(change: Option<Change>) -> Self {
        Self {
            service: SERVICE.into(),
            version: VERSION,
            change,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    ScreenReader {
        on: bool,
    },
    /// Magnify the screen or not, and how much: one of [`ZOOM_STEPS`].
    Zoom {
        on: bool,
        percent: u32,
    },
    /// Change only whether magnification is enabled, keeping its current amount.
    ZoomEnabled {
        on: bool,
    },
    /// Change only the amount, keeping the current enabled state.
    ZoomPercent {
        percent: u32,
    },
    /// Change only the follow choice, retaining the on/off state and amount.
    ZoomFollow {
        follow: ZoomFollow,
    },
    /// Ignore bounced key presses or not, and within how long: one of
    /// [`BOUNCE_DELAYS_MS`].
    BounceKeys {
        on: bool,
        delay_ms: u32,
    },
    /// Keep the current delay while changing whether bounced keys are ignored.
    BounceEnabled {
        on: bool,
    },
    /// Keep the current enabled state while changing the bounce interval.
    BounceDelay {
        delay_ms: u32,
    },
    BounceBehavior {
        behavior: BounceBehavior,
    },
    StickyKeys {
        on: bool,
    },
    /// Count a key only once it has been held, or not, and how long: one of
    /// [`SLOW_DELAYS_MS`].
    SlowKeys {
        on: bool,
        delay_ms: u32,
    },
    /// Keep the current delay while changing whether a key must be held.
    SlowEnabled {
        on: bool,
    },
    /// Keep the current enabled state while changing the required hold time.
    SlowDelay {
        delay_ms: u32,
    },
    MouseKeys {
        on: bool,
    },
    Dwell {
        settings: DwellSettings,
    },
    DwellControl {
        control: DwellControl,
    },
}

/// Current desktop assistance state. Older or newer desktops may omit or add fields, so missing
/// ones read as off and unknown ones are ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Aids {
    pub screen_reader: bool,
    pub screen_reader_installed: bool,
    pub zoom: bool,
    /// How much the screen is magnified while `zoom` is on; kept while it is
    /// off. Zero from a desktop that does not say.
    pub zoom_percent: u32,
    pub zoom_follow: ZoomFollow,
    pub zoom_tracking: ZoomTracking,
    pub bounce_keys: bool,
    /// The bounce-keys moment, kept while they are off. Zero from a desktop
    /// that does not say.
    pub bounce_delay_ms: u32,
    pub bounce_behavior: BounceBehavior,
    pub sticky_keys: bool,
    pub slow_keys: bool,
    /// The slow-keys moment, kept while they are off. Zero from a desktop
    /// that does not say.
    pub slow_delay_ms: u32,
    pub mouse_keys: bool,
    pub dwell: DwellSettings,
    pub dwell_status: DwellStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply {
    Current { aids: Aids },
    Unavailable { reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_a_newer_desktops_answer_still_reads() {
        for change in [
            None,
            Some(Change::ScreenReader { on: true }),
            Some(Change::Zoom {
                on: true,
                percent: 300,
            }),
            Some(Change::BounceKeys {
                on: true,
                delay_ms: 500,
            }),
            Some(Change::SlowKeys {
                on: true,
                delay_ms: 600,
            }),
            Some(Change::ZoomEnabled { on: false }),
            Some(Change::ZoomPercent { percent: 400 }),
            Some(Change::BounceEnabled { on: false }),
            Some(Change::BounceDelay { delay_ms: 1000 }),
            Some(Change::SlowEnabled { on: false }),
            Some(Change::SlowDelay { delay_ms: 1000 }),
        ] {
            let request = Request::new(change);
            let written = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&written).unwrap(), request);
        }
        let newer = r#"{"status":"current","aids":{"screen_reader":true,"head_tracking":2}}"#;
        assert_eq!(
            serde_json::from_str::<Reply>(newer).unwrap(),
            Reply::Current {
                aids: Aids {
                    screen_reader: true,
                    ..Aids::default()
                }
            }
        );
        assert!(serde_json::from_str::<Request>(
            r#"{"service":"accessibility","version":1,"change":null,"extra":1}"#
        )
        .is_err());
        // A narrow command cannot carry authority over the paired field.
        for change in [
            r#"{"kind":"zoom_percent","percent":400,"on":false}"#,
            r#"{"kind":"slow_delay","delay_ms":600,"on":false}"#,
            r#"{"kind":"bounce_enabled","on":true,"delay_ms":300}"#,
            r#"{"kind":"unknown_aid","on":true}"#,
        ] {
            assert!(serde_json::from_str::<Change>(change).is_err());
        }
    }
}
