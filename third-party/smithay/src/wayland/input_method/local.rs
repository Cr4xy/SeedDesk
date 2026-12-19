//! SeedDesk patch: compositor-owned fields have no application surface.
use crate::utils::{Logical, Rectangle};
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::ContentPurpose;

/// Opaque compositor identity and content revision; never a client identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTextInputTarget {
    /// Editable lifetime.
    pub identity: u64,
    /// Context revision.
    pub revision: u64,
}

/// Validated context supplied by the compositor, in logical output coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTextInput {
    /// Context this engine batch is bound to.
    pub target: LocalTextInputTarget,
    /// Protocol-sized UTF-8 window and byte offsets.
    pub surrounding: Option<(String, u32, u32)>,
    /// Input purpose.
    pub purpose: ContentPurpose,
    /// Logical anchor; compositor owns placement and output constraints.
    pub rectangle: Rectangle<i32, Logical>,
}

/// One pending engine batch. Last request of each kind wins until commit.
#[derive(Clone, Debug, Default)]
pub struct LocalTextInputUpdate {
    /// Bytes preceding the cursor.
    pub before: u32,
    /// Bytes after the cursor.
    pub after: u32,
    /// Committed string, including an explicitly empty string.
    pub commit: Option<String>,
    /// Transient string and its UTF-8 cursor offsets.
    pub preedit: Option<(String, i32, i32)>,
}
