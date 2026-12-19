//! A generation-owned field, independent of application windows and identities.
use super::*;
use seeddesk_ui_contract::composition::{Context as TextContext, Purpose};

/// Cursor coordinates are logical pixels relative to this output's origin.
/// Editable content and revision policy remain in the generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopTextInput {
    pub output: usize,
    pub context: TextContext,
}

pub fn validate_desktop_text_input(input: &DesktopTextInput, outputs: &[Rect]) -> Result<()> {
    let Some(output) = outputs.get(input.output) else {
        bail!("text input names no output");
    };
    let context = &input.context;
    if context.target.identity == 0 || context.target.revision == 0 {
        bail!("text input needs a nonzero identity and revision");
    }
    // Credentials never cross this route, even if a caller labels them otherwise.
    if context.sensitive || context.purpose == Purpose::Password {
        bail!("sensitive text input stays on the trusted local path");
    }
    let cursor = context.cursor_rectangle;
    if cursor.width < 0
        || cursor.height < 0
        || cursor.x < 0
        || cursor.y < 0
        || i64::from(cursor.x) + i64::from(cursor.width) > i64::from(output.width)
        || i64::from(cursor.y) + i64::from(cursor.height) > i64::from(output.height)
    {
        bail!("text input cursor is outside its output");
    }
    if let Err(error) = context.validate() {
        bail!("invalid text input context: {error:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_ui_contract::composition::{CursorRectangle, SurroundingText, Target};
    fn context() -> DesktopTextInput {
        DesktopTextInput {
            output: 0,
            context: TextContext {
                target: Target {
                    identity: 1,
                    revision: 1,
                },
                purpose: Purpose::Search,
                sensitive: false,
                cursor_rectangle: CursorRectangle {
                    x: 10,
                    y: 20,
                    width: 2,
                    height: 20,
                },
                surrounding: Some(SurroundingText {
                    text: "你好".into(),
                    cursor: 6,
                    anchor: 6,
                }),
            },
        }
    }
    #[test]
    fn local_text_context_requires_a_real_output_and_safe_logical_anchor() {
        let outputs = [Rect {
            x: 1000,
            y: -500,
            width: 800,
            height: 600,
        }];
        let mut input = context();
        validate_desktop_text_input(&input, &outputs).unwrap();
        input.output = 1;
        assert!(validate_desktop_text_input(&input, &outputs).is_err());
        input = context();
        input.context.cursor_rectangle.x = i32::MAX;
        assert!(validate_desktop_text_input(&input, &outputs).is_err());
        input = context();
        input.context.cursor_rectangle.y = -1;
        assert!(validate_desktop_text_input(&input, &outputs).is_err());
    }
    #[test]
    fn local_text_context_refuses_credentials_and_invalid_utf8_windows() {
        let outputs = [Rect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        }];
        for sensitive in [true, false] {
            let mut input = context();
            input.context.sensitive = sensitive;
            input.context.purpose = Purpose::Password;
            assert!(validate_desktop_text_input(&input, &outputs).is_err());
        }
        let mut input = context();
        input.context.surrounding.as_mut().unwrap().cursor = 1;
        assert!(validate_desktop_text_input(&input, &outputs).is_err());
        let mut input = context();
        input.context.target.revision = 0;
        assert!(validate_desktop_text_input(&input, &outputs).is_err());
    }
}

/// Broker-observed geometry of one actual current input owner, in logical
/// desktop coordinates. Unavailable and offscreen are distinct observations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum TargetGeometry {
    #[default]
    Unavailable,
    Offscreen,
    Rectangle {
        rectangle: Rect,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopTargetGeometry {
    pub window: Option<u64>,
    /// Stable owner-defined focus identity, never a label or inferred center.
    pub target: Option<String>,
    pub revision: u64,
    pub focus: TargetGeometry,
    pub caret: TargetGeometry,
    /// A window reports a visible private field or private input owns the
    /// keyboard. Includes XIM fields whose purpose cannot be determined.
    /// Neither case requires a caret rectangle.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caret_sensitive: bool,
    /// The currently focused window or field itself takes private input: a
    /// password/PIN/hidden/sensitive text-input field, an active focused XIM
    /// bridge field, or the focused window declaring `set_sensitive_input`.
    /// Unlike `caret_sensitive`, an unfocused window elsewhere does not set
    /// this flag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub focused_caret_sensitive: bool,
    /// A presented application window shows a committed SeedDesk decision.
    /// Independent of keyboard focus and of the optional geometry request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_card_shown: bool,
    /// Screen bounds (with popups, max [`MAX_PRIVATE_AREAS`]) of windows triggering
    /// `caret_sensitive`/`host_card_shown`; desktop pauses decorations only on reached displays, or
    /// all displays if a flag is set with an empty list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub private_areas: Vec<Rect>,
}

/// The most private areas the broker reports ([`DesktopTargetGeometry`]);
/// past it, it reports none and every display counts as reached.
pub const MAX_PRIVATE_AREAS: usize = 64;

#[cfg(test)]
mod geometry_tests {
    use super::*;

    #[test]
    fn geometry_is_changed_only_transport_and_generation_cannot_rewrite_it() {
        let before = crate::desktop_protocol::state::state();
        let mut after = before.clone();
        after.target_geometry = DesktopTargetGeometry {
            window: before.focused_window,
            target: Some("control".into()),
            revision: 1,
            focus: TargetGeometry::Unavailable,
            caret: TargetGeometry::Rectangle {
                rectangle: Rect {
                    x: 100,
                    y: 100,
                    width: 2,
                    height: 20,
                },
            },
            caret_sensitive: true,
            focused_caret_sensitive: true,
            host_card_shown: true,
            private_areas: vec![Rect {
                x: 0,
                y: 0,
                width: 400,
                height: 300,
            }],
        };
        let changes = DesktopChanges::request(&before, &after);
        assert_eq!(changes.target_geometry, Some(after.target_geometry.clone()));
        let mut received = before.clone();
        changes.write_request_into(&mut received).unwrap();
        assert_eq!(received.target_geometry, after.target_geometry);
        assert!(DesktopChanges::request(&received, &received)
            .target_geometry
            .is_none());
        assert!(
            validate_migration(&before, &after).is_err(),
            "the observation is broker-owned"
        );
        after = before.clone();
        after.appearance.zoom_anchor = Some(Rect {
            x: i32::MAX,
            y: 0,
            width: 1,
            height: 1,
        });
        assert!(
            validate_migration(&before, &after).is_err(),
            "the anchor must fit an output"
        );
    }
}
