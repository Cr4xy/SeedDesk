use super::*;
use seeddesk_core::desktop_protocol::{
    PointerButtonOrigin, PointerDevice, PointerDeviceConfiguration, PointerDeviceInventory,
    PointerDeviceKind, PointerSettings, MAX_POINTER_DEVICES,
};
use seeddesk_window_policy::content_fit::*;
use seeddesk_window_policy::{tiling::*, virtual_desktops::*};

// The feature modules share this private parent namespace. That keeps the
// extraction faithful to the former compilation unit without promoting its
// implementation details to the rest of the binary crate.
mod accessibility_settings;
mod activation;
mod app_choices;
mod appearance_crash;
mod appearance_policy;
mod application_crash;
mod application_shortcuts;
mod automatic_display;
mod autoscroll;
mod autostart;
mod background_consent;
use seeddesk_portal_policy::background_policy;
mod background_runtime;
mod background_startup;
mod backgrounds;
mod bar;
mod bar_edge;
mod braid;
mod camera_awareness_ui;
mod camera_consent;
mod camera_inset;
pub(crate) mod camera_policy;
mod capture;
mod charge_policy;
mod chooser_walk;
mod clipboard_history;
mod consent_dialog;
mod consent_settle;
mod constants;
mod content_fit;
mod context_menus;
mod contours;
mod cooperation;
mod cursor_companion;
mod cursor_fun;
mod cursor_policy;
mod cursor_swing;
mod cursor_theme;
mod default_applications;
mod desktop_access;
mod desktop_actions;
mod desktop_grid;
mod desktop_intent;
mod desktop_mutations;
mod desktop_reader {
    pub(super) use seeddesk_wait::BoundedReader as DesktopReader;
}
mod desktop_shortcuts;
mod dictation;
mod dimensions;
mod direct_input;
mod display_color;
mod display_color_import;
mod display_color_picker;
mod display_color_runtime;
mod display_color_settings;
#[cfg(test)]
mod display_color_tests;
mod display_confirmation;
mod drag_hover;
mod dropdown_terminal;
use seeddesk_desktop_input::dwell_policy;
mod dwell_runtime;
mod dynamic_launcher_activation;
mod dynamic_launcher_consent;
use seeddesk_desktop_applications::dynamic_launcher_namespace;
mod dynamic_launcher_recipe;
mod dynamic_launcher_service;
mod dynamic_launcher_source;
mod dynamic_launcher_worker;
mod email_compose;
mod emoji_menu;
mod eyedropper;
mod file_chooser;
pub(crate) mod file_manager;
mod fixed_shortcuts;
mod flock;
mod flow_print;
mod foreground;
mod host_keyboard;
mod input_method;
mod interaction_route;
mod key_repeat;
mod keyboard_aids;
mod keyboard_capture;
mod keyboard_layout_memory;
mod keyboard_policy;
mod kinegram;
mod launch_placeholders;
mod layer_panels;
mod locale_settings;
mod lock_cards;
mod lock_devices;
mod lock_forecast;
mod lock_keyboard;
mod lock_shell;
mod login_environment;
mod magnetism;
mod manifest;
mod menus;
mod migration;
mod mouse_buttons;
mod mouse_keys;
mod mouse_policy;
use seeddesk_desktop_applications::native_source;
mod notification_detail;
mod notification_policy;
mod notification_policy_error;
mod notification_ui;
mod scratchpad;
mod screen_sharing;
mod tab_groups;
mod touchpad_gestures;
use direct_input::*;
use emoji_menu::*;
use touchpad_gestures::*;
mod granular;
mod growth;
mod inlay;
mod living_background;
mod onscreen_keyboard;
mod open_with;
mod opening_services;
mod optics;
mod output_shell;
mod outward;
mod own_files;
mod particles;
mod photogram;
mod picture_save;
mod pointer_flair;
mod pointer_input;
mod polkit_shell;
mod portal_color;
mod portal_notification_clicks;
mod portal_notification_delivery;
mod portal_notification_registered;
mod portal_notification_service;
mod portal_notification_sources;
mod portal_notifications;
mod portal_questions;
mod portal_share_semantics;
mod portal_shell;
mod portal_wallpaper;
mod power;
mod power_settings;
mod printing;
mod private_state;
mod puppet;
mod raster;
mod reference_windows;
mod removable_media_shell;
#[cfg(test)]
mod resource_accounting_tests;
pub(crate) mod resource_open;
mod retained_scene;
#[cfg(test)]
mod retained_scene_tests;
mod route;
mod runtime;
mod runtime_exports;
mod scene;
mod scene_capture;
mod scene_dwell;
mod scene_grid;
mod scene_journal;
mod scene_keyboard;
mod scene_lock;
mod scene_menus;
mod scene_painter;
mod scene_settings;
mod scene_shell;
mod scene_skins;
mod screen_effect;
mod screen_reader_policy;
mod session_scenes;
mod settings_calendar;
mod shell_accessibility;
mod shell_commands;
mod shell_config;
mod shell_focus;
mod shell_motion;
mod shown_text;
mod shutdown_shortcut;
mod start_menu;
mod startup_arrangements;
mod state;
mod status_bar;
mod status_marks;
mod strings;
mod surface_identity;
mod switcher;
mod tablet_settings;
mod terminal;
mod text_input;
mod theme_access;
mod theme_audio_policy;
mod tiling;
mod title_bar_live;
mod transfer_mediation;
mod trash_policy;
#[path = "tray.rs"]
mod tray_controls;
mod tray_overflow;
mod typing_sparks;
mod ui_inventory;
mod user_profile;
mod virtual_desktops;
mod widget_picker;
mod window_bend;
mod window_interaction;
mod window_keyboard;
mod window_physics;
mod window_policy;
mod window_recovery;
mod window_recovery_view;
mod window_rules;
mod zoom_policy;

