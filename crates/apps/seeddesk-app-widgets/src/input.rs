//! Native input values shared by controls and the window host.
use crate::keys::{self, KeyPress};
pub use seeddesk_app_ui::window::{Pinch, PointerEvent, WindowId};
pub use seeddesk_app_ui::CursorShape;
use seeddesk_ui::TextFieldModifiers;
pub use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
pub struct Key<'a> {
    pub event: &'a KeyEvent,
    /// The map-derived command symbol; the original event and its literal
    /// text remain in the active layout. Synthetic events without a keymap
    /// leave this absent.
    pub command: Option<u32>,
    pub modifiers: TextFieldModifiers,
    pub seat: Modifiers,
    pub repeat: bool,
}

impl Key<'_> {
    #[must_use]
    pub fn keysym(&self) -> u32 {
        self.event.keysym.raw()
    }

    /// The symbol to match a command or encode a terminal Control chord.
    /// Ordinary typing still reads the active layout through [`Self::utf8`].
    #[must_use]
    pub fn command_keysym(&self) -> u32 {
        self.command.unwrap_or_else(|| self.keysym())
    }

    #[must_use]
    pub fn utf8(&self) -> Option<&str> {
        self.event.utf8.as_deref()
    }

    #[must_use]
    pub fn pressed(&self) -> Option<(keys::Key, Option<String>)> {
        keys::pressed(self.command_keysym(), self.utf8(), self.modifiers)
    }

    #[must_use]
    pub fn press(&self) -> KeyPress {
        KeyPress::read(self.command_keysym(), self.utf8(), self.modifiers)
    }

    /// [`Key::press`] for a window whose commands are keys rather than
    /// typing — a timeline, a slider: Space, Plus and Minus are named keys
    /// too ([`KeyPress::read_as_command`]).
    #[must_use]
    pub fn press_as_command(&self) -> KeyPress {
        KeyPress::read_as_command(self.command_keysym(), self.utf8(), self.modifiers)
    }

    #[must_use]
    pub fn typed(&self) -> Option<String> {
        keys::typed_text(self.command_keysym(), self.utf8(), self.modifiers)
    }

    /// True on initial press, or on repeat only for keys with Key::repeats_while_held (Enter and
    /// Escape fire once even while held).
    #[must_use]
    pub fn acts(&self) -> bool {
        !self.repeat
            || keys::Key::from_keysym(self.keysym()).is_none_or(keys::Key::repeats_while_held)
    }
}

pub use smithay_client_toolkit::seat::pointer::{
    AxisScroll, PointerEventKind, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
