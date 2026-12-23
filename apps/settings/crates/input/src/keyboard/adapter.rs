//! Adapts window/Wayland events into App calls.
//! Displays the live keymap compiled and handed over by the compositor, reflecting actual session
//! input rather than pending requests.

use std::any::Any;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_widgets::split_pane::{self, Memory, SplitPane};
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use super::app::{App, Key};
use super::layout;
use super::theme;
use crate::activation::{Show, SECTION_DESKTOP_SHORTCUTS, SECTION_SHORTCUTS};
use crate::localization::text as t;
use crate::page::{Page, Preclose};
use seeddesk_app_widgets::keys;
use seeddesk_control_ui::key_of;

pub struct KeyboardPage {
    app: App,
}

impl KeyboardPage {
    #[cfg(test)]
    pub(super) fn from_test_app(app: App) -> Self {
        Self { app }
    }

    #[cfg(test)]
    pub(super) fn test_app(&mut self) -> &mut App {
        &mut self.app
    }

    pub fn new(text: Text, view: super::app::View) -> Self {
        let mut app = App::for_view(text, view);
        match view {
            super::app::View::Layouts => {}
            super::app::View::DesktopShortcuts => {
                app.super_escape.refresh();
                app.shortcuts.refresh(true);
            }
            super::app::View::AppShortcuts => app.shortcuts.refresh(true),
        }
        Self { app }
    }

    /// Executes a queued character copy using the window-owned clipboard (not held by App).
    /// App verifies the character is still under review and records the outcome for rendering.
    fn copy_character(&mut self, input: &mut Input) -> bool {
        let Some(scalar) = self.app.character_view.copy.take() else {
            return false;
        };
        // A refusal is recorded by the model and shown on the window; the
        // clipboard keeps what it held.
        let _ = self.app.copy_character(&mut input.clipboard, scalar);
        true
    }
}

