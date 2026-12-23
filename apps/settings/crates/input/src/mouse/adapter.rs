//! Adapts Wayland pointer events into App calls and renders physical button, wheel, and motion
//! feedback, throttling motion redraws via compositor frame callbacks.

use std::any::Any;
use std::time::Instant;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_storage::owned_work::RunWorkers;
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::keys;
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_widgets::split_pane::{self, Memory, SplitPane};
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};

use super::app::App;
use super::layout;
use super::theme;
use crate::page::Page;

const WHEEL_ROWS: usize = 1;

pub struct MousePage {
    app: App,
    workers: RunWorkers,
    buttons: Option<super::buttons::Monitor>,
}

impl MousePage {
    #[cfg(any(test, feature = "test-support"))]
    pub fn controlled(app: App, monitor: super::buttons::Monitor) -> Self {
        Self {
            app,
            workers: Default::default(),
            buttons: Some(monitor),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_app(&mut self) -> &mut App {
        &mut self.app
    }

    pub fn new(text: Text, workers: RunWorkers) -> Self {
        Self {
            app: App::new(text),
            workers,
            buttons: None,
        }
    }
}

const fn lamp_of(button: u32) -> Option<usize> {
    match button {
        BTN_LEFT => Some(0),
        BTN_MIDDLE => Some(1),
        BTN_RIGHT => Some(2),
        _ => None,
    }
}

impl Page for MousePage {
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
        let mut changed = self.app.poll();
        if let Some(buttons) = self
            .buttons
            .as_mut()
            .and_then(super::buttons::Monitor::poll)
        {
            // Ordinary events provide immediate feedback. Passive readings
            // also cover desktop-owned holds and releases outside this page.
            for (index, held) in buttons.into_iter().enumerate() {
                changed |= self.app.physical_button(index, held);
            }
        }
        changed
    }

    fn shown(&mut self, shown: bool) {
        if shown && self.buttons.is_none() {
            self.buttons = super::buttons::Monitor::start(&self.workers);
        } else if !shown {
            self.buttons = None;
            self.app.practice.buttons = [false; 3];
        }
    }

    fn closing(&mut self) {
        self.shown(false);
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        super::paint::frame(canvas, &self.app);
    }

    fn key(&mut self, _: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        // While the divider beside the rail has the keys, the ones it moves
        // by are its own; any other gives them back and is read as ever.
        let mut gave_back = false;
        if self.app.rail_split.has_keys() {
            let layout = layout::compute(&self.app);
            let key = keys::Key::from_keysym(event.keysym.raw()).unwrap_or(keys::Key::Character);
            if split_pane::key_in_window(
                &mut [(&mut self.app.rail_split, &layout.split)],
                key,
                modifiers.ctrl,
            ) {
                return true;
            }
            gave_back = true;
        }
        let press = keys::KeyPress::read_as_command(
            event.keysym.raw(),
            event.utf8.as_deref(),
            keys::modifiers(modifiers),
        );
        if let Some(entry) = self
            .app
            .command_table()
            .matching(&press, event.keysym.raw())
        {
            return self.app.run_table_command(entry.action);
        }
        gave_back
    }

    fn reveal(&mut self, setting: &str) -> bool {
        self.app.reveal(setting)
    }

    fn keyboard_focus(&mut self, _: &mut Input, focused: bool) -> bool {
        !focused && self.app.rail_split.give_keys_back()
    }

    fn pointer(
        &mut self,
        _: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        _: Modifiers,
    ) -> bool {
        // The divider beside the rail reads the pointer first. The lamps
        // still light for whatever button went down on it: which button is
        // held is a fact about the device wherever the pointer is.
        let lamp_changed = match kind {
            PointerEventKind::Press { button, .. } => {
                lamp_of(*button).is_some_and(|lamp| self.app.physical_button(lamp, true))
            }
            PointerEventKind::Release { button, .. } => {
                lamp_of(*button).is_some_and(|lamp| self.app.physical_button(lamp, false))
            }
            _ => false,
        };
        let layout = layout::compute(&self.app);
        let pointed = self.app.rail_split.pointer_at(&layout.split, (x, y), kind);
        if pointed.taken {
            // Nothing either side is under the pointer while it holds the divider.
            let left = matches!(kind, PointerEventKind::Press { button, .. } if *button == BTN_LEFT)
                && self.app.pointer_left();
            return pointed.redraw || lamp_changed || left;
        }
        let changed = match kind {
            // No time comes with entering, and none is wanted: a fresh visit
            // starts a fresh trail.
            PointerEventKind::Enter { .. } => self.app.pointer_entered(x, y),
            PointerEventKind::Motion { time } => {
                self.app.motion_damage(x, y, *time) != Damage::Nothing
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, time, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y, *time) | self.app.press(x, y)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.release(x, y)
            }
            PointerEventKind::Axis { vertical, .. } => {
                // A touchpad measures in pixels, and a row is however tall
                // this page draws a device.
                let row = f64::from(theme::device_height() + theme::device_gap());
                let rows = Wheel::of(vertical).distance(WHEEL_ROWS, row);
                rows != 0 && self.app.wheel(rows)
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        };
        changed || lamp_changed || pointed.redraw
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.hovered_button_state()
    }

    fn cursor(&mut self) -> CursorShape {
        self.app
            .rail_split
            .cursor()
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }

    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        vec![&mut self.app.rail_split]
    }