use accessibility_settings::*;
use activation::*;
use app_choices::*;
use appearance_crash::*;
use appearance_policy::*;
use application_crash::*;
use application_shortcuts::*;
use automatic_display::*;
use autoscroll::*;
use autostart::*;
use background_consent::*;
use background_runtime::*;
use backgrounds::*;
use bar::*;
use bar_edge::*;
use camera_awareness_ui::*;
use camera_consent::*;
use camera_inset::*;
use camera_policy::*;
use capture::*;
use charge_policy::*;
use chooser_walk::*;
use clipboard_history::*;
use consent_dialog::*;
use consent_settle::*;
use constants::*;
use content_fit::*;
use context_menus::*;
use cursor_companion::*;
use cursor_fun::*;
use cursor_policy::*;
use cursor_swing::*;
use cursor_theme::*;
use desktop_actions::*;
use desktop_grid::*;
use desktop_mutations::*;
use desktop_shortcuts::*;
use dictation::*;
use display_color::*;
use display_color_import::*;
use display_color_picker::*;
use display_color_runtime::*;
use display_color_settings::*;
use display_confirmation::*;
use drag_hover::*;
use dropdown_terminal::*;
use dwell_runtime::*;
use dynamic_launcher_consent::*;
use file_chooser::*;
use fixed_shortcuts::*;
use foreground::*;
use input_method::*;
use interaction_route::*;
use key_repeat::*;
use keyboard_aids::*;
use keyboard_capture::*;
use keyboard_layout_memory::*;
use keyboard_policy::*;
use launch_placeholders::*;
use layer_panels::*;
use locale_settings::*;
use lock_cards::*;
use lock_devices::*;
use lock_forecast::*;
use lock_keyboard::*;
use lock_shell::*;
use login_environment::*;
use manifest::*;
use menus::*;
#[cfg(test)]
pub(crate) use menus::{declared_identity_for_test, declared_picture_probe_count};
use migration::*;
use mouse_buttons::*;
use mouse_keys::*;
use mouse_policy::*;
use notification_detail::*;
use notification_policy::*;
use notification_policy_error::*;
use notification_ui::*;
use onscreen_keyboard::*;
use open_with::*;
pub(crate) use output_shell::ring_doorbell;
use output_shell::*;
use own_files::*;
use picture_save::*;
use pointer_flair::*;
use pointer_input::*;
use polkit_shell::*;
use portal_color::*;
use portal_questions::*;
use portal_shell::*;
use power::*;
use power_settings::*;
use printing::*;
use private_state::*;
pub(crate) use private_state::{BrokerRequest, DesktopResponse, DesktopState};
use raster::*;
use reference_windows::*;
use removable_media_shell::*;
use runtime::*;
use scene::*;
use scene_capture::*;
use scene_dwell::*;
use scene_grid::*;
use scene_journal::*;
use scene_keyboard::*;
use scene_lock::*;
use scene_menus::*;
use scene_painter::*;
use scene_settings::*;
use scene_shell::*;
use scene_skins::*;
use scratchpad::*;
use screen_reader_policy::*;
use screen_sharing::*;
use session_scenes::*;
use settings_calendar::*;
use shell_accessibility::*;
use shell_commands::*;
use shell_config::*;
use shell_focus::*;
use shell_motion::*;
use shutdown_shortcut::*;
use start_menu::*;
use startup_arrangements::*;
use state::*;
use status_bar::*;
use status_marks::*;
use surface_identity::*;
use switcher::*;
use tab_groups::*;
use tablet_settings::*;
use terminal::*;
use text_input::*;
use theme_audio_policy::*;
use tiling::*;
use title_bar_live::*;
use transfer_mediation::*;
use trash_policy::*;
use tray_controls::*;
use tray_overflow::*;
use typing_sparks::*;
use ui_inventory::*;
use user_profile::*;
use virtual_desktops::*;
use widget_picker::*;
use window_interaction::*;
use window_keyboard::*;
use window_policy::*;
use window_recovery::*;
use window_recovery_view::*;
use window_rules::*;
use zoom_policy::*;

pub(crate) fn run() {
    runtime::run();
}

pub(crate) fn session_home() -> Option<&'static Path> {
    desktop_grid::session_home()
}

pub(crate) fn protected_places() -> seeddesk_core::protected_places::ProtectedPlaces {
    desktop_grid::protected_places()
}

// What the warning collector names when a row of its own opens Settings.
pub(crate) use constants::SETTINGS_APPLICATION_ID;

#[cfg(test)]
#[path = "../tests/mod.rs"]
pub(crate) mod tests;

#[cfg(test)]
mod portal_test_support;

#[cfg(test)]
mod application_catalog_agreement {
    #[test]
    fn deferred_missing_identity_keeps_generation_picture_probes_stable() {
        crate::program::check_deferred_missing_identity(
            super::declared_picture_probe_count,
            super::declared_identity_for_test,
        );
    }
}
