//! Keyboard settings tabs: each tab except Typing (key_repeat) is an app::App instance showing a
//! View.
//! Live seat state comes from keymap, available options from registry, and desktop changes go
//! through service.

pub mod app;
pub use app::View;
pub mod character_view;
pub mod characters;
pub mod command_editor;
pub mod desktop_shortcuts;
#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
pub mod geom;
pub mod inspect;
pub mod key_repeat;
pub mod keymap;
pub mod layout;
pub mod layout_memory;
pub mod paint;
pub mod registry;
pub mod service;
pub mod shortcuts;
pub mod shutdown_shortcut;
pub mod theme;
pub(crate) use seeddesk_app_drawing::widget;

mod adapter;
pub use adapter::KeyboardPage;

mod work;

#[cfg(test)]
mod localization_tests;
