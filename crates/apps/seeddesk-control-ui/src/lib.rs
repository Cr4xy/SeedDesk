#![forbid(unsafe_code)]
//! Use `run` for a standalone settings form window.
//! Embedded pages build a `form::App` with their own `theme::Style`, feeding it events and calling
//! `paint::frame` and `inspect`.

pub mod about;
pub mod commands;
pub mod dropdown;
pub mod form;
pub mod inspect;
pub mod leaving;
pub mod localization;
pub mod paint;
pub mod picker;
pub mod theme;
use crate::shared::keys;
use crate::shared::scroll_view::Wheel;
use crate::shared::shell::{
    self, calloop, Application, CursorShape, Desk, Frame, PointerEvent, PointerEventKind, WindowId,
    BTN_LEFT,
};
use crate::shared::text::Text;
pub use dropdown::{DropdownOption, DropdownRow};
use form as app;
pub use form::{Action, Model, NumberRow, Row, RowKind, View};
pub use leaving::UnsavedForm;
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_ui::TextFieldKey;
use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};
pub use theme::{Palette, Style};

use crate::app::{App, Key};

/// The calling app's catalog identifier, read from its own manifest at
/// compile time; pass it as `run`'s identity.
pub use seeddesk_app_ui::this_application_id;

/// Opens `model` in a standalone window until closed or Escape goes unhandled, prompting if
/// `Model::unsaved` is set.
/// Errors if `identity` is not a SeedDesk application ID or the window shell refuses.
pub fn run(
    identity: &'static str,
    title: &'static str,
    model: Box<dyn Model>,
) -> Result<(), Box<dyn std::error::Error>> {
    open(identity, title, model, None)
}

pub(crate) fn open(
    identity: &'static str,
    title: &'static str,
    model: Box<dyn Model>,
    about: Option<crate::shared::about::Info>,
) -> Result<(), Box<dyn std::error::Error>> {
    // Every SeedDesk-compatible window records its frames under the identity
    // its manifest declares, which callers pass through `this_application_id!`.
    let component = seeddesk_app_ui::stall::SeedDeskComponent::from_id(identity)
        .filter(|component| {
            matches!(
                component,
                seeddesk_app_ui::stall::SeedDeskComponent::Application(_)
            )
        })
        .ok_or("this window's identity is not a SeedDesk application identifier")?;
    let window = shell::Window::new(title, theme::initial_width(), theme::initial_height())
        .minimum(theme::minimum_width(), theme::minimum_height());
    shell::run(component, window, |desk, _| {
        // The model answers from a thread of its own; its answer rings the
        // window's loop, so the window looks at once rather than on a timer.
        let (bell, rung) = calloop::ping::make_ping()?;
        desk.handle()
            .insert_source(rung, |(), (), _| {})
            .map_err(|error| error.error)?;
        let text = Text::new()?;
        Ok(Controls {
            about,
            app: App::new(
                text,
                title,
                model,
                Box::new(move || bell.ping()),
                Style::WINDOW,
            )
            .with_theme_style(Style::window),
        })
    })
}

struct Controls {
    about: Option<crate::shared::about::Info>,
    app: App,
}

impl Application for Controls {
    fn observe_pointer_assistance(&mut self, _: WindowId, enabled: bool) {
        self.app.observe_pointer_assistance(enabled);
    }

    fn pointer_target(
        &self,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<seeddesk_ui::accessibility::pointer::PointerTarget> {
        self.app.pointer_target(x, y)
    }

    fn assist_pointer(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: Option<&seeddesk_ui::accessibility::pointer::PointerTarget>,
        target: &seeddesk_ui::accessibility::pointer::PointerTarget,
        operation: seeddesk_ui::accessibility::pointer::PointerOperation,
        position: (f64, f64),
    ) -> bool {
        operation == seeddesk_ui::accessibility::pointer::PointerOperation::PrimaryClick
            && self.app.assisted_click(target, position)
    }
    fn about(&self) -> Option<crate::shared::about::Info> {
        self.about
    }

    type Fields<'a> = &'a mut App;

    fn fields(&mut self, _: WindowId) -> &mut App {
        &mut self.app
    }

    fn commands(&self, _: WindowId) -> crate::shared::commands::Table<u32> {
        self.app.command_table()
    }

    fn command(&mut self, _: &mut Desk<Self>, _: WindowId, action: u32) -> bool {
        self.app.run_table_command(action)
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        paint::frame(&mut frame.canvas(), &self.app);
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.app.text.set_scale(scale);
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        self.app.appearance_changed();
        if layout_changed {
            // Cached row measurements include font, text size and render
            // scale, so the next layout invalidates them as needed. Restate
            // the minimum window size, which the current text size decides.
            for window in desk.windows().collect::<Vec<_>>() {
                desk.set_minimum(window, theme::minimum_width(), theme::minimum_height());
            }
        }
    }

    fn key(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &shell::Key<'_>) -> bool {
        if let Some(handled) = self.app.table_key(&key.press(), key.keysym()) {
            return handled;
        }
        let typed = key.typed();
        let pressed = key_of(key.event.keysym, key.seat).unwrap_or(Key::Character);
        if pressed == Key::Character && typed.is_none() {
            return false;
        }
        if self.app.key(pressed, key.modifiers, typed.as_deref()) {
            return true;
        }
        if pressed == Key::Escape {
            // The form leaves Escape to the window around it, and this window
            // closes on it, asking first about settings nobody saved.
            if self.app.request_close() {
                desk.close(window);
            }
            return true;
        }
        false
    }

    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        if self.app.request_close() {
            desk.close(window);
        } else {
            desk.redraw(window);
        }
    }