impl Page for KeyboardPage {
    /// A layout, input method or Super+Escape choice still on its way keeps
    /// the window open until the desktop has it; one that failed is asked
    /// about. A read alone keeps nothing open.
    fn preclose(&self) -> Preclose<'_> {
        if self.app.saving() {
            Preclose::Saving(t("the keyboard settings"))
        } else if self.app.has_unsaved() {
            Preclose::Unsaved(t("the keyboard settings"))
        } else {
            Preclose::Clean
        }
    }

    fn save_before_close(&mut self) {
        self.app.retry_failed();
    }

    fn discard_before_close(&mut self) {
        self.app.discard_failed();
    }

    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, input: &mut Input, action: u32) -> bool {
        let ran = self.app.run_table_command(action);
        self.copy_character(input) | ran
    }

    fn resized(&mut self, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn set_scale(&mut self, scale: i32) {
        self.app.text.set_scale(scale);
    }

    fn appearance_changed(&mut self) {
        self.app.appearance_changed();
    }

    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool {
        let mut changed =
            self.app.poll() | self.app.super_escape.poll() | self.app.shortcuts.poll_status(now);
        changed |= self.app.reveal_filter();
        if let Some(input) = input {
            changed |= input.poll(&mut self.app, now);
        }
        changed
    }

    fn wait(&self) -> Option<Duration> {
        self.app
            .shortcuts
            .status_wait(seeddesk_ui::clock::behaviour())
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        super::paint::frame(canvas, &self.app);
    }

    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        // While the divider between the columns has the keys, the ones it
        // moves by are its own; any other gives them back and is read as ever.
        let mut gave_back = false;
        if self.app.in_use_split.has_keys() {
            if self.app.shortcuts.open {
                gave_back = self.app.in_use_split.give_keys_back();
            } else {
                let layout = layout::compute(&self.app);
                let key =
                    keys::Key::from_keysym(event.keysym.raw()).unwrap_or(keys::Key::Character);
                if split_pane::key_in_window(
                    &mut [(&mut self.app.in_use_split, &layout.split)],
                    key,
                    modifiers.ctrl,
                ) {
                    return true;
                }
                gave_back = true;
            }
        }
        if matches!(
            event.keysym,
            smithay_client_toolkit::seat::keyboard::Keysym::Return
                | smithay_client_toolkit::seat::keyboard::Keysym::KP_Enter
        ) && !self.app.shortcuts.open
        {
            self.app.cancel_catalogue_press();
        }
        let press = keys::KeyPress::read(
            event.keysym.raw(),
            event.utf8.as_deref(),
            keys::modifiers(modifiers),
        );
        if let Some(entry) = self
            .app
            .command_table()
            .matching(&press, event.keysym.raw())
        {
            let ran = self.app.run_table_command(entry.action);
            return self.copy_character(input) | ran;
        }
        if input.key(
            &mut self.app,
            event.keysym.raw(),
            event.utf8.as_deref(),
            keys::modifiers(modifiers),
        ) {
            return true;
        }
        let field_modifiers = keys::modifiers(modifiers);
        let typed = keys::typed_text(event.keysym.raw(), event.utf8.as_deref(), field_modifiers);
        let key = key_of(event.keysym, modifiers).unwrap_or(Key::Character);
        if key == Key::Character && typed.is_none() {
            return gave_back;
        }
        let keyed = self.app.key(key, field_modifiers, typed.as_deref());
        self.copy_character(input) | keyed || gave_back
    }

    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        input.focus(&mut self.app, focused);
        self.app.typing_here(focused);
        if !focused {
            self.app.in_use_split.give_keys_back();
        }
        true
    }

    fn keymap(&mut self, keymap: &str) -> bool {
        // The shortcut tabs show neither the layouts nor the one typing:
        // compiling the keymap and asking the desktop would be for nothing.
        self.app.view == super::app::View::Layouts && self.app.keymap_changed(keymap)
    }

    fn layout_group(&mut self, group: u32) -> bool {
        self.app.view == super::app::View::Layouts && self.app.group_changed(group)
    }

    fn keyboard_removed(&mut self) -> bool {
        self.app.keyboard_left()
    }

    /// Find a character lets its data go as soon as the page is left, rather
    /// than holding it while another page is looked at.
    fn shown(&mut self, shown: bool) {
        self.app
            .shortcuts
            .shown(shown, seeddesk_ui::clock::behaviour());
        if !shown {
            // Another of the Keyboard page's tabs was chosen: a press held on
            // the catalogue ends where it is, as leaving the window ends it.
            self.app.cancel_catalogue_press();
            self.app.close_character_view();
        }
    }

    fn closing(&mut self) {
        self.app.close_character_view();
    }

    fn show(&mut self, ask: &Show) -> bool {
        match self.app.view {
            super::app::View::DesktopShortcuts if ask.section == SECTION_DESKTOP_SHORTCUTS => {
                self.app.super_escape.refresh();
                self.app.shortcuts.refresh(false);
                return true;
            }
            super::app::View::AppShortcuts if ask.section == SECTION_SHORTCUTS => {}
            _ => return false,
        }
        match ask.device.as_deref() {
            Some(application) => self.app.shortcuts.show_application(application),
            None => {
                self.app.shortcuts.refresh(false);
                self.app.shortcuts.open = true;
            }
        }
        true
    }

    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
        // The divider between the columns reads the pointer first, so the
        // search box never takes a press meant for it; it is not there while
        // the shortcuts are shown instead of the two columns.
        let divider_changed = if self.app.shortcuts.open {
            self.app.in_use_split.leave()
        } else {
            let layout = layout::compute(&self.app);
            let pointed = self
                .app
                .in_use_split
                .pointer_at(&layout.split, (x, y), kind);
            if pointed.taken {
                let mut changed = pointed.redraw;
                if matches!(kind, PointerEventKind::Press { .. }) {
                    // Nothing either side is under the pointer while it
                    // holds the divider.
                    changed |= self.app.pointer_left();
                }
                return changed;
            }
            pointed.redraw
        };
        let text_handled = match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                input.motion(&mut self.app, x)
            }
            PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
                input.clipboard.serial(*serial);
                input.press(&mut self.app, x, y, modifiers.shift)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                input.release(&mut self.app)
            }
            _ => false,
        };
        if text_handled {
            return true;
        }
        let changed = match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y) | self.app.press(x, y)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                let released = self.app.release(x, y);
                self.copy_character(input) | released
            }
            PointerEventKind::Axis { vertical, .. } => {
                let rows =
                    Wheel::of(vertical).distance(theme::WHEEL_ROWS, f64::from(theme::row_height()));
                rows != 0 && self.app.scroll_at(x, y, rows)
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        };
        changed || divider_changed
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.hovered_button_state()
    }

    fn cursor(&mut self) -> CursorShape {
        self.app
            .in_use_split
            .cursor()
            .filter(|_| !self.app.shortcuts.open)
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }

    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        if self.app.shortcuts.open {
            Vec::new()
        } else {
            vec![&mut self.app.in_use_split]
        }
    }

    fn remember_dividers(&mut self, memory: &Memory) {
        self.app.in_use_split = self.app.in_use_split.clone().remembered_in(memory);
    }

    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::payload(&self.app, x, y)?).ok()
    }

    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::inventory(&self.app, max_nodes)).ok()
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
