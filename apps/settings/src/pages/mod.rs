//! Each page keeps its original control app's model, backend, layout, and painting in its own
//! submodule, plus a thin adapter translating window events.

use seeddesk_app_drawing::text::Text;
use seeddesk_app_window::shell::{self as window_shell, calloop::LoopHandle};

use crate::form::FormPage;
use crate::page::{entry, Page, PageId};
use crate::tabbed::Tabbed;
use crate::Settings;

mod accessibility;
mod account;
pub(crate) mod appearance;
mod asset_repositories;
#[cfg(test)]
pub(crate) use appearance::app::App as GalleryAppearance;
#[cfg(test)]
pub(crate) use appearance::paint::frame as paint_gallery_appearance;
pub(crate) use seeddesk_settings_connections::pages::bluetooth;
pub(crate) mod camera;
mod clipboard_history;
pub mod default_applications;
mod dictation;
mod displays;
pub(crate) mod fingerprints;
mod fingerprints_form;
pub(crate) mod firmware;
mod firmware_form;
mod fun;
mod graphics;
pub(crate) mod installations;
pub(crate) use seeddesk_settings_input::keyboard;
mod keyrings;
mod language;
pub(crate) use seeddesk_settings_input::mouse;
mod network;
use seeddesk_settings_connections::pages::network_activity;
mod notifications;
mod own_files;
mod power;
pub(crate) mod printers;
use seeddesk_settings_connections::pages::screen_sharing;
mod saved_appearance;
pub(crate) mod security_keys;
mod security_keys_form;
mod sound;
mod startup;
pub(crate) use seeddesk_settings_input::tablet;
mod time;
pub(crate) use seeddesk_settings_input::touchpad_gestures;
mod startup_windows;
mod window_rules;

pub struct Environment {
    /// Navigation hint only. The protected page builds the actual requests independently.
    pub theme_review: std::sync::Arc<seeddesk_wait::Shared<Option<String>>>,
    /// Finite workers retained until the whole shell has returned.
    pub workers: seeddesk_app_storage::owned_work::RunWorkers,
    /// The window's loop. A callback put on it receives the whole window:
    /// this app's [`Settings`] beside the shared shell's desk, which
    /// [`Settings::with_page`] finds a page in.
    pub loop_handle: LoopHandle<'static, window_shell::Shell<Settings>>,
    /// The picture the window was started to make the desktop's background.
    /// The appearance page takes it the one time it is opened.
    pub picture: Option<String>,
}

impl Environment {
    pub fn connections(&self) -> seeddesk_settings_connections::Environment {
        seeddesk_settings_connections::Environment {
            workers: self.workers.clone(),
            wake: std::sync::Arc::new(crate::wake::ring),
        }
    }
    pub fn wake(&self) -> Box<dyn Fn() + Send> {
        Box::new(crate::wake::ring)
    }
}

/// Run Settings' background half until the session ends, and answer the
/// status the process exits with: the network page's watch, which keeps its
/// warnings on the desktop's list while no window is open.
pub fn background() -> i32 {
    network::watch::run()
}