    fn remember_dividers(&mut self, memory: &Memory) {
        self.app.rail_split = self.app.rail_split.clone().remembered_in(memory);
    }

    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::payload(&self.app, x, y)?).ok()
    }

    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::inventory(&self.app, max_nodes)).ok()
    }

    fn wants_frames(&self) -> bool {
        // Motion over the page is redrawn once a frame rather than once an
        // event, which on a fast mouse is many times a frame.
        true
    }

    fn frame_done(&mut self, _: u32) -> bool {
        false
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::super::app::Key;
    use super::{keys, lamp_of, App, Text, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
    use seeddesk_ui::TextFieldModifiers;
    use smithay_client_toolkit::seat::keyboard::Keysym;

    fn key(keysym: Keysym, typed: Option<&str>, modifiers: TextFieldModifiers) -> Option<Key> {
        let app = App::new(Text::new().expect("the compiled-in font"));
        let press = keys::KeyPress::read_as_command(keysym.raw(), typed, modifiers);
        let table = app.command_table();
        Some(match table.matching(&press, keysym.raw())?.action {
            0 => Key::Refresh,
            1 => Key::Filter,
            3 => Key::Slower,
            4 => Key::Faster,
            10_000 => Key::PreviousDevice,
            10_001 => Key::NextDevice,
            10_002 => Key::Dismiss,
            10_003 => Key::SettingsUp,
            10_004 => Key::SettingsDown,
            _ => return None,
        })
    }

    #[test]
    fn the_arrows_walk_the_devices_and_change_the_speed() {
        let none = TextFieldModifiers::default();
        assert_eq!(key(Keysym::Up, None, none), Some(Key::PreviousDevice));
        assert_eq!(key(Keysym::Down, None, none), Some(Key::NextDevice));
        assert_eq!(key(Keysym::Left, None, none), Some(Key::Slower));
        assert_eq!(key(Keysym::plus, Some("+"), none), Some(Key::Faster));
        assert_eq!(key(Keysym::equal, Some("="), none), Some(Key::Faster));
        assert_eq!(key(Keysym::minus, Some("-"), none), Some(Key::Slower));
        assert_eq!(key(Keysym::F6, None, none), Some(Key::Filter));
        assert_eq!(key(Keysym::Escape, None, none), Some(Key::Dismiss));
        assert_eq!(key(Keysym::a, Some("a"), none), None);
        let control = TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        };
        assert_eq!(key(Keysym::r, Some("\u{12}"), control), Some(Key::Refresh));
        assert_eq!(key(Keysym::R, None, control), Some(Key::Refresh));
        assert_eq!(key(Keysym::r, Some("r"), none), None, "R alone is a letter");
    }

    #[test]
    fn the_keypad_walks_the_devices_and_changes_the_speed_too() {
        let none = TextFieldModifiers::default();
        assert_eq!(key(Keysym::KP_Up, None, none), Some(Key::PreviousDevice));
        assert_eq!(key(Keysym::KP_Down, None, none), Some(Key::NextDevice));
        assert_eq!(key(Keysym::KP_Left, None, none), Some(Key::Slower));
        assert_eq!(key(Keysym::KP_Right, None, none), Some(Key::Faster));
        assert_eq!(key(Keysym::KP_Add, Some("+"), none), Some(Key::Faster));
        assert_eq!(key(Keysym::KP_Subtract, Some("-"), none), Some(Key::Slower));
        assert_eq!(key(Keysym::KP_Page_Up, None, none), Some(Key::SettingsUp));
        assert_eq!(
            key(Keysym::KP_Page_Down, None, none),
            Some(Key::SettingsDown)
        );
    }

    #[test]
    fn each_of_the_three_buttons_lights_its_own_lamp() {
        assert_eq!(lamp_of(BTN_LEFT), Some(0));
        assert_eq!(lamp_of(BTN_MIDDLE), Some(1));
        assert_eq!(lamp_of(BTN_RIGHT), Some(2));
        assert_eq!(lamp_of(0x113), None);
    }
}
