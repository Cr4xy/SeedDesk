//! What the person approved for an external asset repository, and how a
//! commit's apps compare with it.
//!
//! An external repository builds and runs nothing until the person approves
//! one exact commit; the approvals record then keeps what that commit's apps
//! and themes ask for ([`approvals`]), a file beside it which themes'
//! programs may run ([`theme_modules`]), and one which themes may see the
//! screen ([`theme_sight`]). This crate is those files' formats,
//! the capability types it is written in ([`capabilities`]), the names it is
//! keyed by ([`name`]) and the one comparison that decides whether an app asks
//! for more than was approved ([`capabilities::diff_app_capabilities`]).
//!
//! It is small on purpose. `seeddesk-asset-repositories`, which keeps the
//! configuration, the clones and everything the Mutator does with them,
//! builds on it and re-exports it, and the broker reads the record through it
//! without taking in that crate: only a change to the record's format or to
//! the comparison reaches the broker.

pub mod approvals;
pub mod capabilities;
pub mod name;
pub mod theme_modules;
pub mod theme_permissions;
pub mod theme_sight;

pub use approvals::{
    approved_theme_module, approved_theme_sight, installed_build_may_run, Approvals,
    ApprovedRepository,
};
pub use capabilities::{
    AppCapabilities, ApprovedAppCapabilities, CapabilityEscalation, CapabilityFact,
    HidDeviceCapability, NetworkCapability, RiskLevel,
};
pub use name::RepositoryName;
pub use theme_modules::ThemeModules;
pub use theme_sight::ThemeSight;

pub fn is_valid_commit(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Truncate text to at most limit bytes on a UTF-8 char boundary with an ellipsis, preventing
/// arbitrarily long Git messages from exceeding record size bounds.
pub fn bounded_text(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.len() <= limit {
        return text.to_owned();
    }
    let ellipsis = "…";
    let mut end = limit.saturating_sub(ellipsis.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ellipsis}", text[..end].trim_end())
}

#[cfg(test)]
mod tests {
    use super::{bounded_text, is_valid_commit};

    #[test]
    fn bounded_text_keeps_short_text_and_cuts_long_text_at_a_character() {
        assert_eq!(bounded_text("  short  ", 16), "short");
        let cut = bounded_text("ééééé", 8);
        assert!(cut.len() <= 8, "{cut}");
        assert!(cut.ends_with('…'), "{cut}");
        assert!(cut.starts_with('é'), "{cut}");
    }

    #[test]
    fn only_a_full_lowercase_commit_name_is_a_commit() {
        assert!(is_valid_commit(&"a".repeat(40)));
        assert!(is_valid_commit(&"0".repeat(64)));
        for not in [
            "",
            "main",
            &"a".repeat(39),
            &"A".repeat(40),
            &"g".repeat(40),
        ] {
            assert!(!is_valid_commit(not), "{not}");
        }
    }
}
