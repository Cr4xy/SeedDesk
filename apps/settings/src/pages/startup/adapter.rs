//! The Startup Applications page as one page of the window: the translation
//! its own window used to make from Wayland's events into calls on [`App`].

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
use crate::page::Page;
use seeddesk_app_widgets::keys;
use seeddesk_control_ui::key_of;

pub struct StartupPage {
    app: App,
}

impl StartupPage {
    pub fn new(text: Text) -> Self {
        Self {
            app: App::new(text),
        }
    }
}

#[cfg(test)]
impl StartupPage {
    pub(crate) fn fixture() -> Self {
        Self {
            app: App::fixture(),
        }
    }
}

impl Page for StartupPage {
    fn shown(&mut self, shown: bool) {
        self.app.shown(shown);
    }

    fn closing(&mut self) {
        self.app.cancel_pending();
    }

    /// Startup choices and the row order still being saved are waited for;
    /// ones that could not be saved are asked about. Both are owned
    /// separately, and neither waits behind the other.
    fn preclose(&self) -> crate::page::Preclose<'_> {
        self.app.preclose()
    }

    fn save_before_close(&mut self) {
        self.app.save_before_close();
    }

    fn discard_before_close(&mut self) {
        self.app.discard_before_close();
    }

    fn reveal_unsaved(&mut self, _: &mut Input) -> bool {
        self.app.reveal_unsaved()
    }

    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        self.app.run_table_command(action)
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

    fn poll(&mut self, _: Option<&mut Input>, _: Instant) -> bool {
        self.app.poll()
    }

    fn wait(&self) -> Option<Duration> {
        self.app
            .next_deadline()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        super::paint::frame(canvas, &self.app);
    }

    fn key(&mut self, _: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        // While the divider beside the list has the keys, the ones it moves
        // by are its own; any other gives them back and is read as ever.
        let mut gave_back = false;
        if self.app.list_split.has_keys() {
            let split = layout::split(&self.app);
            let key = keys::Key::from_keysym(event.keysym.raw()).unwrap_or(keys::Key::Character);
            if split_pane::key_in_window(
                &mut [(&mut self.app.list_split, &split)],
                key,
                modifiers.ctrl,
            ) {
                return true;
            }
            gave_back = true;
        }
        let field_modifiers = keys::modifiers(modifiers);
        let typed = keys::typed_text(event.keysym.raw(), event.utf8.as_deref(), field_modifiers);
        let key = key_of(event.keysym, modifiers).unwrap_or(Key::Character);
        if key == Key::Character && typed.is_none() {
            return gave_back;
        }
        self.app.key(key, field_modifiers, typed.as_deref()) || gave_back
    }

    fn keyboard_focus(&mut self, _: &mut Input, focused: bool) -> bool {
        if focused {
            false
        } else {
            self.app.list_split.give_keys_back();
            self.app.keyboard_left()
        }
    }

    fn pointer(
        &mut self,
        _: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        _: Modifiers,
    ) -> bool {
        let split = layout::split(&self.app);
        let pointed = self.app.list_split.pointer_at(&split, (x, y), kind);
        if pointed.taken {
            let mut changed = pointed.redraw;
            if matches!(kind, PointerEventKind::Press { .. }) {
                // Nothing either side is under the pointer while it holds
                // the divider.
                changed |= self.app.pointer_left();
            }
            return changed;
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
                self.app.release(x, y)
            }
            PointerEventKind::Axis { vertical, .. } => {
                self.app.scroll_at(x, y, Wheel::of(vertical))
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        };
        changed || pointed.redraw
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.hovered_button_state()
    }

    fn cursor(&mut self) -> CursorShape {
        self.app
            .list_split
            .cursor()
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }

    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        vec![&mut self.app.list_split]
    }

    fn remember_dividers(&mut self, memory: &Memory) {
        self.app.list_split = self.app.list_split.clone().remembered_in(memory);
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

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
