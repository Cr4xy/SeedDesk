//! Compatible shared surface API, backed by the focused UI libraries.
#![forbid(unsafe_code)]

pub use seeddesk_service_wire::file_chooser;
pub mod file_manager;
pub mod hidden_characters;
pub mod network_activity;
pub mod notepad_owner;

pub use seeddesk_accessibility::accessibility;
pub use seeddesk_appearance::appearance;
pub use seeddesk_interaction::*;
pub use seeddesk_text::{composition, emoji_catalog, text_edit, text_history, text_layout};
// The app-call, inventory identity and inventory text contracts the core
// shares, under the paths apps have always named them by.
pub use seeddesk_ui_contract::{app_calls, inventory_identity, inventory_text};

#[cfg(test)]
mod compatibility_tests {
    #[test]
    fn legacy_paths_share_editor_commands_and_font_storage() {
        let mut editor: seeddesk_text::text_edit::Editor =
            super::text_edit::Editor::with_text("shared".to_owned());
        editor.apply(super::TextFieldEdit::SelectAll);
        editor.insert_str("same owner");
        assert_eq!(editor.text(), "same owner");
        assert!(std::ptr::eq(
            super::text_layout::fonts::sans_bytes(),
            seeddesk_text::text_layout::fonts::sans_bytes(),
        ));
    }
}
