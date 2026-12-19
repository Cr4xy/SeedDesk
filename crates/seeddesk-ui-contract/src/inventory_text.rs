//! The text-value contract used by the desktop and application inventories.

pub const MAX_BYTES: usize = 4096;

/// Validate non-secret text without wire structs: read-only text forbids editor selection, input
/// selections must be UTF-8 boundaries, and combo boxes report their shown answer as read-only text
/// (spoken after the name by screen readers).
/// Callers separately validate control-ID syntax and uniqueness across the complete inventory.
pub fn validate(
    role: &str,
    has_control_id: bool,
    text: &str,
    complete: bool,
    selection: Option<(usize, usize)>,
) -> Result<(), &'static str> {
    let input = matches!(role, "text-field" | "text_field");
    let read_only = matches!(role, "label" | "warning" | "combobox");
    if (!input && !read_only)
        || !has_control_id
        || text.len() > MAX_BYTES
        || (read_only && selection.is_some())
    {
        return Err("inventory value requires bounded non-secret text with a stable ID; only input fields carry selections");
    }
    if let Some((anchor, cursor)) = selection {
        if !complete || !text.is_char_boundary(anchor) || !text.is_char_boundary(cursor) {
            return Err("inventory selection must name UTF-8 boundaries in the complete value");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "inventory_text_tests.rs"]
mod tests;
