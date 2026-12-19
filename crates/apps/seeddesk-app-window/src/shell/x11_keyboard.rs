//! Server keymaps and locale compose sequences for the X11 seat.

use std::{error::Error, ffi::c_void, sync::Arc};

use libloading::Library;
use seeddesk_app_ui::x11::{
    x11rb::{protocol::xkb, protocol::xkb::ConnectionExt as _},
    XCBConnection,
};
use xkbcommon::xkb::{self as keyboard, compose};

use super::{KeyEvent, Modifiers};

type Setup =
    unsafe extern "C" fn(*mut c_void, u16, u16, u32, *mut u16, *mut u16, *mut u8, *mut u8) -> i32;
type Device = unsafe extern "C" fn(*mut c_void) -> i32;
type Keymap = unsafe extern "C" fn(
    *mut keyboard::ffi::xkb_context,
    *mut c_void,
    i32,
    u32,
) -> *mut keyboard::ffi::xkb_keymap;
type State = unsafe extern "C" fn(
    *mut keyboard::ffi::xkb_keymap,
    *mut c_void,
    i32,
) -> *mut keyboard::ffi::xkb_state;

pub(super) struct Keyboard {
    pub keymap: keyboard::Keymap,
    pub state: keyboard::State,
    compose: Option<compose::State>,
    // Function pointers never outlive their loaded library.
    _library: Option<Library>,
    pressed: [bool; 256],
}

impl Keyboard {
    /// Load the runtime library rather than linking its optional development
    /// symlink. All pointers cross one checked boundary here; apps use safe
    /// keymap/state methods everywhere else.
    #[allow(unsafe_code)]
    pub fn new(connection: &Arc<XCBConnection>) -> Result<Self, Box<dyn Error>> {
        // SAFETY: this is the system's XKB client library. The signatures below
        // are the public xkbcommon-x11 ABI; the connection/context remain live
        // during every call. Null results are rejected before taking ownership.
        let (library, keymap, state) = unsafe {
            let library = Library::new("libxkbcommon-x11.so.0")
                .map_err(|error| format!("X11 keyboard support needs libxkbcommon-x11: {error}"))?;
            let setup: Setup = *library.get(b"xkb_x11_setup_xkb_extension\0")?;
            let device: Device = *library.get(b"xkb_x11_get_core_keyboard_device_id\0")?;
            let map: Keymap = *library.get(b"xkb_x11_keymap_new_from_device\0")?;
            let make_state: State = *library.get(b"xkb_x11_state_new_from_device\0")?;
            let pointer = connection.get_raw_xcb_connection();
            let (mut major, mut minor, mut event, mut error) = (0, 0, 0, 0);
            if setup(
                pointer, 1, 0, 0, &mut major, &mut minor, &mut event, &mut error,
            ) == 0
            {
                return Err("the X11 server does not offer XKB keyboard support".into());
            }
            let device = device(pointer);
            if device < 0 {
                return Err("the X11 server has no core keyboard".into());
            }
            let context = keyboard::Context::new(keyboard::CONTEXT_NO_FLAGS);
            let map_pointer = map(
                context.get_raw_ptr(),
                pointer,
                device,
                keyboard::KEYMAP_COMPILE_NO_FLAGS,
            );
            if map_pointer.is_null() {
                return Err("cannot read the X11 server's keyboard map".into());
            }
            let keymap = keyboard::Keymap::from_raw_ptr(map_pointer);
            let state_pointer = make_state(keymap.get_raw_ptr(), pointer, device);
            if state_pointer.is_null() {
                return Err("cannot read the X11 keyboard state".into());
            }
            let state = keyboard::State::from_raw_ptr(state_pointer);
            (library, keymap, state)
        };
        connection.xkb_use_extension(1, 0)?.reply()?;
        let events = xkb::EventType::NEW_KEYBOARD_NOTIFY
            | xkb::EventType::MAP_NOTIFY
            | xkb::EventType::STATE_NOTIFY;
        connection
            .xkb_select_events(
                xkb::ID::USE_CORE_KBD.into(),
                0u16.into(),
                events,
                xkb::MapPart::from(0xffu16),
                xkb::MapPart::from(0xffu16),
                &xkb::SelectEventsAux::default(),
            )?
            .check()?;
        let repeat = connection
            .xkb_per_client_flags(
                xkb::ID::USE_CORE_KBD.into(),
                xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                0u32.into(),
                0u32.into(),
                0u32.into(),
            )?
            .reply()?;
        if !repeat
            .value
            .contains(xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT)
        {
            return Err("the X11 server lacks detectable keyboard repeat".into());
        }
        let context = keyboard::Context::new(keyboard::CONTEXT_NO_FLAGS);
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| "C.UTF-8".into());
        let compose = compose::Table::new_from_locale(&context, &locale, compose::COMPILE_NO_FLAGS)
            .ok()
            .map(|table| compose::State::new(&table, compose::STATE_NO_FLAGS));
        Ok(Self {
            keymap,
            state,
            compose,
            _library: Some(library),
            pressed: [false; 256],
        })
    }

    pub fn focus_lost(&mut self) {
        self.pressed.fill(false);
        if let Some(compose) = &mut self.compose {
            compose.reset();
        }
    }

    pub fn modifiers(&self) -> (Modifiers, u32) {
        let active = |name| {
            self.state
                .mod_name_is_active(name, keyboard::STATE_MODS_EFFECTIVE)
        };
        (
            Modifiers {
                ctrl: active(keyboard::MOD_NAME_CTRL),
                alt: active(keyboard::MOD_NAME_ALT),
                shift: active(keyboard::MOD_NAME_SHIFT),
                logo: active(keyboard::MOD_NAME_LOGO),
                caps_lock: active(keyboard::MOD_NAME_CAPS),
                num_lock: active(keyboard::MOD_NAME_NUM),
            },
            self.state
                .serialize_layout(keyboard::STATE_LAYOUT_EFFECTIVE),
        )
    }

    pub fn key(&mut self, code: u8, time: u32, mask: u16, down: bool) -> (KeyEvent, bool) {
        self.state.update_mask(
            u32::from(mask & 0xff),
            0,
            0,
            0,
            0,
            u32::from(mask >> 13 & 3),
        );
        let keycode = keyboard::Keycode::new(u32::from(code));
        let keysym = self.state.key_get_one_sym(keycode);
        let repeated = down && self.pressed[usize::from(code)];
        self.pressed[usize::from(code)] = down;
        let utf8 = if down {
            let text = self.state.key_get_utf8(keycode);
            if let Some(compose) = &mut self.compose {
                compose.feed(keysym);
                match compose.status() {
                    compose::Status::Composed => {
                        let text = compose.utf8();
                        compose.reset();
                        text
                    }
                    compose::Status::Composing => None,
                    compose::Status::Cancelled => {
                        compose.reset();
                        None
                    }
                    compose::Status::Nothing => Some(text),
                }
            } else {
                Some(text)
            }
        } else {
            None
        }
        .filter(|text| !text.is_empty());
        // Don't call update_key here; X11 owns seat state and StateNotify updates it (local updates
        // double-toggle locks).
        (
            KeyEvent {
                time,
                raw_code: u32::from(code).saturating_sub(8),
                keysym,
                utf8,
            },
            repeated,
        )
    }
}

#[cfg(test)]
#[path = "x11_keyboard_tests.rs"]
mod tests;
