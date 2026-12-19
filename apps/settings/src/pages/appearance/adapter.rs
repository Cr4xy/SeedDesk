//! The appearance page as one page of the window: the translation its own
//! window used to make from Wayland's events into calls on [`App`].

use std::any::Any;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use super::app::{App, Key};
use super::theme;
use crate::page::Page;
use seeddesk_app_widgets::keys;
use seeddesk_control_ui::key_of;

pub struct AppearancePage {
    app: App,
}

impl AppearancePage {
    pub(crate) fn take_theme_review(&mut self) -> Option<String> {
        self.app.review_theme.take()
    }
    #[cfg(test)]
    pub(crate) fn from_app(app: App) -> Self {
        Self { app }
    }
    #[cfg(test)]
    pub(crate) fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }
    /// Creates the page; when launched via File Explorer's 'Set as desktop background' (`picture:
    /// Some`), imports and applies that image.
    pub fn new(text: Text, monospace: Text, picture: Option<String>) -> Self {
        Self {
            app: App::new(text, monospace, picture),
        }
    }
}

impl Page for AppearancePage {
    /// Returns focus geometry for the focused control; controls scrolled outside the visible rows
    /// report offscreen.
    fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        let focus = self.app.focus?;
        let window = seeddesk_app_drawing::geom::Rect::new(0, 0, self.app.width, self.app.height);
        let shown = super::layout::compute(&self.app)
            .controls
            .iter()
            .find(|control| control.action == focus)
            .map(|control| control.area.intersect(window));
        Some(crate::page::focus_at(format!("{focus:?}"), shown))
    }
    fn closing(&mut self) {
        self.app.closing();
    }

    fn preclose(&self) -> crate::page::Preclose<'_> {
        self.app.preclose()
    }
    fn save_before_close(&mut self) {
        self.app.save_preferences();
    }
    fn discard_before_close(&mut self) {
        self.app.discard_preferences();
    }

    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        self.app.run_table_command(action)
    }

    fn appearance_changed(&mut self) {
        self.app
            .notice
            .refresh_language()
            .expect("validated Settings status message");
    }

    fn resized(&mut self, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn set_scale(&mut self, scale: i32) {
        self.app.text.set_scale(scale);
        self.app.mono_text.set_scale(scale);
    }

    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool {
        let mut changed = self.app.poll();
        if let Some(input) = input {
            changed |= input.poll(&mut self.app, now);
        }
        changed
    }

    fn wait(&self) -> Option<Duration> {
        self.app.wait()
    }

    fn recording_waits(&self) -> bool {
        self.app.recording_waits()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        super::paint::frame(canvas, &mut self.app);
    }

    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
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
            return false;
        }
        self.app.key(key, field_modifiers, typed.as_deref())
    }

    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        input.focus(&mut self.app, focused);
        true
    }

    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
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
        match kind {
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
                let wheel = Wheel::of(vertical);
                let rows = wheel.distance(theme::WHEEL_ROWS, f64::from(theme::row_height()));
                // Over the text size field the wheel steps it a notch at a
                // time; anywhere else the rows scroll the page.
                let notches = if wheel.notches != 0 {
                    wheel.notches
                } else {
                    i32::try_from(rows.signum()).unwrap_or(0)
                };
                rows != 0 && self.app.wheel_at(x, y, notches, rows)
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.hovered_button_state()
    }

    fn cursor(&mut self) -> CursorShape {
        CursorShape::for_button(self.app.hovered_button_state())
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