/// Opens a page for the first time; `Text::new()` cannot fail on a working build because the
/// typeface is compiled in and already loaded at window startup.
pub fn open(id: PageId, environment: &mut Environment) -> Box<dyn Page> {
    let text = Text::new().expect("the compiled-in typeface loads");
    match id {
        PageId::Appearance => Box::new(appearance::AppearancePage::new(
            text,
            Text::monospace().expect("the compiled-in monospace typeface loads"),
            environment.picture.take(),
        )),
        PageId::Accessibility => Box::new(
            FormPage::new(
                text,
                entry(id).title,
                Box::new(accessibility::model::Settings::new()),
                environment.wake(),
            )
            .with_pointer_assistance_controls(
                seeddesk_ui::accessibility::dwell::DWELL_RESUME_CONTROL_ID,
                seeddesk_ui::accessibility::dwell::DWELL_CANCEL_CONTROL_ID,
            ),
        ),
        PageId::Language => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(language::model::Settings::new()),
            environment.wake(),
        )),
        PageId::Time => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(time::model::Settings::new()),
            environment.wake(),
        )),
        PageId::Account => Box::new(account::AccountPage::new(text, environment)),
        PageId::Notifications => Box::new(notifications::page::open(
            text,
            entry(id).title,
            environment.wake(),
        )),
        PageId::Clipboard => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(clipboard_history::ClipboardHistory::new()),
            environment.wake(),
        )),
        PageId::Dictation => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(dictation::Dictation::new()),
            environment.wake(),
        )),
        PageId::Power => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(power::Power::new()),
            environment.wake(),
        )),
        PageId::Startup => {
            let tabs = entry(id).tabs;
            let new_text = || Text::new().expect("the compiled-in typeface loads");
            Box::new(Tabbed::new(
                text,
                entry(id).tabbed(),
                vec![
                    Box::new(startup::StartupPage::new(new_text())),
                    Box::new(FormPage::new(
                        new_text(),
                        tabs[1].title,
                        Box::new(startup_windows::StartupWindows::new()),
                        environment.wake(),
                    )),
                ],
            ))
        }
        PageId::WindowRules => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(window_rules::WindowRules::new()),
            environment.wake(),
        )),
        PageId::DefaultApplications => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(default_applications::DefaultApplications::new()),
            environment.wake(),
        )),
        PageId::Keyboard => {
            let tabs = entry(id).tabs;
            Box::new(Tabbed::new(
                text,
                crate::page::entry(id).tabbed(),
                vec![
                    Box::new(keyboard::KeyboardPage::new(
                        Text::new().expect("the compiled-in typeface loads"),
                        keyboard::View::Layouts,
                    )),
                    Box::new(FormPage::new(
                        Text::new().expect("the compiled-in typeface loads"),
                        tabs[1].title,
                        Box::new(keyboard::key_repeat::Typing::new()),
                        environment.wake(),
                    )),
                    Box::new(keyboard::KeyboardPage::new(
                        Text::new().expect("the compiled-in typeface loads"),
                        keyboard::View::DesktopShortcuts,
                    )),
                    Box::new(keyboard::KeyboardPage::new(
                        Text::new().expect("the compiled-in typeface loads"),
                        keyboard::View::AppShortcuts,
                    )),
                ],
            ))
        }
        PageId::Mouse => Box::new(mouse::MousePage::new(text, environment.workers.clone())),
        PageId::Fun => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(fun::model::Settings::new()),
            environment.wake(),
        )),
        PageId::TouchpadGestures => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(touchpad_gestures::TouchpadGestures::new()),
            environment.wake(),
        )),
        PageId::Tablet => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(tablet::adapter::Settings::default()),
            environment.wake(),
        )),
        PageId::Bluetooth => Box::new(bluetooth::BluetoothPage::new(
            text,
            &environment.connections(),
        )),
        PageId::Keyrings => Box::new(keyrings::KeyringsPage::new(text, environment)),
        PageId::Fingerprints => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(fingerprints_form::Fingerprints::new()),
            environment.wake(),
        )),
        PageId::SecurityKeys => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(security_keys_form::SecurityKeys::new()),
            environment.wake(),
        )),
        PageId::Displays => Box::new(displays::open(text, || environment.wake())),
        PageId::Graphics => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(graphics::Graphics::new()),
            environment.wake(),
        )),
        PageId::Firmware => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(firmware_form::Firmware::new()),
            environment.wake(),
        )),
        PageId::Network => {
            let tabs = entry(id).tabs;
            let new_text = || Text::new().expect("the compiled-in typeface loads");
            Box::new(Tabbed::new(
                text,
                crate::page::entry(id).tabbed(),
                vec![
                    Box::new(network::NetworkPage::new(
                        new_text(),
                        &environment.connections(),
                    )),
                    Box::new(FormPage::new(
                        new_text(),
                        tabs[1].title,
                        Box::new(network_activity::Settings::new()),
                        environment.wake(),
                    )),
                ],
            ))
        }
        PageId::Printers => Box::new(printers::PrintersPage::new(text)),
        PageId::Sound => Box::new(sound::SoundPage::new(text, environment)),
        PageId::Camera => Box::new(camera::view::CameraPage::new(text)),
        PageId::ScreenSharing => Box::new(FormPage::new(
            text,
            entry(id).title,
            screen_sharing::new_model(),
            environment.wake(),
        )),
        PageId::AssetRepositories => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(asset_repositories::model::AssetRepositories::new(
                environment.theme_review.clone(),
            )),
            environment.wake(),
        )),
        PageId::Installations => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(installations::Installations::new()),
            environment.wake(),
        )),
        PageId::OwnFiles => Box::new(FormPage::new(
            text,
            entry(id).title,
            Box::new(own_files::OwnFiles::new()),
            environment.wake(),
        )),
    }
}
