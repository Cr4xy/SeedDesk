//! Shared owned-text contracts, editing, shaping, layout and font assets.
#![forbid(unsafe_code)]

pub use seeddesk_ui_contract::composition;
pub mod emoji_catalog;
pub mod field_commands;
pub mod text_edit;
pub mod text_history;
pub mod text_layout;
pub use field_commands::{
    text_field_command, TextDirection, TextFieldCommand, TextFieldEdit, TextFieldKey,
    TextFieldModifiers,
};
