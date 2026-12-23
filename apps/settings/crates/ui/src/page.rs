//! Window-to-page contract: events and drawing use page-local coordinates (origin at top-left,
//! canvas sized to the page box).
//! The shared text-field `Input` belongs to the window (shared with window search) and is lent only
//! while this page holds keyboard focus.

use std::any::Any;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::split_pane::{Memory, SplitPane};
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::PointerEventKind;

use crate::activation::Show;

pub trait Page: Any {
    fn observe_pointer_assistance(&mut self, _enabled: bool) {}
    fn pointer_target(
        &self,
        _x: f64,
        _y: f64,
    ) -> Option<seeddesk_ui::accessibility::pointer::PointerTarget> {
        None
    }
    fn assist_pointer(
        &mut self,
        _target: &seeddesk_ui::accessibility::pointer::PointerTarget,
        _operation: seeddesk_ui::accessibility::pointer::PointerOperation,
        _position: (f64, f64),
    ) -> bool {
        false
    }
    /// Focused control bounds in page-local coordinates for the magnifier, from the page's own
    /// focus record (never an inventory lookup), or `None` if unrecorded.
    fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        None
    }

    /// Called once per close attempt to stop admission or cancel safely; teardown stays in closing.
    fn prepare_close(&mut self) {}

    /// Withdraw a close attempt. Already requested stops may still finish;
    /// withdrawing never restores old service consent or restarts work.
    fn cancel_close(&mut self) {}

    /// Whether navigation can leave this retained page without a decision.
    fn can_leave(&self) -> bool {
        true
    }
    /// A successful leave invalidates read-only work, never an admitted save.
    fn leaving(&mut self) {}
    fn leave_wait_message(&self) -> Option<seeddesk_app_services::regional::OwnedMessage> {
        None
    }
    /// A container requested a guarded internal navigation (for example a tab).
    fn take_leave_request(&mut self) -> bool {
        false
    }
    fn resume_leave(&mut self, _input: &mut Input) -> bool {
        false
    }
    fn cancel_leave(&mut self) {}

    /// Unsaved work held by this already-open page, including hidden drafts.
    fn preclose(&self) -> Preclose<'_> {
        Preclose::Clean
    }

    /// Save via the normal pipeline; wait on in-flight saves instead of resending.
    fn save_before_close(&mut self) {}

    fn discard_before_close(&mut self) {}

    /// Bring an unsaved part of this page into view after its close save ends.
    fn reveal_unsaved(&mut self, _input: &mut Input) -> bool {
        false
    }

    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        Default::default()
    }
    fn command(&mut self, _input: &mut Input, _action: u32) -> bool {
        false
    }

    /// The box the page has been given changed size. Logical pixels.
    fn resized(&mut self, width: i32, height: i32);

    /// The output the window is on makes a different number of buffer pixels
    /// out of one logical pixel.
    fn set_scale(&mut self, scale: i32);

    /// The person's text size or typeface changed, so every measured row and
    /// control has to be measured again.
    fn appearance_changed(&mut self) {}

    /// Collect whatever arrived since the last turn of the loop. `input` is
    /// lent only while the keyboard is this page's. Answers whether anything
    /// visible changed.
    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool;

    /// How long the loop may sleep before this page next has something to do
    /// on its own, such as a blinking caret or a spinning mark.
    fn wait(&self) -> Option<Duration> {
        None
    }

    /// True while background work affecting paint is active; exclude waits for user input.
    fn recording_waits(&self) -> bool {
        false
    }

    fn paint(&mut self, canvas: &mut Canvas);

    /// Consume a key before the window's command table runs. A transient
    /// question can suppress held-key repeats without changing ordinary page
    /// shortcuts. Called only while this page has the keyboard.
    fn key_before_commands(
        &mut self,
        _input: &mut Input,
        _key: &seeddesk_app_window::shell::Key<'_>,
    ) -> bool {
        false
    }

    /// One key, while the keyboard is this page's. Answers whether anything
    /// visible changed.
    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool;

    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool;

    /// The session's keymap, as the compositor sent it. Only the keyboard page
    /// cares which layouts it holds.
    fn keymap(&mut self, _keymap: &str) -> bool {
        false
    }

    fn layout_group(&mut self, _group: u32) -> bool {
        false
    }

    /// Pointer event in page-local coordinates; an active press stays captured here until release
    /// even over the sidebar, while moving to the sidebar sends `Leave`.
    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        position: (f64, f64),
        modifiers: Modifiers,
    ) -> bool;

    /// The shared button state of whatever control the pointer is over, so the
    /// window's cursor can become the pointing hand.
    fn hovered_button_state(&mut self) -> Option<ButtonState>;

    /// The pointer's shape over the page. By default the standard one for
    /// whatever control is under it ([`Page::hovered_button_state`]); a page
    /// with a divider of its own asks for the resize arrows over that.
    fn cursor(&mut self) -> CursorShape {
        CursorShape::for_button(self.hovered_button_state())
    }

    /// The page's own dividers a person can reach now, in the order F8 hands
    /// them the keyboard after the window's own divider: none for a page that
    /// has none, or while a question stands in front of them.
    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        Vec::new()
    }

    /// Stand the page's dividers where `memory` says the person left them,
    /// and write them down there whenever they are moved again. The window
    /// hands its memory to every page as it opens it.
    fn remember_dividers(&mut self, _memory: &Memory) {}

    /// Answer one **Point at...** query, in this page's coordinates, as the
    /// JSON the page's own inspection produces.
    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value>;

    /// This page's bounded control inventory, as JSON, or nothing when it has
    /// no layout to describe yet.
    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value>;

    /// Whether the page wants a frame callback after its next frame, because
    /// it is animating something the pointer is doing.
    fn wants_frames(&self) -> bool {
        false
    }

    fn frame_done(&mut self, _time: u32) -> bool {
        false
    }

    /// Show the part of the page one search result names, by the setting's
    /// name in the catalog. A page with nothing more specific to show than
    /// itself ignores it.
    fn reveal(&mut self, _setting: &str) -> bool {
        false
    }

    /// Navigate within this already-shown page to the requested section and device/program; pages
    /// without finer targets ignore the rest.
    fn show(&mut self, _ask: &Show) -> bool {
        false
    }

    /// The seat no longer has a keyboard at all, so nothing is typing on any
    /// layout. Only the keyboard page says what is typing now.
    fn keyboard_removed(&mut self) -> bool {
        false
    }

    /// Notifies visibility changes; may be called repeatedly with the same state.
    fn shown(&mut self, _shown: bool) {}

    /// The window is closing. A page with work in flight stops it here.
    fn closing(&mut self) {}

    /// The page as [`Any`], so a callback the page put on the window's event
    /// loop can find it again.
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preclose<'a> {
    Clean,
    Unsaved(&'a str),
    Saving(&'a str),
}

pub struct Tab {
    pub title: &'static str,
    /// The name the desktop asks for this tab by. The first tab's is its
    /// page's own, so an ask for the page shows the page as it opens.
    pub section: &'static str,
    /// The settings on this tab, which a search result names to show it.
    pub settings: &'static [&'static str],
    /// Other words for what is on this tab, which a search finds it by but never shows.
    pub synonyms: &'static [&'static str],
}

#[derive(Clone, Copy)]
pub struct TabbedEntry {
    pub title: &'static str,
    pub tabs: &'static [Tab],
}
impl TabbedEntry {
    pub fn display_title(&self) -> &'static str {
        crate::localization::text(self.title)
    }
}

/// Minimum usable content size, independent of the application sidebar.
pub const PAGE_MINIMUM: (i32, i32) = (850, 622);

/// Builds `Page::focus_geometry` for the focused `target`; `shown` is in page-local coordinates
/// clipped to the visible area (`None` means scrolled out of sight / offscreen).
pub fn focus_at(
    target: impl Into<String>,
    shown: Option<seeddesk_app_drawing::geom::Rect>,
) -> seeddesk_ui::accessibility::geometry::FocusGeometry {
    use seeddesk_ui::accessibility::geometry::FocusGeometry;
    match shown.filter(|area| !area.is_empty()) {
        Some(area) => FocusGeometry::visible(
            target,
            seeddesk_ui::composition::CursorRectangle {
                x: area.x,
                y: area.y,
                width: area.width,
                height: area.height,
            },
        ),
        None => FocusGeometry::offscreen(target),
    }
}
