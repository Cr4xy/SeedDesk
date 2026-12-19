//! Bounded window-session messages shared by the compositor and its clients.
//!
//! A session names live canonical windows. Neither an application name nor a
//! process shared by two windows is evidence that one window opened the other.

use std::collections::BTreeSet;

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub mod timing;

pub const MAX_SESSIONS: usize = 8;
pub const MAX_WINDOWS: usize = 64;
pub const MAX_TEXT_CHARS: usize = 256;
pub const MAX_INPUT_EVENTS: usize = 64;
pub const MAX_RESPONSE_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_CAPTURE_PIXELS: i64 = 4 * 1024 * 1024;
/// How many characters of the controlling chat's title a window's badge says.
pub const MAX_LABEL_CHARS: usize = 64;
/// How many colours the Mutator tells its concurrent sessions apart by.
pub const TINTS: u8 = 8;

/// The controlling chat's title as a window's badge can say it: plain text on
/// one line, at most [`MAX_LABEL_CHARS`] characters. Control characters,
/// line breaks among them, become spaces and runs of space become one.
pub fn badge_label(title: &str) -> String {
    let mut label = String::new();
    for word in title
        .split(|character: char| character.is_whitespace() || character.is_control())
        .filter(|word| !word.is_empty())
    {
        if !label.is_empty() {
            label.push(' ');
        }
        label.push_str(word);
    }
    label
        .chars()
        .take(MAX_LABEL_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// Refuses a badge the window could not show as it was sent.
pub fn validate_badge(label: &str, tint: u8) -> Result<()> {
    ensure!(tint < TINTS, "The chat's colour is out of range.");
    ensure!(
        badge_label(label) == label,
        "The chat's name must be plain text of at most {MAX_LABEL_CHARS} characters."
    );
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteWindowInput {
    pub window: u64,
    pub paused: bool,
    pub pointer: Option<crate::model::Point>,
    #[serde(default)]
    pub regions: Vec<crate::model::Rect>,
    /// The controlling chat's title, which the window's badge says. Empty
    /// from a client that named no chat.
    #[serde(default)]
    pub label: String,
    /// Which of the [`TINTS`] colours the Mutator gave the controlling chat,
    /// shared by the window's frame and the chat's row.
    #[serde(default)]
    pub tint: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSessionStatus {
    pub session: String,
    pub epoch: u64,
    pub phase: String,
    pub windows: Vec<WindowInfo>,
    pub pending: Option<WindowInfo>,
    pub detail: Option<String>,
    #[serde(default)]
    pub held_keys: Vec<u32>,
    #[serde(default)]
    pub held_buttons: Vec<u32>,
    /// In `paused` phase while the person operates a shared window: agent input, commands, and
    /// presses wait for Resume, while describe and function calls continue. Sent only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub input_paused: bool,
    /// How many times the person pressed this chat's badge on one of its
    /// windows. The Mutator brings the chat forward when it grows. Sent only
    /// when nonzero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub badge_presses: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tint: u8,
}

fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl WindowSessionStatus {
    /// True while a grant stands (`active`, `paused`, or shared windows held). Picking/confirming
    /// another window switches phase while keeping shared windows; the chat host must stay alive
    /// because its end ends the grant.
    pub fn holds_a_grant(&self) -> bool {
        matches!(self.phase.as_str(), "active" | "paused") || !self.windows.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInfo {
    pub window: u64,
    pub title: String,
    pub geometry: WindowGeometry,
    pub hidden: bool,
    pub input_ready: bool,
    #[serde(default)]
    pub input: WindowInputReadiness,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInputReadiness {
    pub pointer: bool,
    pub keyboard: bool,
    pub text: bool,
}

/// Counts completed dispatches, not application acknowledgements or visible changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInputDelivery {
    pub unit: WindowInputUnit,
    pub requested: usize,
    pub completed: usize,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowInputUnit {
    Events,
    Characters,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSessionReply {
    #[serde(default)]
    pub timing: Option<Box<timing::Timing>>,
    pub state: WindowSessionStatus,
    pub image_png_base64: Option<String>,
    pub captured: Option<u64>,
    #[serde(default)]
    pub delivery: Option<WindowInputDelivery>,
    #[serde(default)]
    pub error: Option<String>,
    /// Present only for an app call that reached the shared window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_call: Option<AppCallAnswer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppCallAnswer {
    #[serde(default)]
    pub reply: Option<Box<seeddesk_ui_contract::app_calls::Reply>>,
    /// Call reached the app without a valid answer and may have acted; never auto-retry.
    #[serde(default)]
    pub effect_unknown: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowOperation {
    Status,
    Snapshot {
        window: u64,
    },
    Input {
        window: u64,
        geometry: WindowGeometry,
        events: Vec<WindowInput>,
    },
    TypeText {
        window: u64,
        geometry: WindowGeometry,
        text: String,
    },
    Release,
    /// Call one of the shared window's commands, controls or functions
    /// (`seeddesk_ui_contract::app_calls`). Nothing reaches its input devices.
    AppCall {
        window: u64,
        call: seeddesk_ui_contract::app_calls::Request,
        /// Open read-only FDs travel beside the request on the control socket in this order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<AppCallFile>,
    },
}

/// One file an app call passes: its own name and its size. Its descriptor
/// travels beside the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppCallFile {
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowGeometry {
    pub epoch: u64,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
}

impl WindowGeometry {
    pub fn for_canvas(epoch: u64, client: crate::model::Rect, canvas: crate::model::Rect) -> Self {
        let scale_percent =
            crate::desktop_protocol::capture_fitting_scale(canvas, 100, MAX_CAPTURE_PIXELS);
        let (width, height) = crate::desktop_protocol::capture_device_size(canvas, scale_percent);
        Self {
            epoch,
            origin_x: canvas.x - client.x,
            origin_y: canvas.y - client.y,
            width: width as u32,
            height: height as u32,
            scale_percent,
        }
    }

    pub fn client_point(self, x: u32, y: u32) -> crate::model::Point {
        let scale = f64::from(self.scale_percent.max(1)) / 100.0;
        crate::model::Point {
            x: f64::from(x) / scale + f64::from(self.origin_x),
            y: f64::from(y) / scale + f64::from(self.origin_y),
        }
    }
}

pub fn image_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut buffer = [0_u8; 3];
        buffer[..chunk.len()].copy_from_slice(chunk);
        let value =
            (u32::from(buffer[0]) << 16) | (u32::from(buffer[1]) << 8) | u32::from(buffer[2]);
        encoded.push(ALPHABET[(value >> 18) as usize & 0x3f] as char);
        encoded.push(ALPHABET[(value >> 12) as usize & 0x3f] as char);
        encoded.push(if chunk.len() > 1 {
            ALPHABET[(value >> 6) as usize & 0x3f] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            ALPHABET[value as usize & 0x3f] as char
        } else {
            '='
        });
    }
    encoded
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowInput {
    Motion { x: u32, y: u32 },
    RelativeMotion { dx: i32, dy: i32 },
    Button { button: u32, pressed: bool },
    Scroll { horizontal: i32, vertical: i32 },
    Key { code: u32, pressed: bool },
}

impl WindowOperation {
    pub fn validate(&self) -> Result<()> {
        let (window, geometry) = match self {
            Self::Input {
                window,
                geometry,
                events,
            } => {
                ensure!(
                    !events.is_empty() && events.len() <= MAX_INPUT_EVENTS,
                    "An input request must contain between 1 and 64 events."
                );
                for event in events {
                    match event {
                        WindowInput::Motion { x, y } => ensure!(
                            *x < geometry.width && *y < geometry.height,
                            "The pointer position is outside the shared window."
                        ),
                        WindowInput::RelativeMotion { dx, dy } => ensure!(
                            dx.unsigned_abs() <= 4096 && dy.unsigned_abs() <= 4096,
                            "A relative motion may move at most 4096 pixels in each direction."
                        ),
                        WindowInput::Button { button, .. } => ensure!(
                            (0x110..=0x114).contains(button),
                            "That mouse button is unsupported."
                        ),
                        WindowInput::Scroll {
                            horizontal,
                            vertical,
                        } => ensure!(
                            horizontal.unsigned_abs() <= 20 && vertical.unsigned_abs() <= 20,
                            "A scroll request may move at most 20 steps in each direction."
                        ),
                        WindowInput::Key { code, .. } => ensure!(
                            (1..=255).contains(code),
                            "That keyboard code is unsupported."
                        ),
                    }
                }
                (*window, Some(geometry))
            }
            Self::TypeText {
                window,
                geometry,
                text,
            } => {
                ensure!(
                    text.chars().count() <= MAX_TEXT_CHARS && !text.contains('\0'),
                    "A typing request may contain at most 256 characters and no NUL."
                );
                (*window, Some(geometry))
            }
            Self::Snapshot { window } => (*window, None),
            Self::AppCall {
                window,
                call,
                files,
            } => {
                call.validate().map_err(anyhow::Error::msg)?;
                ensure!(
                    files.is_empty()
                        || matches!(
                            call,
                            seeddesk_ui_contract::app_calls::Request::Function { .. }
                        ),
                    "Only a function call passes files."
                );
                ensure!(
                    files.len() <= seeddesk_ui_contract::app_calls::MAX_CALL_FILES,
                    "A call passes at most {} files.",
                    seeddesk_ui_contract::app_calls::MAX_CALL_FILES
                );
                ensure!(
                    files.iter().all(|file| {
                        seeddesk_ui_contract::app_calls::valid_file_name(&file.name)
                    }),
                    "A passed file's name is not a plain file name."
                );
                (*window, None)
            }
            Self::Status | Self::Release => return Ok(()),
        };
        ensure!(window != 0, "Choose a live shared window.");
        if let Some(geometry) = geometry {
            ensure!(
                (1..=8192).contains(&geometry.width)
                    && (1..=8192).contains(&geometry.height)
                    && (1..=100).contains(&geometry.scale_percent),
                "The window geometry is invalid; take a fresh snapshot."
            );
        }
        Ok(())
    }
}

/// The person's own Mutator window sends every command but `Operate`, when
/// they press Take Over's controls in it. The agent portal exposes only
/// `Operate`; it cannot pick, confirm, or resume a grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowSessionCommand {
    Pick,
    Inspect,
    Dismiss {
        window: u64,
    },
    Confirm {
        window: u64,
        #[serde(default)]
        label: String,
        #[serde(default)]
        tint: u8,
    },
    Label {
        label: String,
        tint: u8,
    },
    Resume,
    Operate {
        request: WindowOperation,
    },
}

pub fn valid_session(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Authorization is monotone within a grant and only applies to live windows.
/// The compositor supplies verified edges, including authenticated activation
/// handoffs. Client-declared application names never enter this model.
#[derive(Clone, Debug, Default)]
pub struct WindowFamily {
    allowed: BTreeSet<u64>,
}

impl WindowFamily {
    pub fn include(&mut self, window: u64) -> bool {
        window != 0 && self.allowed.len() < MAX_WINDOWS && self.allowed.insert(window)
    }

    pub fn contains(&self, window: u64) -> bool {
        self.allowed.contains(&window)
    }

    pub fn windows(&self) -> impl Iterator<Item = u64> + '_ {
        self.allowed.iter().copied()
    }

    pub fn reconcile(&mut self, live: &BTreeSet<u64>, verified_edges: &[(u64, u64)]) {
        // Keep closed parents as ancestry witnesses for this update while counting only live
        // windows against the limit.
        let closed = self
            .allowed
            .difference(live)
            .copied()
            .collect::<BTreeSet<_>>();
        self.allowed.retain(|window| live.contains(window));
        for _ in 0..MAX_WINDOWS {
            let mut changed = false;
            for &(parent, child) in verified_edges {
                if (self.contains(parent) || closed.contains(&parent)) && live.contains(&child) {
                    changed |= self.include(child);
                }
            }
            if !changed {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_canvases_fit_the_wire_budget_and_keep_pointer_coordinates_local() {
        let client = crate::model::Rect {
            x: 300,
            y: 200,
            width: 3840,
            height: 2160,
        };
        let canvas = crate::model::Rect {
            x: 200,
            y: 150,
            width: 4000,
            height: 2250,
        };
        let geometry = WindowGeometry::for_canvas(7, client, canvas);
        assert!(geometry.scale_percent < 100);
        assert!(i64::from(geometry.width) * i64::from(geometry.height) <= MAX_CAPTURE_PIXELS);
        let origin = geometry.client_point(0, 0);
        assert_eq!((origin.x, origin.y), (-100.0, -50.0));
        let last = geometry.client_point(geometry.width - 1, geometry.height - 1);
        assert!(last.x < 3900.0 && last.y < 2200.0);
        // Even uncompressible RGBA plus conservative PNG overhead fits as
        // Base64, with room for the bounded family status alongside it.
        let png_budget = MAX_CAPTURE_PIXELS as usize * 4 + 256 * 1024;
        assert!(png_budget.div_ceil(3) * 4 + 1024 * 1024 < MAX_RESPONSE_BYTES);
        assert_eq!(image_base64(b""), "");
        assert_eq!(image_base64(b"f"), "Zg==");
        assert_eq!(image_base64(b"fo"), "Zm8=");
        assert_eq!(image_base64(b"foo"), "Zm9v");
    }

    #[test]
    fn inheritance_is_recursive_and_never_inferred_from_proximity() {
        let mut family = WindowFamily::default();
        assert!(family.include(1));
        family.reconcile(&BTreeSet::from([1, 2, 3, 4, 5]), &[(2, 3), (1, 2), (4, 5)]);
        assert_eq!(family.windows().collect::<Vec<_>>(), [1, 2, 3]);
        family.reconcile(&BTreeSet::from([3, 4, 5]), &[]);
        assert_eq!(family.windows().collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn a_closed_parent_can_hand_off_to_a_live_child_once() {
        let mut family = WindowFamily::default();
        family.include(1);
        family.reconcile(&BTreeSet::from([2]), &[(1, 2)]);
        assert!(family.contains(2));
        assert!(!family.contains(1));
    }

    #[test]
    fn a_full_family_reuses_a_closed_parents_place_without_retaining_its_authority() {
        let mut family = WindowFamily::default();
        for id in 1..=MAX_WINDOWS as u64 {
            assert!(family.include(id));
        }
        let replacement = MAX_WINDOWS as u64 + 1;
        family.reconcile(&(2..=replacement).collect(), &[(1, replacement)]);
        assert!(family.contains(replacement));
        assert_eq!(family.windows().count(), MAX_WINDOWS);
        let later = replacement + 1;
        family.reconcile(&BTreeSet::from([later]), &[(1, later)]);
        assert!(
            !family.contains(later),
            "a closed window never grants a later unrelated arrival"
        );
    }

    #[test]
    fn an_older_confirmation_names_no_chat_and_labels_are_plain_bounded_text() {
        assert_eq!(
            serde_json::from_value::<WindowSessionCommand>(
                serde_json::json!({"action": "confirm", "window": 7})
            )
            .unwrap(),
            WindowSessionCommand::Confirm {
                window: 7,
                label: String::new(),
                tint: 0,
            }
        );
        assert_eq!(
            badge_label("  Scene\none\t take  two "),
            "Scene one take two"
        );
        let long = "x".repeat(MAX_LABEL_CHARS + 10);
        assert_eq!(badge_label(&long).chars().count(), MAX_LABEL_CHARS);
        assert!(validate_badge("Scene one", TINTS - 1).is_ok());
        assert!(validate_badge("Scene one", TINTS).is_err());
        assert!(validate_badge("Scene\none", 0).is_err());
        assert!(validate_badge(&long, 0).is_err());
        let status = WindowSessionStatus {
            phase: "paused".to_owned(),
            ..Default::default()
        };
        assert!(status.holds_a_grant());
        assert!(!WindowSessionStatus::default().holds_a_grant());
        let mut picking = WindowSessionStatus {
            phase: "picking".to_owned(),
            ..Default::default()
        };
        assert!(!picking.holds_a_grant(), "nothing is shared yet");
        picking.windows.push(WindowInfo {
            window: 7,
            title: "Terminal".to_owned(),
            geometry: WindowGeometry {
                epoch: 1,
                origin_x: 0,
                origin_y: 0,
                width: 200,
                height: 100,
                scale_percent: 100,
            },
            hidden: false,
            input_ready: true,
            input: WindowInputReadiness::default(),
        });
        assert!(
            picking.holds_a_grant(),
            "choosing a second window keeps the first shared"
        );
        assert!(
            !serde_json::to_string(&status)
                .unwrap()
                .contains("badge_presses"),
            "an unpressed badge is not sent"
        );
    }

    #[test]
    fn confirm_names_its_window_and_badge_and_resume_carries_nothing() {
        for (command, wire) in [
            (
                WindowSessionCommand::Confirm {
                    window: 7,
                    label: "Scene one".to_owned(),
                    tint: 3,
                },
                serde_json::json!({"action": "confirm", "window": 7, "label": "Scene one", "tint": 3}),
            ),
            (
                WindowSessionCommand::Resume,
                serde_json::json!({"action": "resume"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&command).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<WindowSessionCommand>(wire).unwrap(),
                command
            );
        }
    }

    #[test]
    fn the_complete_input_batch_is_validated_before_any_event() {
        let mut request = WindowOperation::Input {
            window: 1,
            geometry: WindowGeometry {
                epoch: 1,
                origin_x: 0,
                origin_y: 0,
                width: 200,
                height: 100,
                scale_percent: 100,
            },
            events: vec![WindowInput::Motion { x: 199, y: 99 }],
        };
        assert!(request.validate().is_ok());
        if let WindowOperation::Input { events, .. } = &mut request {
            events.push(WindowInput::Motion { x: 200, y: 0 });
        }
        assert!(request.validate().is_err());
    }
}