    fn keyboard_focus(&mut self, _: &mut Desk<Self>, _: WindowId, focused: bool) -> bool {
        // The search box is the only place this window puts keys, so it
        // holds them for as long as the window does — and the caret says so.
        self.app.typing_here(focused)
    }

    fn keyboard_removed(&mut self, _: &mut Desk<Self>) -> bool {
        self.app.keyboard_left()
    }

    fn pointer(&mut self, _: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y);
                self.app.press(x, y)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.release(x, y)
            }
            PointerEventKind::Axis { vertical, .. }
                if vertical.discrete != 0 && self.app.wheel_number(x, y, vertical.discrete) =>
            {
                true
            }
            PointerEventKind::Axis { vertical, .. } => self.app.wheel(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        CursorShape::for_button(self.app.hovered_button_state())
    }

    fn wait(&self, _now: std::time::Instant) -> Option<std::time::Duration> {
        self.app.next_settle()
    }

    fn poll(&mut self, desk: &mut Desk<Self>, _: std::time::Instant) {
        if self.app.poll() {
            for window in desk.windows().collect::<Vec<_>>() {
                desk.set_title(window, &self.app.view.title);
                desk.redraw(window);
            }
        }
        if self.app.take_close() {
            for window in desk.windows().collect::<Vec<_>>() {
                desk.close(window);
            }
        }
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        inspect::payload(&self.app, x, y)
    }

    fn focus_geometry(
        &self,
        _: WindowId,
    ) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        inspect::focus_geometry(&self.app)
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        inspect::inventory(&self.app, max_nodes)
    }
}

/// Maps a keysym to a form `Key`, returning `None` for plain letters meant for text input (shared
/// by embedded pages).
/// Uses the shared window key vocabulary so keypad movement and editing keys match every other
/// window.
pub fn key_of(keysym: Keysym, modifiers: Modifiers) -> Option<Key> {
    use keys::Key as Shared;
    let modifiers = keys::modifiers(modifiers);
    Some(match Shared::from_keysym(keysym.raw()) {
        Some(Shared::Tab) => Key::Tab(modifiers.shift),
        Some(Shared::Up) => Key::Up,
        Some(Shared::Down) => Key::Down,
        Some(Shared::PageUp) => Key::PageUp,
        Some(Shared::PageDown) => Key::PageDown,
        // Home and End walk the list rather than the search box while nothing
        // is being typed, because the list is what this window is; with a
        // search under way they belong to the line it is typed on.
        Some(Shared::Home) if modifiers.control => Key::Home,
        Some(Shared::End) if modifiers.control => Key::End,
        Some(Shared::Enter) => Key::Enter,
        Some(Shared::Escape) => Key::Escape,
        Some(
            key @ (Shared::Home
            | Shared::End
            | Shared::Left
            | Shared::Right
            | Shared::Backspace
            | Shared::Delete),
        ) => Key::Field(keys::text_field_key(key, None, modifiers)?),
        None if modifiers.control && matches!(keysym, Keysym::a | Keysym::A) => {
            Key::Field(TextFieldKey::SelectAll)
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{key_of, Key, Keysym, Modifiers};
    use seeddesk_ui::TextFieldKey;

    #[test]
    fn a_form_reads_its_keys_through_the_vocabulary_every_window_shares() {
        let plain = Modifiers::default();
        let control = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(key_of(Keysym::Tab, plain), Some(Key::Tab(false)));
        assert_eq!(key_of(Keysym::ISO_Left_Tab, shift), Some(Key::Tab(true)));
        assert_eq!(key_of(Keysym::Return, plain), Some(Key::Enter));
        assert_eq!(key_of(Keysym::KP_Enter, plain), Some(Key::Enter));
        assert_eq!(key_of(Keysym::Escape, plain), Some(Key::Escape));
        assert_eq!(key_of(Keysym::Page_Down, plain), Some(Key::PageDown));
        assert_eq!(
            key_of(Keysym::KP_Up, plain),
            Some(Key::Up),
            "the keypad's movement keys are the keys they copy"
        );
        assert_eq!(
            key_of(Keysym::Home, plain),
            Some(Key::Field(TextFieldKey::Home))
        );
        assert_eq!(key_of(Keysym::Home, control), Some(Key::Home));
        assert_eq!(key_of(Keysym::End, control), Some(Key::End));
        assert_eq!(
            key_of(Keysym::KP_Delete, plain),
            Some(Key::Field(TextFieldKey::Delete))
        );
        assert_eq!(
            key_of(Keysym::Left, control),
            Some(Key::Field(TextFieldKey::Left))
        );
        for letter in [Keysym::a, Keysym::A] {
            assert_eq!(
                key_of(letter, control),
                Some(Key::Field(TextFieldKey::SelectAll))
            );
        }
        assert_eq!(key_of(Keysym::a, plain), None, "a letter is only typed");
        assert_eq!(
            key_of(Keysym::c, control),
            None,
            "a form's line copies nothing by itself"
        );
        assert_eq!(key_of(Keysym::F5, plain), None);
    }
}

mod shared {
    pub use seeddesk_app_documents::document;
    pub use seeddesk_app_drawing::{canvas, geom, icon, text, widget, widget_source};
    #[cfg(test)]
    pub use seeddesk_app_media::frame_png;
    pub use seeddesk_app_services::{localtime, regional};
    pub use seeddesk_app_storage::watch;
    #[cfg(test)]
    pub use seeddesk_app_widgets::localization;
    #[cfg(test)]
    pub use seeddesk_app_widgets::style_gallery;
    pub use seeddesk_app_widgets::{
        choice, combobox, commands, controls, date_picker, field, field_input, keys, number_field,
        scroll_view, scrollbar, tooltip,
    };
    pub use seeddesk_app_window::{about, shell};
    pub use seeddesk_wait as wait;
}
