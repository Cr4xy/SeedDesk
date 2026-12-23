//! Owns the shared Wayland/headless window loop: waits (capped by fields, app `wait`, key repeat,
//! and appearance bound), delivers events, advances clipboard, calls `poll`, closes windows, then
//! draws; GPU windows use `Window::presented`/`Application::present`.
//! `Desk::now` drives timing and stands still until stepped in `TestWindow`, where Wayland handles
//! (`connection`, `queue`, `surface`), launch tokens, and pointer holds are absent.

mod accessibility;
mod app_calls;
mod carry;
#[cfg(test)]
mod close_tests;
mod draw;
mod due;
mod fence;
#[cfg(test)]
mod fence_tests;
#[cfg(feature = "footage")]
mod footage;
mod gestures;
#[cfg(test)]
mod input_tests;
mod key_repeat;
pub mod launch;
pub mod launches;
mod mouse;
mod pointer_assist;
mod presses;
pub mod startup_state;
mod tablet;
mod tablet_holds;
mod target_geometry;
#[cfg(any(test, feature = "test-support"))]
pub mod test;
mod text_input;
mod text_selection;
mod touch;
mod wayland;
mod x11;
mod x11_carry;
mod x11_idle;
mod x11_input;
mod x11_keyboard;

use std::error::Error;
use std::time::{Duration, Instant, SystemTime};

pub use calloop;
pub use carry::{Drag, DragEnd, DropTaking, DropWish};
pub use draw::{Frame, Target};
pub use gestures::Pinch;
pub use launch::{diagnostic_line, finish, Arguments, Declined, Launch, Startup};
pub use launches::Launches;
pub use presses::{PressId, PressUnasked, PressesAre};
pub use seeddesk_app_ui::native::{WindowLease, WindowTarget};
pub use seeddesk_app_ui::stall::{FrameStage, FrameTrigger};
pub use seeddesk_app_ui::CursorShape;
pub use smithay_client_toolkit::reexports::client::protocol::wl_data_device_manager::DndAction;
pub use smithay_client_toolkit::reexports::client::protocol::wl_pointer::AxisSource;
pub use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
pub use smithay_client_toolkit::seat::pointer::{
    AxisScroll, PointerEventKind, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
pub use tablet::{
    TabletAxes, TabletCapabilities, TabletToolEvent, TabletToolEventKind, TabletToolId,
    TabletToolSample, TabletToolType,
};
pub use touch::Touch;

use calloop::{EventLoop, LoopHandle};
use calloop_wayland_source::WaylandSource;
use seeddesk_app_ui::clipboard::{Clipboard, PasteFailure, Received};
use seeddesk_app_ui::text_input::TextInput;
use seeddesk_ui::composition::{Context as TextContext,Transaction as TextTransaction};
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_ui::stall::{FrameMonitor, SeedDeskComponent};
use seeddesk_app_ui::widget_inspector_protocol::seeddesk_widget_inspector_manager_v1::SeeddeskWidgetInspectorManagerV1 as WidgetInspectorManager;
use seeddesk_app_ui::widget_inspector_protocol::seeddesk_widget_inspector_v1::SeeddeskWidgetInspectorV1 as WidgetInspector;
use seeddesk_app_ui::hosted_content_protocol::seeddesk_hosted_content_manager_v1::SeeddeskHostedContentManagerV1 as HostedContentManager;
use seeddesk_app_ui::host_card_protocol::seeddesk_host_card_manager_v1::SeeddeskHostCardManagerV1 as HostCardManager;
use seeddesk_app_ui::host_card_protocol::seeddesk_host_card_v1::SeeddeskHostCardV1 as HostCard;
use seeddesk_app_ui::{Activation, ButtonCursor, PendingActivationToken, WheelScroll};
use seeddesk_ui::{appearance, TextFieldModifiers};
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_keyboard::WlKeyboard, wl_seat::WlSeat, wl_surface::WlSurface,
};
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;
use smithay_client_toolkit::reexports::protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
    zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use smithay_client_toolkit::reexports::protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::ZwpLockedPointerV1, zwp_pointer_constraints_v1::Lifetime,
};
use smithay_client_toolkit::reexports::protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_v1::ZwpRelativePointerV1;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::pointer_constraints::PointerConstraintsState;
use smithay_client_toolkit::seat::relative_pointer::RelativePointerState;
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::xdg::window::{
    Window as XdgWindow, WindowDecorations,
};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::{Slot, SlotPool};
use smithay_client_toolkit::shm::Shm;

use crate::field_input::{Host, Input};
use crate::frames::{Damage, Frames};
use crate::keys;

use key_repeat::KeyRepeat;

/// The most buffer pixels a window makes of one logical pixel. Far above any
/// real output, and a stop for a compositor that names an absurd one — every
/// frame costs the square of it.
pub const MAXIMUM_SCALE: i32 = 8;

/// Sizes actually representable by the shared-memory protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameLayout {
    stride: i32,
    bytes: usize,
}
impl FrameLayout {
    fn new((width, height): (i32, i32)) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let stride = i64::from(width).checked_mul(4)?;
        let bytes = stride.checked_mul(i64::from(height))?;
        Some(Self {
            stride: i32::try_from(stride).ok()?,
            bytes: usize::try_from(i32::try_from(bytes).ok()?).ok()?,
        })
    }
}

const REFUSAL_BODY: &str = "There is not enough memory to draw this window at its new size. Nothing in it was lost. Make the window smaller or close other programs, and it is drawn again.";
struct DrawRefusal {
    retry_at: Instant,
    delay: Duration,
    held: usize,
}

/// Unmapped surfaces receive no frame callbacks, so startup retries pace on the loop clock.
struct StartupRetry {
    /// When the next try may start; nothing while one is under way.
    not_before: Option<Instant>,
    /// How many tries have failed, up to the longest delay.
    step: u8,
    last_attempt: Instant,
}

impl StartupRetry {
    const FIRST: Duration = Duration::from_millis(16);
    const LONGEST: Duration = Duration::from_secs(1);
    const STEPS: u8 = 6;

    fn delay(step: u8) -> Duration {
        (Self::FIRST * (1 << step.min(Self::STEPS))).min(Self::LONGEST)
    }
}

pub use seeddesk_app_ui::window::WindowId;

#[derive(Clone, Debug)]
pub struct Window {
    title: String,
    size: (i32, i32),
    minimum: Option<(u32, u32)>,
    maximized: bool,
    presented: bool,
    paced: bool,
    dims: bool,
}

impl Window {
    /// A window drawn on the processor, `width` by `height` logical pixels
    /// until the compositor says otherwise.
    #[must_use]
    pub fn new(title: impl Into<String>, width: i32, height: i32) -> Self {
        Self {
            title: title.into(),
            size: (width.max(1), height.max(1)),
            minimum: None,
            maximized: false,
            presented: false,
            paced: true,
            dims: true,
        }
    }

    /// The smallest this window may be made, in logical pixels.
    #[must_use]
    pub const fn minimum(mut self, width: u32, height: u32) -> Self {
        self.minimum = Some((width, height));
        self
    }

    #[must_use]
    pub const fn maximized(mut self) -> Self {
        self.maximized = true;
        self
    }

    /// A window the app presents itself — through `seeddesk-app-gpu`'s
    /// presenter, or a renderer of its own — rather than one the shell hands
    /// a canvas. See [`Application::present`].
    #[must_use]
    pub const fn presented(mut self) -> Self {
        self.presented = true;
        self
    }

    /// Keep compositor pacing enabled (the default): every frame asks the
    /// compositor to say when it was shown, and the next one waits for that.
    /// [`Desk::set_paced`] turns it on and off while the window is open.
    #[must_use]
    pub const fn paced(mut self) -> Self {
        self.paced = true;
        self
    }

    /// A window whose pixels are content rather than interface — a game's
    /// view — and are not dimmed while an appearance change settles.
    #[must_use]
    pub const fn undimmed(mut self) -> Self {
        self.dims = false;
        self
    }
}

pub use seeddesk_app_widgets::input::Key;

pub use seeddesk_app_ui::window::{PointerEvent, Turn};

pub struct NoFields;

impl Host for NoFields {
    fn text_field(&self) -> Option<crate::field_input::View<'_>> {
        None
    }

    fn text_field_mut(&mut self) -> Option<&mut crate::field::Field> {
        None
    }
}

enum PendingDrop {
    Wayland(carry::PendingDrop),
    X11(x11_carry::PendingDrop),
}
impl PendingDrop {
    fn target(&self) -> (WindowId, DndAction) {
        match self {
            Self::Wayland(receipt) => receipt.target(),
            Self::X11(receipt) => receipt.target(),
        }
    }
    fn finish(self, adopted: bool) {
        match self {
            Self::Wayland(receipt) => receipt.finish(adopted),
            Self::X11(receipt) => receipt.finish(adopted),
        }
    }
}

/// Drop refuses the source; closing the target cancels independently.
#[must_use = "a drop remains unacknowledged until its completion is finished"]
pub struct DropCompletion {
    state: std::rc::Rc<std::cell::RefCell<DropCompletionState>>,
}
struct DropCompletionState {
    receipt: Option<PendingDrop>,
    arrived: bool,
}
impl DropCompletion {
    fn new(receipt: PendingDrop, arrived: bool) -> Self {
        Self {
            state: std::rc::Rc::new(std::cell::RefCell::new(DropCompletionState {
                receipt: Some(receipt),
                arrived,
            })),
        }
    }
    /// Whether the exact offer is still waiting for adoption. Target closure
    /// or a transport cancellation makes a later successful finish a no-op.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.state.borrow().receipt.is_some()
    }
    /// Tell the source the final adoption outcome, exactly once. Success
    /// permits a Move source to remove its original content now.
    pub fn finish(self, adopted: bool) {
        self.complete(adopted);
    }
    fn complete(&self, adopted: bool) {
        let mut state = self.state.borrow_mut();
        if let Some(receipt) = state.receipt.take() {
            receipt.finish(adopted && state.arrived);
        }
    }
}
impl Drop for DropCompletion {
    fn drop(&mut self) {
        self.complete(false);
    }
}
impl std::fmt::Debug for DropCompletion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DropCompletion")
            .field("pending", &self.is_pending())
            .finish()
    }
}

/// Weak entries let app-owned completions outlive a callback without making
/// a window or shell shutdown depend on the app releasing its token.
#[derive(Default)]
struct DropCompletions(Vec<std::rc::Weak<std::cell::RefCell<DropCompletionState>>>);
impl DropCompletions {
    fn track(&mut self, completion: &DropCompletion) {
        self.0.retain(|weak| {
            weak.upgrade()
                .is_some_and(|state| state.borrow().receipt.is_some())
        });
        self.0.push(std::rc::Rc::downgrade(&completion.state));
    }
    fn cancel_matching(&mut self, matches: impl Fn(&PendingDrop) -> bool) {
        self.0.retain(|weak| {
            let Some(state) = weak.upgrade() else {
                return false;
            };
            let mut state = state.borrow_mut();
            if state.receipt.as_ref().is_some_and(&matches) {
                if let Some(receipt) = state.receipt.take() {
                    receipt.finish(false);
                }
            }
            state.receipt.is_some()
        });
    }
}
impl Drop for DropCompletions {
    fn drop(&mut self) {
        self.cancel_matching(|_| true);
    }
}

/// App trait for window events: returning `true` redraws that window whole; partial or cross-window
/// updates must use `Desk::damage` and `Desk::redraw`.
pub trait Application: Sized + 'static {
    /// Embedded app metadata for the shared Help menu (Alt+H) and About box.
    fn about(&self) -> Option<crate::about::Info> {
        None
    }

    /// Text field host for a window; receives keys and left-button press, motion, and release
    /// before the app sees what remains.
    /// Windows that route fields themselves use `NoFields` and call `Desk::fields` directly.
    type Fields<'a>: Host
    where
        Self: 'a;

    fn fields(&mut self, window: WindowId) -> Self::Fields<'_>;

    /// Disables shell field routing; double-routing fights over active focus and cancels pastes.
    const ROUTES_ITS_OWN_FIELDS: bool = false;

    /// A local identity for the decision about to be painted. The shell
    /// samples this after dispatching deferred input, before drawing any
    /// window. Only presence is sent to the compositor.
    fn host_card(&self, _window: WindowId) -> Option<u32> {
        None
    }

    fn command_toolbar(&self, _window: WindowId) -> Option<crate::commands::ToolbarArea> {
        None
    }

    /// Called when field text layout fails: the shell keeps the last drawing and cancels the failed
    /// click or cursor move while letting later typing and close requests run.
    /// Override to report via an app status line instead of the default failure notification.
    fn field_layout_failed(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        if let Some(state) = desk.state_mut(window).filter(|state| !state.closing) {
            state.notify_failure(
                "Text could not be updated".into(),
                "You can keep typing or close this window. Try the cursor move or click again after editing the text.",
            );
        }
    }

    /// Paint `window` into `frame`. Only the part [`Frame::repaint`] names
    /// has to be painted; [`Frame::canvas`] is clipped to it.
    fn paint(&mut self, window: WindowId, frame: &mut Frame<'_>);

    /// Paint app overlays, such as tab tooltips, above the shared command
    /// toolbar. Command popups and their help are painted afterwards.
    /// The frame carries the same repaint clip as [`Application::paint`].
    fn paint_foreground(&mut self, _window: WindowId, _frame: &mut Frame<'_>) {}

    /// Describe an app overlay painted by [`Application::paint_foreground`]
    /// at a logical point, before the toolbar beneath it is inspected.
    /// Command popups keep priority over both.
    fn inspect_foreground(
        &mut self,
        _desk: &Desk<Self>,
        _window: WindowId,
        _x: f64,
        _y: f64,
    ) -> Option<impl serde::Serialize> {
        None::<()>
    }

    /// Presents a `Window::presented` window (defaults to software painting via shared memory).
    /// Use `Target::desk` for window actions during presentation, such as closing on GPU loss or
    /// changing pacing.
    fn present(&mut self, window: WindowId, target: &mut Target<'_, Self>) {
        target.paint(|frame| self.paint(window, frame));
    }

    /// Called with logical pixel dimensions on the window's first size, each size change, and
    /// layout-changing `appearance_changed` events.
    /// Never called for a compositor configure whose size is unchanged.
    fn resized(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _width: i32, _height: i32) {}

    /// `window` is now drawn at `scale` buffer pixels to the logical one. Its
    /// logical size is unchanged; the window is redrawn whole.
    fn scale_changed(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _scale: i32) {}

    /// Called on appearance changes (`layout_changed` means metrics changed and controls must
    /// re-measure); every window is redrawn whole afterwards.
    /// Default behavior on `layout_changed` sends pointer `Leave` to the hovered window and
    /// re-invokes `resized` on every configured window.
    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        if layout_changed {
            lay_out_again(self, desk);
        }
    }

    /// The commands available in this window, refreshed before every action.
    fn commands(&self, _window: WindowId) -> crate::commands::Table<u32> {
        crate::commands::Table::default()
    }

    /// Run an enabled command from the table. The action id belongs to the app.
    fn command(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _action: u32) -> bool {
        false
    }

    /// The functions `window` offers to a Mutator chat the person shared it
    /// with, beyond its commands and controls, which every window offers
    /// (`crate::app_calls`). None by default.
    fn functions(&self, _window: WindowId) -> Vec<crate::app_calls::Function> {
        Vec::new()
    }

    /// Run one of [`Application::functions`]. Its arguments have been checked
    /// against the declaration; the answer is checked against the declared
    /// result before it is sent.
    fn call_function(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        call: &crate::app_calls::Call,
    ) -> crate::app_calls::Answer {
        crate::app_calls::Answer::unknown(call)
    }

    /// Whether windows export themselves for desktop autostart persistence; `startup_state` is only
    /// queried when this returns `true`.
    fn keeps_startup_state(&self) -> bool {
        false
    }

    /// Returns opaque JSON (at most `startup_state::MAX_STATE_BYTES` encoded) captured when the
    /// window is saved for autostart.
    fn startup_state(&self, _window: WindowId) -> Option<serde_json::Value> {
        None
    }

    /// Delivered once to the first window shortly after an autostart launch with saved JSON.
    /// Data from older app versions may arrive: use understood fields and ignore the rest.
    fn restore_startup_state(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _state: serde_json::Value,
    ) {
    }

    fn key_before_commands(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _key: &Key<'_>,
    ) -> bool {
        false
    }

    /// A key went down, or a held one acts again, in `window`, and no text
    /// field took it. Nothing by default, for a window no key does anything
    /// in.
    fn key(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _key: &Key<'_>) -> bool {
        false
    }

    /// A key the app reads before its text fields do — a list that is open,
    /// a question in front of the fields. Answers whether it took the key;
    /// whatever it changed, it says through [`Desk::redraw`].
    fn key_before_fields(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _key: &Key<'_>,
    ) -> bool {
        false
    }

    /// A document or terminal's editable target, when ordinary Field hosts
    /// do not describe it. Selection/content/focus changes advance its target.
    fn text_input_context(&mut self, _window: WindowId) -> Option<TextContext> {
        None
    }
    /// Apply a complete validated transaction to a custom target. Preedit stays
    /// outside saved text; the adapter owns its undo and persistence callback.
    fn text_input_transaction(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _transaction: &TextTransaction,
    ) -> bool {
        false
    }
    fn text_input_reset(&mut self, _desk: &mut Desk<Self>, _window: WindowId) {}

    /// A text field took a key in `window`; the window is redrawn.
    fn typed_into_field(&mut self, _desk: &mut Desk<Self>, _window: WindowId) {}

    /// Called when a text field changes from any cause (key, pointer press/drag, caret blink, or
    /// paste).
    /// The window is redrawn automatically, so only apps doing partial retained repainting need to
    /// mark the field here.
    fn field_changed(&mut self, _desk: &mut Desk<Self>, _window: WindowId) {}

    fn key_released(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _key: &Key<'_>) -> bool {
        false
    }

    /// `window` gained or lost the keyboard. Redraws by default, for the
    /// caret and the focus marks.
    fn keyboard_focus(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _focused: bool,
    ) -> bool {
        true
    }

    /// The modifiers held changed, or the keymap's layout group `layout`
    /// that is typing now.
    fn modifiers_changed(
        &mut self,
        _desk: &mut Desk<Self>,
        _modifiers: Modifiers,
        _layout: u32,
    ) -> bool {
        false
    }

    /// The seat's keymap changed, in xkb's text form.
    fn keymap_changed(&mut self, _desk: &mut Desk<Self>, _keymap: &str) -> bool {
        false
    }

    fn keyboard_removed(&mut self, _desk: &mut Desk<Self>) -> bool {
        false
    }

    /// Receives pointer events before text fields; returning `true` blocks both fields and
    /// `pointer`.
    /// Any resulting visual change must be requested explicitly via `Desk::redraw`.
    fn pointer_before_fields(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _event: &PointerEvent,
    ) -> bool {
        false
    }

    /// Receives pointer events not taken by text fields, with wheel deltas already normalized to
    /// detents via `seeddesk_app_ui::normalize_pointer_scroll`.
    /// Synthesizes a `Leave` event when the seat loses its pointer.
    fn pointer(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _event: &PointerEvent,
    ) -> bool {
        false
    }

    /// Return true on Down to claim the contact until Up/cancel; otherwise adapted to pointer.
    fn touch(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _event: Touch) -> bool {
        false
    }

    /// Return true on ProximityIn to claim the tool until exit; otherwise adapted to pointer.
    fn tablet_tool(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _event: TabletToolEvent,
    ) -> bool {
        false
    }

    /// Called when the seat gains a pointer (including on first window open if one is present),
    /// where initial `Desk::hold_pointer` requests belong.
    /// Returning `true` redraws every window.
    fn pointer_added(&mut self, _desk: &mut Desk<Self>) -> bool {
        false
    }

    /// The pointer shape over `window` after each pointer event.
    fn cursor(&self, _window: WindowId) -> CursorShape {
        CursorShape::Default
    }

    /// Who made the press [`Desk::ask_press_origin`] asked about: the
    /// person, with a keyboard, mouse, touchscreen or pen of this computer,
    /// or somebody else, such as an agent through Take Over.
    fn press_origin(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _press: PressId,
        _persons: bool,
    ) {
    }

    /// The pointer moved while `window` holds it ([`Desk::hold_pointer`]).
    fn pointer_turned(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _turn: Turn) -> bool {
        false
    }

    /// The compositor began or stopped holding the pointer still for
    /// `window` — or the seat lost its pointer, which ends a hold too.
    fn pointer_held(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _held: bool) -> bool {
        false
    }

    fn pinch(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _pinch: &Pinch) -> bool {
        false
    }

    /// How long after `now` — the shell's clock ([`Desk::now`]), never the
    /// machine's — the loop may wait before this app has something to do on
    /// its own: an animation's next frame, a tooltip's moment, a deadline.
    fn wait(&self, _now: Instant) -> Option<Duration> {
        None
    }

    /// After every turn of the loop: take in what arrived on the app's own,
    /// carry out what its input asked for, and say which windows changed.
    fn poll(&mut self, _desk: &mut Desk<Self>, _now: Instant) {}

    /// The compositor showed the frame `window` asked about
    /// ([`Window::paced`], [`Target::request_frame`]).
    fn frame_done(&mut self, _desk: &mut Desk<Self>, _window: WindowId, _time: u32) {}

    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        desk.close(window);
    }

    /// `window` is about to be destroyed while the process goes on: drop
    /// anything drawn on its surface.
    fn window_closed(&mut self, _desk: &mut Desk<Self>, _window: WindowId) {}

    /// The last window closed and the process ends: write what has to be
    /// kept, stop what was started. The app is dropped right after, before
    /// any surface it drew on.
    fn closing(&mut self, _desk: &mut Desk<Self>) {}

    /// What the window's own paste ([`Clipboard::paste_for_window`])
    /// brought, or why it brought nothing.
    fn pasted(&mut self, _desk: &mut Desk<Self>, _pasted: Result<Received, PasteFailure>) {}

    /// Something is being dragged over `window` at `x`, `y`, offering
    /// `offered`. Answers what of it a drop there would take, or nothing to
    /// refuse it there.
    fn drag_over(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _x: f64,
        _y: f64,
        _offered: &[String],
    ) -> Option<DropWish> {
        None
    }

    fn drag_action(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _action: DndAction,
    ) -> bool {
        false
    }

    /// The drag left `window` without being dropped.
    fn drag_left(&mut self, _desk: &mut Desk<Self>, _window: WindowId) -> bool {
        false
    }

    fn drop_here(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _x: f64,
        _y: f64,
        _offered: &[String],
        _action: DndAction,
    ) -> DropTaking {
        DropTaking::Refused
    }

    /// What a drop [`DropTaking::Read`] asked for brought, or why it brought
    /// nothing.
    fn drop_received(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _dropped: Result<Received, PasteFailure>,
    ) {
    }

    /// Return true only after accepting the action; Move requires an adoption receipt, not just
    /// Copy byte arrival.
    fn receive_drop(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        action: DndAction,
        dropped: Result<Received, PasteFailure>,
    ) -> bool {
        let arrived = dropped.is_ok();
        self.drop_received(desk, window, dropped);
        arrived && action == DndAction::Copy
    }

    /// Retain completion until final outcome; queue admission or consent prompt is not Move
    /// success.
    fn receive_drop_with_completion(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        action: DndAction,
        dropped: Result<Received, PasteFailure>,
        completion: DropCompletion,
    ) {
        let adopted = self.receive_drop(desk, window, action, dropped);
        completion.finish(adopted);
    }

    /// Paint the picture a drag carries under the pointer ([`Drag::icon`]).
    fn paint_drag_icon(&mut self, _frame: &mut Frame<'_>) {}

    /// A drag this window carried out ([`Desk::start_drag`]) ended.
    fn drag_ended(&mut self, _desk: &mut Desk<Self>, _ended: DragEnd) {}

    /// Returns surface-local bounds of the current keyboard control while the compositor observes
    /// focus geometry (shared fields and command overlays are handled automatically).
    /// Never collect a tree or derive a control from its label here.
    fn focus_geometry(
        &self,
        _window: WindowId,
    ) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        None
    }

    /// Observe only while assisted pointer input is enabled for this surface.
    /// Drop retained hover facts when disabled; this is not reader observation.
    fn observe_pointer_assistance(&mut self, _window: WindowId, _enabled: bool) {}

    /// Actual hover control incarnation and supported owner operations. No
    /// keyboard-focus, label, diagnostic ancestry or window-centre fallback.
    fn pointer_target(
        &self,
        _window: WindowId,
        _x: f64,
        _y: f64,
    ) -> Option<seeddesk_ui::accessibility::pointer::PointerTarget> {
        None
    }

    /// Drag providers must retain source identity; Cancel aborts without release or drop.
    fn assist_pointer(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _source: Option<&seeddesk_ui::accessibility::pointer::PointerTarget>,
        _target: &seeddesk_ui::accessibility::pointer::PointerTarget,
        _operation: seeddesk_ui::accessibility::pointer::PointerOperation,
        _position: (f64, f64),
    ) -> bool {
        false
    }

    /// Supply public numeric values or other accessibility facts from the
    /// view model. The shared inventory and active field are already attached.
    fn accessibility_snapshot(
        &mut self,
        _desk: &Desk<Self>,
        _window: WindowId,
        _snapshot: &mut crate::accessibility::WindowSnapshot,
    ) {
    }

    /// Revision of controls, labels, availability, layout, and commands (`None` retains dirty-view
    /// collection); unchanged revisions reuse the semantic graph while text/caret/selection updates
    /// go via `accessibility_snapshot`.
    /// Never omit a real control change from this revision, including a modal or focus target
    /// change.
    fn accessibility_controls_revision(&self, _window: WindowId) -> Option<u64> {
        None
    }

    /// Start/stop incremental journals with reader access; retain no edits
    /// while disabled. Enabling publishes current metadata for an initial read.
    fn accessibility_enabled(&mut self, _enabled: bool) {}

    /// Answer against this exact current owner and revision. Secret, missing,
    /// stale and unavailable text must be explicit; never return a diagnostic
    /// prefix as complete document text. Geometry uses window-local pixels.
    fn accessibility_text(
        &mut self,
        _desk: &Desk<Self>,
        _window: WindowId,
        _control_id: &str,
        _query: &crate::accessibility::TextQuery,
    ) -> Result<crate::accessibility::TextAnswer, crate::accessibility::TextError> {
        Err(crate::accessibility::TextError::Unavailable)
    }

    /// Drains edits while enabled; accessibility_snapshot must not consume this journal.
    fn accessibility_text_updates(
        &mut self,
        _window: WindowId,
    ) -> Vec<crate::accessibility::TextUpdate> {
        Vec::new()
    }

    /// An AT-SPI operation, already reconfirmed against this view. Return
    /// `None` for the shared field/pointer route, or an explicit result for a
    /// control with semantic behavior that a pointer cannot express.
    fn accessibility_action(
        &mut self,
        _desk: &mut Desk<Self>,
        _window: WindowId,
        _target: &crate::accessibility::Target,
        _action: &crate::accessibility::Action,
    ) -> Option<bool> {
        None
    }

    /// Report elements at `x`, `y` in `window` from outermost to innermost, or `None` if no
    /// truthful answer (the default); see [`Desk::inspector_version`] for size limits.
    fn inspect(
        &mut self,
        _desk: &Desk<Self>,
        _window: WindowId,
        _x: f64,
        _y: f64,
    ) -> Option<impl serde::Serialize> {
        None::<()>
    }

    fn inventory(
        &mut self,
        _desk: &Desk<Self>,
        _window: WindowId,
        _max_nodes: u32,
    ) -> impl InventoryAnswer {
        None::<()>
    }
}

/// [`Application::appearance_changed`]'s default for a new layout: the
/// window the pointer is over is told it left, and every configured window is
/// told its size again.
fn lay_out_again<A: Application>(app: &mut A, desk: &mut Desk<A>) {
    let windows = desk
        .windows
        .iter()
        .map(|state| (state.id, state.configured, state.size))
        .collect::<Vec<_>>();
    let (left, sized) = relayout(desk.pointed, &windows);
    if let Some(window) = left {
        app.pointer(desk, window, &left_by_pointer());
    }
    for (window, (width, height)) in sized {
        app.resized(desk, window, width, height);
    }
}

/// Returns the pointed window to send a pointer leave to, and every compositor-configured window to
/// resend its size to (unconfigured windows are told their size when configured).
type RelayoutResult = (Option<WindowId>, Vec<(WindowId, (i32, i32))>);

fn relayout(pointed: Option<WindowId>, windows: &[(WindowId, bool, (i32, i32))]) -> RelayoutResult {
    let left = pointed.filter(|pointed| windows.iter().any(|(window, ..)| window == pointed));
    let sized = windows
        .iter()
        .filter(|(_, configured, _)| *configured)
        .map(|&(window, _, size)| (window, size))
        .collect();
    (left, sized)
}

/// The `Leave` a window hears when the pointer stops standing on what it
/// stood on without moving: the seat lost it, or the layout under it
/// changed.
fn left_by_pointer() -> PointerEvent {
    PointerEvent {
        position: (-1.0, -1.0),
        kind: PointerEventKind::Leave { serial: 0 },
    }
}

/// Why a desktop-wide request made through **Point at...**'s manager — asking
/// which window the next click lands on — cannot be made on this desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unoffered {
    NotSeedDesk,
    /// SeedDesk offers an edition from before the request, so the SeedDesk
    /// running is older than this app; restarting it on the newer version
    /// offers it.
    OlderSeedDesk,
}

struct WindowState {
    pointer_assist: pointer_assist::Observation,
    geometry: target_geometry::Observation,
    commands: crate::commands::Overlay,
    id: WindowId,
    shown: Shown,
    title: String,
    minimum: Option<(u32, u32)>,
    /// Whether the compositor last told this window that it is maximized.
    maximized: bool,
    /// Whether a pre-configure maximize request is already out on the wire.
    initial_maximized: bool,
    /// The logical size, as the last configure named it.
    size: (i32, i32),
    scale: i32,
    presented: bool,
    paced: bool,
    dims: bool,
    dimmed: bool,
    configured: bool,
    due: due::Due,
    /// All frames held by compositor; stays due without spinning until a frame returns.
    starved: bool,
    frame_pending: bool,
    refused: Option<DrawRefusal>,
    /// Whether an image ever went out for this window.
    imaged: bool,
    startup_retry: Option<StartupRetry>,
    fenced_release: bool,
    closing: bool,
    text: text_selection::WindowText,
    /// The parts of an app call that have arrived so far, and its query.
    call_parts: Option<(u32, String)>,
    /// The files passed to an app call that has not arrived yet, and its
    /// query. They close if the call never comes.
    call_files: Option<(u32, Vec<crate::app_calls::PassedFile>)>,
    /// The token of the other launch's content the window shows.
    hosted_content: Option<String>,
    /// An explicit declaration by the app, independent of page identity.
    declared_card: bool,
    /// Local decision identities. Only presence is sent to the compositor.
    requested_card: Option<u32>,
    /// The last submitted buffer can lag the model during a selection.
    submitted_card: Option<u32>,
    /// The last presented interface may still contain private input.
    sensitive_input: bool,
    /// The presses asked about that have not been answered yet.
    presses_asked: Vec<PressId>,
}

enum Shown {
    Surface(Box<Surface>),
    X11(Box<x11::Surface>),
    /// Into memory a test window keeps, painted over in place.
    Kept(Kept),
}

struct Kept {
    /// The one frame there is, which holds whatever was not repainted since.
    frames: Frames<Vec<u8>>,
    #[cfg(any(test, feature = "test-support"))]
    painted: u64,
    #[cfg(any(test, feature = "test-support"))]
    repainted: Damage,
    #[cfg(any(test, feature = "test-support"))]
    refuse_allocations: bool,
    /// App calls the shell answered, with their queries and pictures.
    #[cfg(any(test, feature = "test-support"))]
    answered_calls: Vec<(u32, seeddesk_ui::app_calls::Reply, Option<Vec<u8>>)>,
    #[cfg(any(test, feature = "test-support"))]
    allocation_attempts: Vec<usize>,
    #[cfg(any(test, feature = "test-support"))]
    notifications: Vec<crate::notifications::Notification>,
    #[cfg(any(test, feature = "test-support"))]
    refresh_millihertz: Option<u32>,
    /// Maximization requests sent for this window, including an initial
    /// maximized specification.
    #[cfg(any(test, feature = "test-support"))]
    maximize_requests: Vec<bool>,
}

impl Kept {
    const fn new() -> Self {
        Self {
            frames: Frames::new(|_| false),
            #[cfg(any(test, feature = "test-support"))]
            painted: 0,
            #[cfg(any(test, feature = "test-support"))]
            repainted: Damage::Nothing,
            #[cfg(any(test, feature = "test-support"))]
            refuse_allocations: false,
            #[cfg(any(test, feature = "test-support"))]
            answered_calls: Vec::new(),
            #[cfg(any(test, feature = "test-support"))]
            allocation_attempts: Vec::new(),
            #[cfg(any(test, feature = "test-support"))]
            notifications: Vec::new(),
            #[cfg(any(test, feature = "test-support"))]
            refresh_millihertz: None,
            #[cfg(any(test, feature = "test-support"))]
            maximize_requests: Vec::new(),
        }
    }

    fn for_spec(spec: &Window) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        let maximize_requests = if spec.maximized {
            vec![true]
        } else {
            Vec::new()
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = spec;
        Self {
            #[cfg(any(test, feature = "test-support"))]
            maximize_requests,
            ..Self::new()
        }
    }
}

struct Surface {
    window: XdgWindow,
    inspector: Option<WidgetInspector>,
    inhibitor: Option<ZwpIdleInhibitorV1>,
    /// What tells the compositor whether this window shows a card, once it
    /// first did.
    host_card: Option<HostCard>,
    /// Shared with a direct presenter during this surface's paint pass.
    input_marker: Option<crate::shown_text::InputMarker>,
    pool: Option<SlotPool>,
    frames: Frames<Slot>,
    monitor: FrameMonitor,
    buffer_scale: BufferScale,
}

impl Surface {
    fn surface(&self) -> &WlSurface {
        self.window.wl_surface()
    }

    /// Tell the compositor the scale the next buffer is drawn at, just
    /// before that buffer is attached.
    fn announce_scale(&mut self, scale: i32) {
        if let Some(scale) = self.buffer_scale.announce(scale) {
            self.window.wl_surface().set_buffer_scale(scale);
        }
    }

    /// No buffer went out after the scale was told: tell the compositor the
    /// scale of the one still attached again.
    fn withdraw_scale(&mut self) {
        if let Some(scale) = self.buffer_scale.withdraw() {
            self.window.wl_surface().set_buffer_scale(scale);
        }
    }
}

impl WindowState {
    fn new(id: WindowId, spec: Window, shown: Shown) -> Self {
        let maximized = matches!(shown, Shown::Kept(_)) && spec.maximized;
        Self {
            pointer_assist: pointer_assist::Observation::default(),
            geometry: target_geometry::Observation::default(),
            commands: crate::commands::Overlay::new().expect("the compiled-in font"),
            id,
            shown,
            title: spec.title,
            minimum: spec.minimum,
            maximized,
            initial_maximized: spec.maximized,
            size: spec.size,
            scale: 1,
            presented: spec.presented,
            paced: spec.paced,
            dims: spec.dims,
            dimmed: false,
            configured: false,
            due: due::Due::CHANGED,
            starved: false,
            frame_pending: false,
            refused: None,
            imaged: false,
            startup_retry: None,
            fenced_release: false,
            closing: false,
            text: text_selection::WindowText::default(),
            call_parts: None,
            call_files: None,
            hosted_content: None,
            declared_card: false,
            requested_card: None,
            submitted_card: None,
            sensitive_input: false,
            presses_asked: Vec::new(),
        }
    }

    fn on_screen(&self) -> Option<&Surface> {
        match &self.shown {
            Shown::Surface(surface) => Some(surface),
            Shown::Kept(_) => None,
            Shown::X11(_) => None,
        }
    }

    fn on_screen_mut(&mut self) -> Option<&mut Surface> {
        match &mut self.shown {
            Shown::Surface(surface) => Some(surface),
            Shown::Kept(_) => None,
            Shown::X11(_) => None,
        }
    }

    fn surface(&self) -> Option<&WlSurface> {
        self.on_screen().map(Surface::surface)
    }

    /// Irreversibly accepts closing: stops issuing targets/leases, marks existing leases closing
    /// ([`WindowLease::is_open`]), and stops answering the compositor. Roles retire before
    /// forgetting ([`WindowState::retire_roles`]); unaccepted [`Application::close_requested`]
    /// changes nothing.
    fn begin_close(&mut self) {
        self.closing = true;
        if let Some(surface) = self.on_screen() {
            surface.window.begin_close();
        }
    }

    /// Destroys roles once while keeping wl_surface for active GPU leases so late presents stay
    /// hidden.
    fn retire_roles(&self) {
        if let Some(surface) = self.on_screen() {
            surface.window.begin_close();
            surface.window.retire_roles();
        }
    }

    /// Part of the window changed: every frame it holds has that much more
    /// to catch up with.
    fn changed(&mut self, damage: Damage) {
        self.pointer_assist.dirty = true;
        match &mut self.shown {
            Shown::Surface(surface) => surface.frames.window_changed(damage),
            Shown::Kept(kept) => kept.frames.window_changed(damage),
            Shown::X11(surface) => surface.kept.frames.window_changed(damage),
        }
    }

    /// The toolbar button lit under the pointer was `left` before this event.
    /// Where it is another one now, both are painted again, which says
    /// nothing new about the window to a screen reader.
    fn relit(&mut self, left: Option<crate::geom::Rect>) {
        let entered = self.commands.toolbar_lit();
        if left != entered {
            let area = |lit: Option<_>| lit.map_or(Damage::Nothing, Damage::area);
            self.due.look();
            self.changed(area(left).with(area(entered)));
        }
    }

    /// Everything that changed since the window last asked, for a window
    /// presenting its own frames ([`Target::take_changed`]).
    fn take_presented(&mut self) -> Damage {
        match &mut self.shown {
            Shown::Surface(surface) => surface.frames.take_presented(),
            Shown::Kept(kept) => kept.frames.take_presented(),
            Shown::X11(surface) => surface.kept.frames.take_presented(),
        }
    }

    /// One refresh of the fastest display the window is on, when that is
    /// known; nothing for a test window, which is on none.
    fn refresh(&self) -> Option<std::time::Duration> {
        match &self.shown {
            Shown::Surface(surface) => surface.monitor.refresh(),
            Shown::X11(surface) => surface.monitor.refresh(),
            Shown::Kept(_) => None,
        }
    }

    /// The rate, in millihertz, of the fastest display the window is on,
    /// when that is known; for a test window, the one its test named.
    fn refresh_millihertz(&self) -> Option<u32> {
        match &self.shown {
            Shown::Surface(surface) => surface.monitor.refresh_millihertz(),
            Shown::X11(surface) => surface.monitor.refresh_millihertz(),
            #[cfg(any(test, feature = "test-support"))]
            Shown::Kept(kept) => kept.refresh_millihertz,
            #[cfg(not(any(test, feature = "test-support")))]
            Shown::Kept(_) => None,
        }
    }

    /// Note the class of work the window's next frame answers, for its stall
    /// record; a test window keeps none.
    fn note(&self, trigger: FrameTrigger) {
        match &self.shown {
            Shown::Surface(surface) => surface.monitor.note_trigger(trigger),
            Shown::X11(surface) => surface.monitor.note_trigger(trigger),
            Shown::Kept(_) => {}
        }
    }

    fn held_frames(&self) -> usize {
        match &self.shown {
            Shown::Surface(surface) => surface.frames.compositor_held_count(),
            _ => 0,
        }
    }
    /// Footage mode skips frame pacing so unkept frames never stall subsequent virtual-clock draws.
    fn awaits_frame(&self) -> bool {
        #[cfg(feature = "footage")]
        if crate::footage::running() {
            return false;
        }
        self.frame_pending
    }
    fn drawing_wait(&self, now: Instant) -> Option<Duration> {
        if !self.due.frame() || self.awaits_frame() {
            return None;
        }
        let refused = self.refused.as_ref().map(|failure| {
            if self.held_frames() < failure.held {
                Duration::ZERO
            } else {
                failure.retry_at.saturating_duration_since(now)
            }
        });
        let startup = self
            .startup_retry_at()
            .map(|at| at.saturating_duration_since(now));
        // Both have to allow drawing, so the window waits for the later one.
        match (refused, startup) {
            (None, None) => None,
            (refused, startup) => {
                Some(refused.unwrap_or_default().max(startup.unwrap_or_default()))
            }
        }
    }
    fn can_draw(&self, now: Instant) -> bool {
        self.due.frame()
            && self.configured
            && !self.awaits_frame()
            && self
                .refused
                .as_ref()
                .is_none_or(|failure| now >= failure.retry_at || self.held_frames() < failure.held)
            && self.startup_retry_at().is_none_or(|at| now >= at)
    }
    fn startup_retry_at(&self) -> Option<Instant> {
        self.startup_retry
            .as_ref()
            .and_then(|retry| retry.not_before)
    }
    fn attempting(&mut self, now: Instant) {
        if let Some(retry) = &mut self.startup_retry {
            retry.not_before = None;
            retry.last_attempt = now;
        }
    }
    /// The first image could not be had: try again after a delay that grows
    /// while nothing else about the window changes.
    fn startup_failed(&mut self, now: Instant) {
        let retry = self.startup_retry.get_or_insert(StartupRetry {
            not_before: None,
            step: 0,
            last_attempt: now,
        });
        retry.not_before = Some(now + StartupRetry::delay(retry.step));
        retry.step = retry.step.saturating_add(1).min(StartupRetry::STEPS);
    }
    /// Compositors re-configure on focus/state changes; only notify on first configure or size
    /// change.
    fn configured_at(&mut self, size: (i32, i32)) -> bool {
        let tell = !self.configured || self.size != size;
        if self.size != size {
            self.acquisition_changed();
        }
        self.size = size;
        self.configured = true;
        tell
    }
    /// The window's size or scale changed, which a waiting first try is
    /// made for: it starts over, soon after the last one.
    fn acquisition_changed(&mut self) {
        if let Some(retry) = &mut self.startup_retry {
            retry.step = 0;
            if retry.not_before.is_some() {
                retry.not_before = Some(retry.last_attempt + StartupRetry::FIRST);
            }
        }
    }
    fn retry_drawing(&mut self, now: Instant) {
        if let Some(failure) = &mut self.refused {
            failure.retry_at = now;
        }
    }
    fn drawing_succeeded(&mut self) {
        self.refused = None;
        self.imaged = true;
        self.startup_retry = None;
    }
    fn drawing_refused(&mut self, now: Instant) {
        self.due.retry_frame();
        self.starved = false;
        let first = self.refused.is_none();
        let delay = self
            .refused
            .as_ref()
            .map_or(Duration::from_secs(1), |failure| {
                (failure.delay * 2).min(Duration::from_secs(30))
            });
        self.refused = Some(DrawRefusal {
            retry_at: now + delay,
            delay,
            held: self.held_frames(),
        });
        if !first {
            return;
        }
        self.notify_failure(format!("{} could not be drawn", self.title), REFUSAL_BODY);
    }

    fn notify_failure(&mut self, summary: String, body: &str) {
        let notice = crate::notifications::Notification::new(summary, body);
        eprintln!("{}: {body}", self.title);
        #[cfg(any(test, feature = "test-support"))]
        if let Shown::Kept(kept) = &mut self.shown {
            kept.notifications.push(notice);
            return;
        }
        let title = self.title.clone();
        let _ = std::thread::Builder::new()
            .name("drawing-notice".into())
            .spawn(move || {
                let _ = crate::notifications::show_once(&title, notice);
            });
    }

    /// The window's size in buffer pixels.
    fn pixels(&self) -> (i32, i32) {
        match &self.shown {
            Shown::X11(surface) => surface.pixels,
            _ => (
                self.size.0.saturating_mul(self.scale),
                self.size.1.saturating_mul(self.scale),
            ),
        }
    }
}

/// Wayland applies buffer_scale on commit; announce only right before attaching and withdraw if
/// commit fails, or compositors reject mismatched old buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BufferScale {
    /// The scale the compositor was last told.
    announced: i32,
    /// The scale of the buffer attached now.
    attached: i32,
}

impl BufferScale {
    /// A surface nothing has been attached to, which the compositor reads at
    /// a scale of one.
    const fn new() -> Self {
        Self {
            announced: 1,
            attached: 1,
        }
    }

    fn announce(&mut self, scale: i32) -> Option<i32> {
        (self.announced != scale).then(|| {
            self.announced = scale;
            scale
        })
    }

    fn attached(&mut self) {
        self.attached = self.announced;
    }

    /// No buffer was attached after all: the scale to tell the compositor so
    /// it reads the buffer still attached at its own, unless that is the one
    /// it was told.
    fn withdraw(&mut self) -> Option<i32> {
        (self.announced != self.attached).then(|| {
            self.announced = self.attached;
            self.attached
        })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(inhibitor) = self.inhibitor.take() {
            inhibitor.destroy();
        }
        if let Some(card) = self.host_card.take() {
            card.destroy();
        }
        if let Some(inspector) = self.inspector.take() {
            inspector.destroy();
        }
    }
}

struct Held {
    window: WindowId,
    lock: ZwpLockedPointerV1,
}

#[derive(Clone, Copy, Debug)]
enum Clock {
    Machine,
    /// A test window's, which stands at `now` until the test moves it, and
    /// at the time of day `wall` there.
    #[cfg(any(test, feature = "test-support"))]
    Stepped {
        now: Instant,
        wall: SystemTime,
    },
}

/// The compositor's half of a [`Desk`]: every protocol object a window shown
/// on a Wayland display needs, and the seat it is used from. A test window
/// has none.
struct Wire<A: Application> {
    connection: Connection,
    queue: QueueHandle<Shell<A>>,
    compositor: CompositorState,
    xdg: XdgShell,
    shm: Shm,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    activation: Activation,
    inspector: Option<WidgetInspectorManager>,
    /// Names the content of another launch a window shows
    /// (`seeddesk-hosted-content-v1`), when offered.
    hosted: Option<HostedContentManager>,
    relative: RelativePointerState,
    constraints: PointerConstraintsState,
    idle: Option<ZwpIdleInhibitManagerV1>,
    /// The card-marker manager (`seeddesk-host-card-v1`), when offered.
    host_card: Option<HostCardManager>,
    /// Exports a window under a public handle the desktop names it by
    /// (`zxdg_exporter_v2`), when offered.
    exporter: Option<ZxdgExporterV2>,
    cursor: ButtonCursor,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    touch: Option<smithay_client_toolkit::reexports::client::protocol::wl_touch::WlTouch>,
    relative_pointer: Option<ZwpRelativePointerV1>,
    /// The pinches on the touchpad, when the compositor offers them.
    gestures: gestures::Gestures,
    held: Option<Held>,
    /// The footage recorder's clock, in an app it started ([`crate::footage`]).
    #[cfg(feature = "footage")]
    footage: Option<footage::Footage>,
}

/// The windows, the seat and everything the shell keeps for them: what an
/// app's answers can ask of the window back.
pub struct Desk<A: Application> {
    wire: Option<Box<Wire<A>>>,
    x11: Option<Box<x11::Wire>>,
    handle: LoopHandle<'static, Shell<A>>,
    component: SeedDeskComponent,
    clock: Clock,
    appearance: appearance::Client,
    input: Input,
    text_input: TextInput,
    text_context: Option<(WindowId, TextContext)>,
    #[cfg(any(test, feature = "test-support"))]
    text_input_peer: Option<seeddesk_app_ui::text_input::ProtocolState>,
    shape: CursorShape,
    wheel: WheelScroll,
    touches: seeddesk_app_ui::contact::Contacts<WindowId>,
    touch_frames: std::collections::BTreeSet<WindowId>,
    rich_touches: std::collections::BTreeSet<i32>,
    rich_touch_owner: Option<i32>,
    forwarded_pointers: Vec<seeddesk_app_ui::contact::Pointer<WindowId>>,
    forwarding_window: Option<WindowId>,
    pointer_buttons: std::collections::BTreeSet<u32>,
    mouse: mouse::Input,
    contact_buttons: std::collections::BTreeSet<u32>,
    tablets: tablet::Tablets,
    /// Windows whose input is held while a text field of theirs waits for
    /// a long line's exact layout, each with what it was sent meanwhile.
    fences: Vec<fence::Fence>,
    modifiers: Modifiers,
    repeat: KeyRepeat,
    /// Mirrors toolkit-private Wayland XKB state for read-only command lookup.
    command_state: Option<xkbcommon::xkb::State>,
    focus: Option<WindowId>,
    pointed: Option<WindowId>,
    /// The last input serial, which a copy names.
    serial: u32,
    /// The serial of the last key or button that went down, which a launch
    /// token names: what the person pressed to open something.
    pressed: u32,
    /// The serial of the press the pointer is still holding, which a drag
    /// out of the window starts with.
    press_serial: Option<u32>,
    /// The button, key or contact press being delivered right now, as the
    /// seat sent it: nothing for what an app call or a screen reader does.
    delivering: Option<u32>,
    /// What a test window answers about presses, and what it was asked.
    kept_presses: presses::Kept,
    pointer_observations: usize,
    carry: carry::Carry,
    /// Windows exported and watched for the data an app keeps with a window
    /// that starts automatically ([`startup_state`]).
    startup: startup_state::Watches,
    windows: Vec<WindowState>,
    next_window: u32,
    /// The process is ending: every window is closing, and none opens and
    /// no target or lease is handed out again ([`wind_down`]).
    terminal: bool,
    /// The windows whose roles were retired, in order, for the tests of the
    /// order closing takes.
    #[cfg(test)]
    retired: Vec<WindowId>,
    #[cfg(test)]
    after_drop: Option<test::AfterDrop>,
}

/// What the loop dispatches to: the app and its [`Desk`]. A callback put on
/// the loop with [`Desk::handle`] receives this.
pub struct Shell<A: Application> {
    pub app: A,
    pub desk: Desk<A>,
}

impl<A: Application> Desk<A> {
    fn command_keysym(&self, event: &KeyEvent) -> Option<u32> {
        // X11 already owns a state read from the server. Wayland supplies the
        // same inputs through its keymap and raw-modifier callbacks.
        let state = self
            .x11
            .as_ref()
            .map(|wire| &wire.keyboard.state)
            .or(self.command_state.as_ref())?;
        Some(keys::command_keysym(
            state,
            event.raw_code,
            event.keysym.raw(),
            keys::modifiers(self.modifiers),
        ))
    }

    fn command_keymap_changed(&mut self, keymap: &str) {
        use xkbcommon::xkb;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        self.command_state = xkb::Keymap::new_from_string(
            &context,
            keymap.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .map(|keymap| xkb::State::new(&keymap));
    }

    fn command_modifiers_changed(
        &mut self,
        raw: smithay_client_toolkit::seat::keyboard::RawModifiers,
        layout: u32,
    ) {
        if let Some(state) = &mut self.command_state {
            state.update_mask(raw.depressed, raw.latched, raw.locked, 0, 0, layout);
        }
    }

    fn new(
        wire: Option<Box<Wire<A>>>,
        handle: LoopHandle<'static, Shell<A>>,
        component: SeedDeskComponent,
        clock: Clock,
        appearance: appearance::Client,
        input: Input,
        carry: carry::Carry,
    ) -> Self {
        Self {
            wire,
            x11: None,
            handle,
            component,
            clock,
            appearance,
            input,
            text_input: TextInput::default(),
            text_context: None,
            #[cfg(any(test, feature = "test-support"))]
            text_input_peer: None,
            shape: CursorShape::Default,
            wheel: WheelScroll::default(),
            touches: Default::default(),
            touch_frames: Default::default(),
            rich_touches: Default::default(),
            rich_touch_owner: None,
            forwarded_pointers: Vec::new(),
            forwarding_window: None,
            pointer_buttons: Default::default(),
            mouse: Default::default(),
            contact_buttons: Default::default(),
            tablets: Default::default(),
            fences: Vec::new(),
            modifiers: Modifiers::default(),
            repeat: KeyRepeat::default(),
            command_state: None,
            focus: None,
            pointed: None,
            serial: 0,
            pressed: 0,
            press_serial: None,
            delivering: None,
            kept_presses: presses::Kept::default(),
            pointer_observations: 0,
            carry,
            startup: startup_state::Watches::default(),
            windows: Vec::new(),
            next_window: 0,
            terminal: false,
            #[cfg(test)]
            retired: Vec::new(),
            #[cfg(test)]
            after_drop: None,
        }
    }

    /// Take the window at `index` off the screen before the shell forgets
    /// it ([`WindowState::retire_roles`]).
    fn retire_roles(&mut self, index: usize) {
        let state = &self.windows[index];
        state.retire_roles();
        #[cfg(test)]
        self.retired.push(state.id);
    }

    fn begin_terminal_close(&mut self) {
        self.terminal = true;
        for state in &mut self.windows {
            state.begin_close();
        }
    }

    fn index_of(&self, window: WindowId) -> Option<usize> {
        self.windows.iter().position(|state| state.id == window)
    }

    fn state(&self, window: WindowId) -> Option<&WindowState> {
        self.windows.iter().find(|state| state.id == window)
    }

    fn state_mut(&mut self, window: WindowId) -> Option<&mut WindowState> {
        self.windows.iter_mut().find(|state| state.id == window)
    }

    /// The compositor's half. Only a Wayland event reaches what asks for it
    /// this way, and a test window, which has no compositor, receives none.
    fn wire(&mut self) -> &mut Wire<A> {
        self.wire
            .as_deref_mut()
            .expect("a Wayland event reached a window with no compositor")
    }

    fn window_of(&self, surface: &WlSurface) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|state| state.surface() == Some(surface))
            .map(|state| state.id)
    }

    /// Where keys go: the window with the keyboard, or the first window
    /// before any has had it.
    fn key_window(&self) -> Option<WindowId> {
        self.focus
            .or_else(|| self.windows.first().map(|state| state.id))
    }

    /// Open another window (the first is opened by [`run`]). Errors while the process is ending
    /// after its last window closed; a window the compositor refuses is closed by the compositor.
    pub fn open(&mut self, spec: Window) -> Result<WindowId, String> {
        if self.terminal {
            return Err("the application is closing".to_owned());
        }
        let id = WindowId::from_serial(self.next_window);
        self.next_window += 1;
        let component = self.component;
        let shown = match (self.wire.as_deref_mut(), self.x11.as_deref_mut()) {
            (Some(wire), _) => Shown::Surface(Box::new(wire.surface_for(id, &spec, component))),
            (_, Some(wire)) => Shown::X11(Box::new(
                wire.surface_for(&spec, component)
                    .map_err(|e| e.to_string())?,
            )),
            _ => Shown::Kept(Kept::for_spec(&spec)),
        };
        let mut state = WindowState::new(id, spec, shown);
        if let Some(wire) = &self.x11 {
            state.scale = wire.scale;
        }
        self.windows.push(state);
        Ok(id)
    }

    /// Closes `window` at the end of the loop turn (ending the process on the last window).
    /// Immediately blocks new targets/leases and marks existing ones closing so GPU presenters stop
    /// at their next frame.
    pub fn close(&mut self, window: WindowId) {
        self.carry.cancel_completions(window);
        if let Some(state) = self.state_mut(window) {
            state.begin_close();
        }
    }

    pub fn exit(&mut self) {
        self.carry.cancel_all_completions();
        for state in &mut self.windows {
            state.begin_close();
        }
    }

    pub fn windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.windows.iter().map(|state| state.id)
    }

    pub fn redraw(&mut self, window: WindowId) {
        self.damage(window, Damage::Everything);
    }

    /// Schedule a draw without recording damage, so Target::take_changed stays incremental.
    pub fn advance(&mut self, window: WindowId) {
        if let Some(state) = self.state_mut(window) {
            state.due.change();
        }
    }

    pub fn redraw_all(&mut self) {
        for state in &mut self.windows {
            state.changed(Damage::Everything);
            state.due.change();
        }
    }

    /// Part of `window` changed, in its logical pixels. Its next frame
    /// repaints that part of every frame of shared memory it was not yet
    /// painted into ([`crate::frames`]).
    pub fn damage(&mut self, window: WindowId, damage: Damage) {
        if damage == Damage::Nothing {
            return;
        }
        if let Some(state) = self.state_mut(window) {
            state.changed(damage);
            state.due.change();
            state.text.asked += 1;
        }
    }

    /// Like damage, but skips re-walking the accessibility inventory for visual-only changes.
    pub fn damage_look(&mut self, window: WindowId, damage: Damage) {
        if damage == Damage::Nothing {
            return;
        }
        if let Some(state) = self.state_mut(window) {
            state.changed(damage);
            state.due.look();
            state.text.asked += 1;
        }
    }

    /// The class of work `window`'s next frame answers, for its stall record:
    /// a clock that ticked, an animation, a service that answered. Keys,
    /// pointer, configures and outputs are noted by the shell.
    pub fn note(&self, window: WindowId, trigger: FrameTrigger) {
        if let Some(state) = self.state(window) {
            state.note(trigger);
        }
    }

    pub fn note_all(&self, trigger: FrameTrigger) {
        for state in &self.windows {
            state.note(trigger);
        }
    }

    pub fn set_title(&mut self, window: WindowId, title: &str) {
        if let Some(state) = self.state_mut(window) {
            if state.title != title {
                title.clone_into(&mut state.title);
                if let Some(surface) = state.on_screen() {
                    surface.window.set_title(title.to_owned());
                }
                if let Shown::X11(surface) = &state.shown {
                    if let Err(error) = surface.window.set_title(title) {
                        eprintln!("X11: cannot name a window: {error}");
                        state.closing = true;
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn title(&self, window: WindowId) -> Option<&str> {
        self.state(window).map(|state| state.title.as_str())
    }

    /// The smallest `window` may be made, in logical pixels.
    pub fn set_minimum(&mut self, window: WindowId, width: u32, height: u32) {
        if let Some(state) = self.state_mut(window) {
            if state.minimum != Some((width, height)) {
                state.minimum = Some((width, height));
                if let Some(surface) = state.on_screen() {
                    surface.window.set_min_size(Some((width, height)));
                    surface.window.commit();
                }
                if let Shown::X11(surface) = &state.shown {
                    if let Err(error) = surface.window.set_minimum((
                        width.saturating_mul(state.scale as u32),
                        height.saturating_mul(state.scale as u32),
                    )) {
                        eprintln!("X11: cannot set window size hints: {error}");
                        state.closing = true;
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn minimum(&self, window: WindowId) -> Option<(u32, u32)> {
        self.state(window).and_then(|state| state.minimum)
    }

    pub fn set_maximized(&mut self, window: WindowId, maximized: bool) {
        let mut flush = false;
        if let Some(state) = self.state_mut(window) {
            if state.closing {
                return;
            }
            if state.configured {
                if state.maximized == maximized {
                    return;
                }
            } else if state.initial_maximized == maximized {
                return;
            } else {
                state.initial_maximized = maximized;
            }
            match &mut state.shown {
                Shown::Surface(surface) => {
                    if maximized {
                        surface.window.set_maximized();
                    } else {
                        surface.window.unset_maximized();
                    }
                    flush = true;
                }
                Shown::X11(surface) => {
                    if let Err(error) = surface.window.set_maximized(maximized) {
                        eprintln!("X11: cannot change window maximization: {error}");
                        state.closing = true;
                    }
                }
                Shown::Kept(kept) => {
                    state.maximized = maximized;
                    #[cfg(any(test, feature = "test-support"))]
                    kept.maximize_requests.push(maximized);
                    #[cfg(not(any(test, feature = "test-support")))]
                    let _ = kept;
                }
            }
        }
        if flush {
            if let Some(wire) = self.wire.as_deref() {
                let _ = wire.connection.flush();
            }
        }
    }

    /// Whether the compositor last told `window` that it is maximized.
    #[must_use]
    pub fn maximized(&self, window: WindowId) -> bool {
        self.state(window).is_some_and(|state| state.maximized)
    }

    /// Draw `window` at most once per frame the compositor shows, or as soon
    /// as it changes ([`Window::paced`]).
    pub fn set_paced(&mut self, window: WindowId, paced: bool) {
        if let Some(state) = self.state_mut(window) {
            state.paced = paced;
        }
    }

    /// `window`'s logical size.
    #[must_use]
    pub fn size(&self, window: WindowId) -> (i32, i32) {
        self.state(window).map_or((1, 1), |state| state.size)
    }

    #[must_use]
    pub fn scale(&self, window: WindowId) -> i32 {
        self.state(window).map_or(1, |state| state.scale)
    }

    #[must_use]
    pub fn configured(&self, window: WindowId) -> bool {
        self.state(window).is_some_and(|state| state.configured)
    }

    #[must_use]
    pub fn surface(&self, window: WindowId) -> Option<&WlSurface> {
        self.state(window).and_then(WindowState::surface)
    }

    /// Owned native resources for a GPU presenter on either window system:
    /// the window itself ([`Desk::native_lease`]), so its surface outlives
    /// every target made of it. Nothing once the window is closing.
    pub fn target(&self, window: WindowId) -> Option<WindowTarget> {
        self.native_lease(window).map(WindowTarget::from)
    }

    /// Keeps the native surface alive across turns/threads (e.g. GPU presenters) while closing
    /// hides the window off-screen. Returns `None` for closing, test, or terminal-shutdown windows.
    #[must_use]
    pub fn native_lease(&self, window: WindowId) -> Option<WindowLease> {
        if self.terminal {
            return None;
        }
        let state = self.state(window).filter(|state| !state.closing)?;
        match &state.shown {
            Shown::Surface(surface) => WindowLease::wayland(self.connection()?, &surface.window),
            Shown::X11(surface) => Some(WindowLease::x11(surface.window.clone())),
            Shown::Kept(_) => None,
        }
    }

    #[must_use]
    pub const fn keyboard_focus(&self) -> Option<WindowId> {
        self.focus
    }

    #[must_use]
    pub fn now(&self) -> Instant {
        match self.clock {
            // An app the footage recorder started reads its clock here.
            Clock::Machine => seeddesk_ui::clock::behaviour(),
            #[cfg(any(test, feature = "test-support"))]
            Clock::Stepped { now, .. } => now,
        }
    }

    /// Wall-clock `SystemTime`: machine time on a display, or the test's configured epoch advanced
    /// with its stepped clock.
    #[must_use]
    pub fn wall(&self) -> SystemTime {
        match self.clock {
            Clock::Machine => {
                #[cfg(feature = "footage")]
                if let Some(wall) = crate::footage::wall() {
                    return wall;
                }
                SystemTime::now()
            }
            #[cfg(any(test, feature = "test-support"))]
            Clock::Stepped { wall, .. } => wall,
        }
    }

    #[must_use]
    pub fn connection(&self) -> Option<&Connection> {
        self.wire.as_deref().map(|wire| &wire.connection)
    }

    /// Shared Wayland event queue for custom protocol objects using app-owned user data
    /// implementing `smithay_client_toolkit::dispatch2::Dispatch2` (`None` without a compositor).
    #[must_use]
    pub fn queue(&self) -> Option<&QueueHandle<Shell<A>>> {
        self.wire.as_deref().map(|wire| &wire.queue)
    }

    #[must_use]
    pub const fn handle(&self) -> &LoopHandle<'static, Shell<A>> {
        &self.handle
    }

    /// The text fields' input, for a window that routes them itself, and
    /// for answering an embedded file panel's clipboard.
    pub fn fields(&mut self) -> &mut Input {
        &mut self.input
    }

    pub fn clipboard(&mut self) -> &mut Clipboard {
        &mut self.input.clipboard
    }

    #[must_use]
    pub const fn appearance(&self) -> &appearance::Client {
        &self.appearance
    }

    /// Forward a rich contact/tool's control action through the ordinary
    /// fields and application pointer route after its callback returns. Use
    /// only from a claimed touch/tablet callback; drawing samples stay rich.
    pub fn forward_pointer(&mut self, window: WindowId, event: PointerEvent) {
        if self.forwarding_window == Some(window)
            && self.state(window).is_some()
            && self.forwarded_pointers.len() < 64
            && event.position.0.is_finite()
            && event.position.1.is_finite()
        {
            self.forwarded_pointers
                .push(seeddesk_app_ui::contact::Pointer {
                    target: window,
                    position: event.position,
                    kind: event.kind,
                });
        }
    }

    #[must_use]
    pub const fn modifiers(&self) -> TextFieldModifiers {
        keys::modifiers(self.modifiers)
    }

    /// Whether an ordinary pointer/touch adapter already holds the primary
    /// button. A rich tool can use this to avoid taking another control's press.
    pub fn primary_button_pressed(&self) -> bool {
        self.press_serial.is_some()
    }

    /// Whether another ordinary mouse/contact navigation gesture is held.
    /// Rich applications arbitrate their own tool identity against this state.
    pub fn pointer_input_occupied(&self) -> bool {
        !self.pointer_buttons.is_empty()
            || !self.contact_buttons.is_empty()
            || self.press_serial.is_some()
            || self.touches.owns_pointer()
            || self.rich_touch_owner.is_some()
            || self.tablets.owns_pointer()
    }

    /// Whether this rich tool owns the accepted tip/barrel gesture. Proximity
    /// alone owns no controls; a gesture rejected by another owner stays rejected.
    pub fn tablet_tool_owns_input(&self, tool: TabletToolId) -> bool {
        self.tablets.rich.owns(tool)
    }

    /// Whether this tool's physical gesture was rejected by another input
    /// owner. A rich callback still receives its original events, but must
    /// not start drawing or controls until every rejected hold has ended.
    pub fn tablet_tool_input_suppressed(&self, tool: TabletToolId) -> bool {
        self.tablets.rich.suppressed(tool)
    }

    /// The serial of the last key or button, which a copy names.
    #[must_use]
    pub const fn serial(&self) -> u32 {
        self.serial
    }

    /// Requests an xdg-activation launch token for `app_id` from the last key/button press in
    /// `window` (`None` without a seat or activation global). Poll for completion on a subsequent
    /// loop turn.
    pub fn activation_token(
        &mut self,
        window: WindowId,
        app_id: Option<&str>,
    ) -> Option<PendingActivationToken> {
        let surface = self.surface(window)?.clone();
        let pressed = self.pressed;
        let wire = self.wire.as_deref_mut()?;
        let seat = wire.seat.clone()?;
        let pending =
            wire.activation
                .token_for_input(&wire.queue, &seat, &surface, pressed, app_id)?;
        // Flush immediately so token requests inside events don't wait for the next loop sleep.
        let _ = wire.connection.flush();
        Some(pending)
    }

    /// Redeem a supplied standard activation token on exactly this window.
    /// No token is created and no focus is changed locally. The compositor
    /// decides whether the capability is still valid for this surface.
    pub fn activate_with_token(&mut self, window: WindowId, token: &str) -> bool {
        let Some(surface) = self.surface(window).cloned() else {
            return false;
        };
        let Some(wire) = self.wire.as_deref_mut() else {
            return false;
        };
        let sent = wire.activation.activate_window_with_token(&surface, token);
        if sent {
            let _ = wire.connection.flush();
        }
        sent
    }

    /// Locks the pointer over `window` and routes relative motion to
    /// [`Application::pointer_turned`] until [`Desk::release_pointer`]. Returns `false` if
    /// unsupported, requiring fallback to pointer position.
    pub fn hold_pointer(&mut self, window: WindowId) -> bool {
        if self.x11.is_some() {
            let native = self.state(window).and_then(|state| match &state.shown {
                Shown::X11(surface) => Some(surface.window.id),
                _ => None,
            });
            return native.is_some_and(|native| {
                self.x11
                    .as_mut()
                    .is_some_and(|wire| wire.hold(window, native))
            });
        }
        let Some(surface) = self.surface(window).cloned() else {
            return false;
        };
        let Some(wire) = self.wire.as_deref_mut() else {
            return false;
        };
        if wire.held.is_some() {
            return true;
        }
        let Some(pointer) = wire.cursor.pointer().cloned() else {
            return false;
        };
        if wire.relative_pointer.is_none() {
            wire.relative_pointer = wire
                .relative
                .get_relative_pointer(&pointer, &wire.queue)
                .ok();
        }
        if wire.relative_pointer.is_none() {
            return false;
        }
        match wire.constraints.lock_pointer(
            &surface,
            &pointer,
            None,
            Lifetime::Persistent,
            &wire.queue,
        ) {
            Ok(lock) => {
                wire.held = Some(Held { window, lock });
                true
            }
            Err(_) => false,
        }
    }

    pub fn release_pointer(&mut self) {
        if let Some(wire) = self.x11.as_mut() {
            wire.release();
        }
        if let Some(held) = self.wire.as_deref_mut().and_then(|wire| wire.held.take()) {
            held.lock.destroy();
        }
    }

    /// Whether the pointer is held, or asked to be.
    #[must_use]
    pub fn pointer_is_held(&self) -> bool {
        self.wire.as_deref().is_some_and(|wire| wire.held.is_some())
            || self.x11.as_ref().is_some_and(|wire| wire.held.is_some())
    }

    fn held_window(&self) -> Option<WindowId> {
        if let Some((window, _)) = self.x11.as_ref().and_then(|wire| wire.held) {
            return Some(window);
        }
        self.wire
            .as_deref()
            .and_then(|wire| wire.held.as_ref())
            .map(|held| held.window)
    }

    /// Ask for a pointer shape outside any pointer event: when what the
    /// pointer should look like changed without the pointer doing anything.
    pub fn show_cursor(&mut self, shape: CursorShape) {
        self.shape = shape;
        if let Some(wire) = self.wire.as_deref_mut() {
            wire.cursor.show(shape);
        }
        if let Some(wire) = self.x11.as_ref() {
            for state in &self.windows {
                if let Shown::X11(surface) = &state.shown {
                    wire.cursor(surface.window.id, shape);
                }
            }
        }
    }

    #[must_use]
    pub const fn cursor_shape(&self) -> CursorShape {
        self.shape
    }

    pub fn inhibit_idle(&mut self, window: WindowId, inhibit: bool) {
        if let Some(wire) = &mut self.x11 {
            wire.inhibit_idle(window, inhibit);
            return;
        }
        let Some((manager, queue)) = self
            .wire
            .as_deref()
            .map(|wire| (wire.idle.clone(), wire.queue.clone()))
        else {
            return;
        };
        let Some(surface) = self.state_mut(window).and_then(WindowState::on_screen_mut) else {
            return;
        };
        if inhibit == surface.inhibitor.is_some() {
            return;
        }
        if let Some(inhibitor) = surface.inhibitor.take() {
            inhibitor.destroy();
        } else if let Some(manager) = manager {
            surface.inhibitor =
                Some(manager.create_inhibitor(surface.surface(), &queue, wayland::IdleData));
        }
    }

    /// Marks `window` as showing a host decision card (kept clear of theme overlays starting next
    /// frame). Only trusted by the desktop when sent by Mutator or SeedDesk Settings.
    pub fn declare_host_card(&mut self, window: WindowId, shown: bool) {
        if let Some(state) = self.state_mut(window) {
            state.declared_card = shown;
        }
    }

    /// The decision in the last submitted frame, including while a selection
    /// holds that frame or a replacement buffer is unavailable.
    #[must_use]
    pub fn submitted_host_card(&self, window: WindowId) -> Option<u32> {
        self.state(window).and_then(|state| state.submitted_card)
    }

    pub(crate) fn card_appearance(&self, window: WindowId) -> Option<appearance::TrustedSurface> {
        self.submitted_host_card(window)
            .map(|_| appearance::TrustedSurface::enter())
    }

    /// Carry `drag` out of `window`, from the press the pointer is holding.
    /// False when no press is held, a drag is already under way, or the seat
    /// has no data device; [`Application::drag_ended`] says how it ended.
    pub fn start_drag(&mut self, window: WindowId, drag: Drag) -> bool {
        if let Some(wire) = self.x11.as_mut() {
            if self.press_serial.is_none() || wire.held.is_some() {
                return false;
            }
            return wire.drag.ask(window, drag);
        }
        if self.press_serial.is_none() || self.state(window).is_none() || !self.carry.can_carry() {
            return false;
        }
        self.carry.ask(window, drag);
        true
    }

    /// End the drag this window carries without waiting for the compositor.
    pub fn end_drag(&mut self) {
        if let Some(wire) = self.x11.as_mut() {
            wire.drag.cancel();
        }
        self.carry.end_carrying();
    }

    #[must_use]
    pub fn carrying(&self) -> bool {
        self.carry.carrying() || self.x11.as_ref().is_some_and(|wire| wire.drag.carrying())
    }

    /// Associates `window` with another launch's [`Loan`](crate::hosted_content::Loan) token (or
    /// clears it) so keyboard focus attributes work to that launch. Safe to call every turn; only
    /// changes are sent.
    pub fn show_hosted_content(&mut self, window: WindowId, token: Option<&str>) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        let state = &mut self.windows[index];
        if state.hosted_content.as_deref() == token {
            return;
        }
        state.hosted_content = token.map(str::to_owned);
        if let (Some(manager), Some(surface)) = (
            self.wire.as_deref().and_then(|wire| wire.hosted.as_ref()),
            self.windows[index].surface(),
        ) {
            manager.show(surface, token.map(str::to_owned));
        }
    }

    /// Returns `WidgetInspectorManager` if its protocol version is at least `version`. Errors with
    /// [`Unoffered::NotSeedDesk`] if absent/headless or [`Unoffered::OlderSeedDesk`] if too old.
    pub fn inspector_from(&self, version: u32) -> Result<&WidgetInspectorManager, Unoffered> {
        match self
            .wire
            .as_deref()
            .and_then(|wire| wire.inspector.as_ref())
        {
            None => Err(Unoffered::NotSeedDesk),
            Some(manager) if manager.version() < version => Err(Unoffered::OlderSeedDesk),
            Some(manager) => Ok(manager),
        }
    }

    /// The protocol edition `window`'s inspector speaks: from the second,
    /// one answer may come in several parts. A test window answers the
    /// latest, as SeedDesk does.
    #[must_use]
    pub fn inspector_version(&self, window: WindowId) -> u32 {
        match self.state(window).map(|state| &state.shown) {
            Some(Shown::Surface(surface)) => surface.inspector.as_ref().map_or(0, Proxy::version),
            Some(Shown::Kept(_)) => wayland::INSPECTOR_VERSION,
            None | Some(Shown::X11(_)) => 0,
        }
    }
}

impl<A: Application> Wire<A> {
    fn surface_for(
        &mut self,
        id: WindowId,
        spec: &Window,
        component: SeedDeskComponent,
    ) -> Surface {
        let surface = self.compositor.create_surface(&self.queue);
        let window = self
            .xdg
            .create_window(surface, WindowDecorations::RequestServer, &self.queue);
        let inspector = self.inspector.as_ref().map(|manager| {
            manager.inspect_surface(window.wl_surface(), &self.queue, wayland::InspectorData(id))
        });
        window.set_title(spec.title.clone());
        // SeedDesk recovers the app's catalog entry from its app ID alone, so
        // this one string is what makes the window the desktop's app rather
        // than an unnamed Wayland client.
        window.set_app_id(component.id());
        window.set_min_size(spec.minimum);
        if spec.maximized {
            window.set_maximized();
        }
        window.commit();
        // The launch token is redeemed on the first window that maps, and
        // only once.
        self.activation
            .activate_window_from_environment(window.wl_surface());
        let input_marker = self
            .host_card
            .as_ref()
            .filter(|manager| manager.version() >= 2)
            .map(|manager| {
                let manager = manager.clone();
                let surface = window.wl_surface().clone();
                std::sync::Arc::new(move |shown: bool| {
                    manager.set_sensitive_input(&surface, u32::from(shown));
                }) as crate::shown_text::InputMarker
            });
        Surface {
            window,
            inspector,
            inhibitor: None,
            host_card: None,
            input_marker,
            pool: None,
            frames: Frames::new(|slot: &Slot| slot.has_active_buffers()),
            monitor: FrameMonitor::new(component, crate::widget::build_id()),
            buffer_scale: BufferScale::new(),
        }
    }
}

fn shortest(waits: impl IntoIterator<Item = Option<Duration>>) -> Option<Duration> {
    waits.into_iter().flatten().min()
}

/// Opens `first` and runs the loop until the last window closes; pass
/// `seeddesk_app_ui::this_application!()` for `component` (used for app ID and stall records).
/// `make` runs after `first` exists so fonts, presenters, and loop sources can bind; fails if
/// Wayland, appearance, or `make` fail.
pub fn run<A: Application>(
    component: SeedDeskComponent,
    first: Window,
    make: impl FnOnce(&mut Desk<A>, WindowId) -> Result<A, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    crate::regional::initialize();
    if std::env::var_os(crate::dbus::SESSION_BUS_ADDRESS).is_none()
        && crate::private_bus::enter(component.id()).is_err()
    {
        eprintln!("Screen-reader access is unavailable: this application has no session bus.");
    }
    // Read appearance before the first layout so the first frame uses the configured text size.
    // Changes wake the loop via `appearance_ping` instead of polling.
    let (appearance_ping, appearance_changed) = calloop::ping::make_ping()?;
    let appearance = appearance::Client::notifying(
        appearance::Store::for_session()?,
        std::sync::Arc::new(move || appearance_ping.ping()),
    )?;

    if x11::selected() {
        return x11::run(component, first, make, appearance, appearance_changed);
    }

    let connection = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init::<Shell<A>>(&connection)?;
    if x11::instead_of_wayland(&globals) {
        drop((globals, queue, connection));
        return x11::run(component, first, make, appearance, appearance_changed);
    }
    let handle = queue.handle();
    let event_loop: EventLoop<'static, Shell<A>> = EventLoop::try_new()?;

    let compositor = CompositorState::bind(&globals, &handle)?;
    let xdg = XdgShell::bind(&globals, &handle)?;
    let shm = Shm::bind(&globals, &handle)?;
    let cursor = ButtonCursor::bind(&globals, &handle)?;
    let activation = Activation::bind(&globals, &handle);
    // Optional, so a window still opens on a compositor that is not
    // SeedDesk; SeedDesk always offers it.
    let inspector = globals
        .bind::<WidgetInspectorManager, _, _>(
            &handle,
            1..=wayland::INSPECTOR_VERSION,
            wayland::ManagerData,
        )
        .ok();
    let idle = globals
        .bind::<ZwpIdleInhibitManagerV1, _, _>(&handle, 1..=1, wayland::IdleData)
        .ok();
    let host_card = globals
        .bind::<HostCardManager, _, _>(&handle, 1..=2, wayland::HostCardData)
        .ok();
    let exporter = globals
        .bind::<ZxdgExporterV2, _, _>(&handle, 1..=1, wayland::ExporterData)
        .ok();
    let hosted = globals
        .bind::<HostedContentManager, _, _>(&handle, 1..=1, wayland::HostedContentData)
        .ok();
    let input = Input::new(Clipboard::bind(&globals, &handle));
    let text_input = TextInput::bind(&globals, &handle);
    let data = DataDeviceManagerState::bind(&globals, &handle).ok();

    let wire = Wire {
        connection: connection.clone(),
        queue: handle.clone(),
        compositor,
        xdg,
        shm,
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &handle),
        outputs: OutputState::new(&globals, &handle),
        activation,
        inspector,
        hosted,
        relative: RelativePointerState::bind(&globals, &handle),
        constraints: PointerConstraintsState::bind(&globals, &handle),
        idle,
        host_card,
        exporter,
        cursor,
        seat: None,
        keyboard: None,
        touch: None,
        relative_pointer: None,
        gestures: gestures::Gestures::bind(&globals, &handle),
        held: None,
        #[cfg(feature = "footage")]
        footage: footage::bind(&globals, &handle)?,
    };
    let mut desk = Desk::new(
        Some(Box::new(wire)),
        event_loop.handle(),
        component,
        Clock::Machine,
        appearance,
        input,
        carry::Carry::new(data),
    );
    desk.tablets.bind(&globals, &handle);
    desk.text_input = text_input;
    let window = desk.open(first)?;
    let app = make(&mut desk, window)?;
    if let Err(error) = WaylandSource::new(connection, queue).insert(desk.handle.clone()) {
        wind_down(app, desk);
        return Err(error.error.into());
    }

    finish_loop(component, desk, app, event_loop, appearance_changed)
}

fn finish_loop<A: Application>(
    component: SeedDeskComponent,
    desk: Desk<A>,
    app: A,
    event_loop: EventLoop<'static, Shell<A>>,
    appearance_changed: calloop::ping::PingSource,
) -> Result<(), Box<dyn Error>> {
    let mut regional = crate::regional::Session::on_loop(desk.now(), &desk.handle);
    let mut shell = Shell { app, desk };
    // Every turn takes in what the reader has; waking is all this does.
    if let Err(error) = shell
        .desk
        .handle
        .insert_source(appearance_changed, |(), (), _| {})
    {
        let Shell { app, desk } = shell;
        wind_down(app, desk);
        return Err(error.error.into());
    }
    let (accessibility_wake, accessibility_calls) = calloop::channel::channel();
    if let Err(error) = shell
        .desk
        .handle
        .insert_source(accessibility_calls, |_, _, _| {})
    {
        let Shell { app, desk } = shell;
        wind_down(app, desk);
        return Err(error.error.into());
    }
    let accessibility = crate::accessibility::Session::start(component.id(), accessibility_wake);
    let outcome = shell.turn_until_closed(event_loop, &mut regional, &accessibility);
    finish_application(shell, accessibility);
    drop(regional);
    seeddesk_app_storage::drains::finish_drains();
    outcome
}

fn finish_application<A: Application>(
    mut shell: Shell<A>,
    accessibility: crate::accessibility::Session,
) {
    accessibility.stop();
    shell.desk.carry.cancel_all_completions();
    // However the loop ended, every window is closing from here: no target
    // or lease of one is handed out, every one already out sees it closing,
    // and the app opens no window while it winds down.
    shell.desk.begin_terminal_close();
    for index in 0..shell.desk.windows.len() {
        let window = shell.desk.windows[index].id;
        shell.observe_pointer_target(window, false, 0);
    }
    shell.app.closing(&mut shell.desk);
    let Shell { app, desk } = shell;
    wind_down(app, desk);
    drop(accessibility);
}

/// Drop app before desk so surfaces outlive GPU presenters; retire roles before dropping desk so
/// worker leases keep surfaces without keeping windows mapped.
fn wind_down<A: Application>(app: A, mut desk: Desk<A>) {
    desk.begin_terminal_close();
    drop(app);
    for index in 0..desk.windows.len() {
        desk.retire_roles(index);
    }
    drop(desk);
}

impl<A: Application> Shell<A> {
    fn regional_changed(&mut self, changed: bool) {
        if changed {
            self.app.appearance_changed(&mut self.desk, true);
            self.desk.redraw_all();
        }
    }
    fn turn_until_closed(
        &mut self,
        mut event_loop: EventLoop<'static, Shell<A>>,
        regional: &mut crate::regional::Session,
        accessibility: &crate::accessibility::Session,
    ) -> Result<(), Box<dyn Error>> {
        accessibility::refresh(self, accessibility);
        // A long text field line laid out in the background is painted the
        // moment it is ready, in whichever window shows it.
        let (laid_out, ready) = calloop::ping::make_ping()?;
        self.desk
            .handle
            .insert_source(ready, |(), (), shell: &mut Self| shell.desk.redraw_all())
            .map_err(|error| error.error)?;
        let _laid_out = crate::field_input::wake_with(move || laid_out.ping());
        // Work held off the loop for the footage recorder wakes it when it
        // ends, so the loop can answer the time it was holding back.
        #[cfg(feature = "footage")]
        {
            let (held, released) = calloop::ping::make_ping()?;
            self.desk
                .handle
                .insert_source(released, |(), (), _: &mut Self| {})
                .map_err(|error| error.error)?;
            crate::footage::wake_with(move || held.ping());
        }
        loop {
            self.dispatch_x11()?;
            self.settle_startup_state();
            self.follow_appearance(self.may_draw());
            self.adopt_refresh();
            let started = self.desk.now();
            let changed = regional.poll(started);
            self.regional_changed(changed);
            let wait = shortest([
                regional.next_wait(started),
                self.desk.input.wait_at(started),
                self.desk
                    .windows
                    .iter()
                    .filter_map(|s| s.commands.wait(started))
                    .min(),
                self.app.wait(started),
                crate::motion::wait(started),
                self.desk.repeat.timeout(started),
                self.desk
                    .appearance
                    .deadline()
                    .map(|at| at.saturating_duration_since(started)),
                self.x11_wait(started),
                (self.may_draw() && self.drawable_now()).then_some(Duration::ZERO),
                self.desk
                    .windows
                    .iter()
                    .filter_map(|state| state.drawing_wait(started))
                    .min(),
            ]);
            #[cfg(feature = "footage")]
            let wait = self.footage_wait(wait);
            event_loop.dispatch(wait, self)?;
            #[cfg(feature = "footage")]
            if crate::footage::running() {
                crate::footage::await_work();
            }
            self.dispatch_x11()?;
            for event in self.desk.repeat.take_due(started) {
                self.key_pressed(&event, true);
            }
            accessibility::dispatch(self, accessibility);
            let closed = self.settle();
            crate::about::dispatch_pending();
            if closed {
                return Ok(());
            }
            accessibility::refresh(self, accessibility);
            if self.may_draw() {
                self.draw_due();
                #[cfg(feature = "footage")]
                self.footage_drew();
            }
            self.sync_target_geometry();
            self.sync_pointer_assistance();
        }
    }

    /// Recomputes animation step rate each turn from the fastest display any window is on
    /// ([`crate::animation::frame`]), since window moves and mode changes arrive as ordinary
    /// events.
    fn adopt_refresh(&self) {
        seeddesk_ui::appearance::motion::adopt_refresh(
            self.desk
                .windows
                .iter()
                .filter_map(WindowState::refresh_millihertz)
                .max(),
        );
    }

    /// Gate on may_draw so footage recorder wakes don't apply theme updates mid-theme.
    fn follow_appearance(&mut self, may_draw: bool) {
        if may_draw {
            self.read_appearance(appearance::Client::poll);
        }
    }

    fn read_appearance(&mut self, read: fn(&mut appearance::Client, Instant) -> bool) {
        let now = self.desk.now();
        if read(&mut self.desk.appearance, now) {
            let layout = self.desk.appearance.layout_changed();
            self.app.appearance_changed(&mut self.desk, layout);
            self.desk.redraw_all();
        }
    }

    fn settle(&mut self) -> bool {
        self.desk.input.set_window_routed(!A::ROUTES_ITS_OWN_FIELDS);
        self.settle_fields();
        self.carry_out_drag();
        let now = self.desk.now();
        for state in &mut self.desk.windows {
            if state.commands.tick(now) {
                state.due.change();
                state.changed(Damage::Everything);
            }
            for area in crate::motion::due(state.id, now) {
                state.due.change();
                state.changed(Damage::Area(area));
            }
        }
        self.app.poll(&mut self.desk, now);
        self.report_layout_failures();
        self.release_fences();
        self.refresh_host_cards();
        self.sync_text_input();
        if self.desk.wire.is_some() {
            crate::about::dispatch_pending();
        }
        self.carry_out_drag();
        self.close_windows()
    }

    /// A key or close request released after the app's poll can replace a
    /// page. Discard menus measured for the old controls before painting.
    fn refresh_host_cards(&mut self) {
        let mut restore_focus = None;
        for state in &mut self.desk.windows {
            if state.closing {
                continue;
            }
            let decision = self
                .app
                .host_card(state.id)
                .or(state.declared_card.then_some(0));
            if state.requested_card == decision {
                continue;
            }
            state.requested_card = decision;
            state.text.copy_menu = None;
            state.commands.dismiss_help();
            if state.commands.mode.is_some() {
                state.commands.close();
                if self.desk.focus == Some(state.id) {
                    restore_focus = Some(state.id);
                }
            }
            state.changed(Damage::Everything);
            state.due.change();
        }
        if let Some(window) = restore_focus {
            self.app.keyboard_focus(&mut self.desk, window, true);
        }
    }

    /// Whether the loop may draw at all this turn: an app on the footage
    /// recorder's clock draws once for each time it is told.
    fn may_draw(&self) -> bool {
        #[cfg(feature = "footage")]
        return self.footage_may_draw();
        #[cfg(not(feature = "footage"))]
        true
    }

    /// Whether a window is due and may be drawn right away, which the loop
    /// does not wait for.
    fn drawable_now(&self) -> bool {
        self.desk
            .windows
            .iter()
            .any(|state| state.can_draw(self.desk.now()) && !state.starved)
    }

    fn key_pressed(&mut self, event: &KeyEvent, repeat: bool) {
        let Some(window) = self.desk.key_window() else {
            return;
        };
        let held = || fence::Held::Key {
            event: event.clone(),
            repeat,
        };
        self.desk.input.set_window_routed(!A::ROUTES_ITS_OWN_FIELDS);
        if !self.fence_admits(window, held) {
            self.desk.delivering = (!repeat).then_some(self.desk.pressed);
            self.key_in(window, event, repeat, self.desk.command_keysym(event));
            self.desk.delivering = None;
            self.note_field_wait(window, held);
        }
    }

    fn key_of<'e>(&self, event: &'e KeyEvent, repeat: bool, command: Option<u32>) -> Key<'e> {
        Key {
            event,
            command,
            modifiers: keys::modifiers(self.desk.modifiers),
            seat: self.desk.modifiers,
            repeat,
        }
    }

    fn key_in(&mut self, window: WindowId, event: &KeyEvent, repeat: bool, command: Option<u32>) {
        self.cancel_text_input(window);
        self.desk.note(window, FrameTrigger::Keyboard);
        if self
            .desk
            .state_mut(window)
            .is_some_and(|s| s.commands.dismiss_help())
        {
            self.desk.redraw(window);
        }
        // A press aimed at the layout an appearance change has just replaced
        // is not the press the person meant.
        if appearance::settling() {
            return;
        }
        let key = self.key_of(event, repeat, command);
        if self.copy_menu_key(window, &key) || self.copy_selected_text(window, &key) {
            return;
        }
        if self.app.key_before_commands(&mut self.desk, window, &key) {
            self.desk.redraw(window);
            return;
        }
        if self.command_overlay_key(window, &key) {
            return;
        }
        if self.app.key_before_fields(&mut self.desk, window, &key) {
            return;
        }
        let typed = !A::ROUTES_ITS_OWN_FIELDS && {
            let mut fields = self.app.fields(window);
            self.desk
                .input
                .key(&mut fields, key.command_keysym(), key.utf8(), key.modifiers)
        };
        if typed && self.desk.input.new_hold_pending() {
            return;
        }
        if typed {
            self.app.typed_into_field(&mut self.desk, window);
            self.app.field_changed(&mut self.desk, window);
            self.desk.redraw(window);
        } else if self.app.key(&mut self.desk, window, &key) {
            self.desk.redraw(window);
        }
    }

    /// The command sheet owns input while it stands in front of the window.
    /// Answers whether an enabled command was dispatched; what the app's
    /// own `command` answers says only whether something changed.
    fn table_command(&mut self, window: WindowId, action: u32) -> bool {
        if let Some(c) = crate::commands::for_window(&self.app, window)
            .get(action)
            .filter(|c| c.enabled)
        {
            if let (
                Some(
                    action @ (crate::commands::WindowAction::Help
                    | crate::commands::WindowAction::About),
                ),
                Some(info),
            ) = (c.window, self.app.about())
            {
                self.desk.release_pointer();
                self.app.pointer_held(&mut self.desk, window, false);
                match action {
                    crate::commands::WindowAction::Help => crate::about::help(info),
                    crate::commands::WindowAction::About => crate::about::show(info),
                    crate::commands::WindowAction::Print => unreachable!(),
                }
                return true;
            }
            if let Some(mode) = c.opens {
                if let Some(state) = self.desk.state_mut(window) {
                    state.commands.open(mode);
                }
                self.desk.release_pointer();
                self.app.keyboard_focus(&mut self.desk, window, false);
                return true;
            }
            self.app.command(&mut self.desk, window, action);
            return true;
        }
        false
    }
    fn command_overlay_key(&mut self, window: WindowId, key: &Key<'_>) -> bool {
        let guard = self.desk.card_appearance(window);
        let table = crate::commands::for_window(&self.app, window);
        let press = key.press();
        let Some(index) = self.desk.windows.iter().position(|s| s.id == window) else {
            return false;
        };
        if self.desk.windows[index].commands.mode.is_none() {
            if !key.repeat && !table.commands.is_empty() {
                if let Some(action) = table
                    .matching(&press, key.keysym())
                    .filter(|c| {
                        c.opens.is_some()
                            || matches!(
                                c.window,
                                Some(
                                    crate::commands::WindowAction::Help
                                        | crate::commands::WindowAction::About
                                )
                            )
                    })
                    .map(|c| c.action)
                {
                    self.table_command(window, action);
                    self.desk.redraw(window);
                    return true;
                }
            }
            return false;
        }
        if key.acts() {
            let action = self.desk.windows[index].commands.key(&table, &press);
            drop(guard);
            if self.desk.windows[index].commands.mode.is_none() {
                self.app.keyboard_focus(&mut self.desk, window, true);
            }
            if let Some(action) = action {
                self.table_command(window, action);
            }
            if self.desk.windows[index].commands.mode.is_some() {
                let _appearance = self.desk.card_appearance(window);
                let overlay = &mut self.desk.windows[index].commands;
                self.desk
                    .input
                    .key(overlay, key.command_keysym(), key.utf8(), key.modifiers);
            }
        }
        self.desk.redraw(window);
        true
    }

    /// The person asked `window` to close. While its input is held, the
    /// request waits its turn behind what was typed before it.
    fn close_request(&mut self, window: WindowId) {
        if self.desk.state(window).is_none_or(|state| state.closing) {
            return;
        }
        if !self.fence_admits(window, || fence::Held::Close) {
            self.app.close_requested(&mut self.desk, window);
        }
    }

    fn key_released(&mut self, event: &KeyEvent) {
        let Some(window) = self.desk.key_window() else {
            return;
        };
        if !self.fence_admits(window, || fence::Held::KeyUp(event.clone())) {
            self.key_released_in(window, event, self.desk.command_keysym(event));
        }
    }

    fn key_released_in(&mut self, window: WindowId, event: &KeyEvent, command: Option<u32>) {
        let key = self.key_of(event, false, command);
        if self.app.key_released(&mut self.desk, window, &key) {
            self.desk.redraw(window);
        }
    }

    fn keyboard_entered(&mut self, window: WindowId, focused: bool) {
        if !focused {
            self.cancel_contacts(window);
        }
        if self.desk.focus != Some(window) || !focused {
            if let Some(old) = self.desk.focus {
                self.cancel_text_input(old);
            }
        }
        if focused {
            self.desk.focus = Some(window);
        } else if self.desk.focus == Some(window) {
            self.desk.focus = None;
        }
        if !A::ROUTES_ITS_OWN_FIELDS {
            let mut fields = self.app.fields(window);
            self.desk.input.focus(&mut fields, focused);
        }
        if self.app.keyboard_focus(&mut self.desk, window, focused) {
            self.desk.redraw(window);
        }
    }

    fn pointer_arrived(&mut self, window: WindowId, event: &PointerEvent) {
        self.note_assisted_pointer(window, event);
        if !self.mouse_arrived(window, event) {
            self.resume_mouse_hover();
            return;
        }
        let mut event = event.clone();
        seeddesk_app_ui::normalize_scroll(&mut event.kind, &mut self.desk.wheel);
        let event = &event;
        self.desk.input.set_window_routed(!A::ROUTES_ITS_OWN_FIELDS);
        if self.fence_admits(window, || fence::Held::Pointer(event.clone())) {
            return;
        }
        self.pointer_delivered_at(window, event, self.desk.now());
    }

    fn pointer_delivered_at(&mut self, window: WindowId, event: &PointerEvent, at: Instant) {
        self.desk.note(window, FrameTrigger::Pointer);
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Leave { .. } => {}
            PointerEventKind::Press { serial, button, .. } => {
                self.desk.serial = *serial;
                self.desk.pressed = *serial;
                self.desk.input.clipboard.serial(*serial);
                if *button == BTN_LEFT {
                    self.desk.press_serial = Some(*serial);
                }
            }
            PointerEventKind::Release { serial, button, .. } => {
                self.desk.serial = *serial;
                self.desk.input.clipboard.serial(*serial);
                if *button == BTN_LEFT && !self.desk.carry.carrying() {
                    self.desk.press_serial = None;
                }
            }
            PointerEventKind::Motion { .. } | PointerEventKind::Axis { .. } => {}
        }
        // A press aimed at the layout an appearance change has just
        // replaced is not the press the person meant, and neither is its
        // release.
        if appearance::pointer_input(match &event.kind {
            PointerEventKind::Press { .. } => Some(true),
            PointerEventKind::Release { .. } => Some(false),
            _ => None,
        }) {
            self.desk.delivering = presses::serial_of(&event.kind);
            self.pointer_event_at(window, event, at);
            self.desk.delivering = None;
            self.note_field_wait(window, || fence::Held::Pointer(event.clone()));
        }
        let _appearance = self.desk.card_appearance(window);
        let shape = if self
            .desk
            .state(window)
            .is_some_and(|shown| shown.commands.mode.is_some())
        {
            CursorShape::Default
        } else if let Some((shown, area)) = self.desk.state(window).and_then(|shown| {
            self.app
                .command_toolbar(window)
                .filter(|area| area.area.holds(event.position.0, event.position.1))
                .filter(|_| !shown.commands.window_holds())
                .map(|area| (shown, area))
        }) {
            shown.commands.toolbar_cursor(
                &crate::commands::for_window(&self.app, window),
                area,
                event.position.0,
                event.position.1,
            )
        } else {
            self.text_cursor(window, event.position, self.app.cursor(window))
        };
        self.desk.shape = shape;
        if let Some(wire) = self.desk.wire.as_deref_mut() {
            wire.cursor.update_shape(&event.kind, shape);
        }
        if let (Some(wire), Some(state)) = (self.desk.x11.as_ref(), self.desk.state(window)) {
            if let Shown::X11(surface) = &state.shown {
                wire.cursor(surface.window.id, shape);
            }
        }
        self.carry_out_drag();
        self.publish_pointer_target(window);
    }

    fn pointer_event(&mut self, window: WindowId, event: &PointerEvent) {
        if self.fence_admits(window, || fence::Held::Contact(event.clone())) {
            return;
        }
        self.pointer_event_at(window, event, self.desk.now());
        self.note_field_wait(window, || fence::Held::Contact(event.clone()));
    }

    /// [`Self::pointer_event`] at the moment it arrived, which tells a double
    /// press from two presses whatever kept the second waiting.
    fn pointer_event_at(&mut self, window: WindowId, event: &PointerEvent, now: Instant) {
        let previous = self.desk.input.set_event_at(Some(now));
        self.pointer_in_at(window, event, now);
        self.desk.input.set_event_at(previous);
    }

    fn pointer_in_at(&mut self, window: WindowId, event: &PointerEvent, now: Instant) {
        if matches!(event.kind, PointerEventKind::Press { .. }) {
            self.cancel_assisted_pointer(window);
            self.cancel_text_input(window);
        }
        if let Some(state) = self.desk.state_mut(window) {
            match event.kind {
                PointerEventKind::Press { .. } if state.refused.is_some() => {
                    state.fenced_release = true;
                    return;
                }
                PointerEventKind::Release { .. }
                    if state.refused.is_some() || state.fenced_release =>
                {
                    state.fenced_release = false;
                    return;
                }
                PointerEventKind::Press { .. } => state.fenced_release = false,
                _ => {}
            }
        }
        let (x, y) = event.position;
        if let Some(state) = self.desk.state_mut(window) {
            if matches!(
                event.kind,
                PointerEventKind::Leave { .. }
                    | PointerEventKind::Press { .. }
                    | PointerEventKind::Release { .. }
                    | PointerEventKind::Axis { .. }
            ) && state.commands.dismiss_help()
            {
                self.desk.redraw(window);
            }
        }
        // A button whose press went to the window is the window's until it
        // comes up, over the command toolbar and under the palette alike.
        let held = self
            .desk
            .state_mut(window)
            .is_some_and(|state| match event.kind {
                PointerEventKind::Release { button, .. } => {
                    state.commands.window_button(button, false)
                }
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    state.commands.window_holds()
                }
                PointerEventKind::Leave { .. } => {
                    state.commands.forget_window_buttons();
                    false
                }
                // Missed release recovery: clear stale window_button state on a fresh Press.
                PointerEventKind::Press { button, .. } => {
                    state.commands.window_button(button, false);
                    false
                }
                PointerEventKind::Axis { .. } => false,
            });
        let let_go = held && matches!(event.kind, PointerEventKind::Release { .. });
        if let Some(index) = self
            .desk
            .windows
            .iter()
            .position(|s| s.id == window && s.commands.mode.is_some())
            .filter(|_| !let_go)
        {
            let guard = self.desk.card_appearance(window);
            let table = crate::commands::for_window(&self.app, window);
            let state = &mut self.desk.windows[index];
            let area = crate::geom::Rect::new(0, 0, state.size.0, state.size.1);
            let shift = self.desk.modifiers.shift;
            let taken = match event.kind {
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => self
                    .desk
                    .input
                    .press_at(&mut state.commands, x, y, shift, now),
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => self.desk.input.release(&mut state.commands),
                PointerEventKind::Motion { .. } => self.desk.input.motion(&mut state.commands, x),
                _ => false,
            };
            let action = if !taken {
                match event.kind {
                    PointerEventKind::Axis { vertical, .. } => {
                        state
                            .commands
                            .wheel(&table, crate::scroll_view::Wheel::of(&vertical));
                        None
                    }
                    PointerEventKind::Press {
                        button: BTN_LEFT, ..
                    } => state.commands.pointer(&table, area, x, y, Some(true)),
                    PointerEventKind::Release {
                        button: BTN_LEFT, ..
                    } => state.commands.pointer(&table, area, x, y, Some(false)),
                    PointerEventKind::Motion { .. } => {
                        state.commands.pointer(&table, area, x, y, None)
                    }
                    _ => None,
                }
            } else {
                None
            };
            let closed = state.commands.mode.is_none();
            drop(guard);
            if closed {
                self.app.keyboard_focus(&mut self.desk, window, true);
            }
            if let Some(action) = action {
                self.table_command(window, action);
            }
            self.desk.show_cursor(CursorShape::Default);
            self.desk.redraw(window);
            return;
        }
        if !held && !matches!(event.kind, PointerEventKind::Leave { .. }) {
            let guard = self.desk.card_appearance(window);
            if let Some(area) = self.app.command_toolbar(window) {
                let table = crate::commands::for_window(&self.app, window);
                if let Some(state) = self.desk.state_mut(window) {
                    if matches!(
                        event.kind,
                        PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. }
                    ) && state
                        .commands
                        .toolbar_hover(&table, area, Some((x, y)), now)
                    {
                        state.due.change();
                        state.changed(crate::frames::Damage::Everything);
                    }
                    let pressed = match event.kind {
                        PointerEventKind::Press {
                            button: BTN_LEFT, ..
                        } => Some(true),
                        PointerEventKind::Release {
                            button: BTN_LEFT, ..
                        } => Some(false),
                        _ => None,
                    };
                    let left = state.commands.toolbar_lit();
                    let (taken, action) =
                        state.commands.toolbar_pointer(&table, area, x, y, pressed);
                    state.relit(left);
                    if taken && pressed.is_none() && state.commands.mode.is_none() {
                        // Moving over the toolbar changes which button is lit
                        // and nothing else.
                        self.desk.show_cursor(CursorShape::Default);
                        return;
                    }
                    if taken {
                        drop(guard);
                        if state.commands.mode.is_some() {
                            self.desk.release_pointer();
                            self.app.keyboard_focus(&mut self.desk, window, false);
                        }
                        if let Some(action) = action {
                            self.table_command(window, action);
                        }
                        self.desk.redraw(window);
                        self.desk.show_cursor(CursorShape::Default);
                        return;
                    }
                }
            }
        }
        if let Some(state) = self.desk.state_mut(window) {
            match event.kind {
                PointerEventKind::Leave { .. } => {
                    let left = state.commands.toolbar_lit();
                    if state.commands.pointer_left() {
                        state.due.change();
                        state.changed(Damage::Everything);
                    }
                    state.relit(left);
                }
                PointerEventKind::Press { button, .. } => {
                    state.commands.window_button(button, true);
                }
                _ => {}
            }
        }
        if self.select_text(window, event) {
            return;
        }
        let reacted = self.deliver_pointer(window, event);
        self.select_after(window, event, reacted);
    }

    /// One pointer event for the window itself: its look before the fields,
    /// the text fields, and the window with what they leave. Answers whether
    /// any of them took it or asked for a redraw.
    fn deliver_pointer(&mut self, window: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        let now = self
            .desk
            .input
            .event_at()
            .unwrap_or_else(|| self.desk.now());
        let asked = self.desk.state(window).map_or(0, |state| state.text.asked);
        if self
            .app
            .pointer_before_fields(&mut self.desk, window, event)
        {
            return true;
        }
        let shift = self.desk.modifiers.shift;
        let typed = !A::ROUTES_ITS_OWN_FIELDS && {
            let mut fields = self.app.fields(window);
            let input = &mut self.desk.input;
            match &event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    input.motion_at(&mut fields, x, y)
                }
                PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                    input.press_at(&mut fields, x, y, shift, now)
                }
                PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                    input.release(&mut fields)
                }
                PointerEventKind::Axis { vertical, .. } if !self.desk.modifiers.ctrl => {
                    let pixels = if vertical.discrete != 0 {
                        fields.text_field().map_or(0.0, |view| {
                            f64::from(vertical.discrete)
                                * f64::from(view.text.line_height(view.size))
                                * 3.0
                        })
                    } else {
                        vertical.absolute
                    };
                    input.scroll(&mut fields, x, y, pixels)
                }
                _ => false,
            }
        };
        if typed && self.desk.input.new_hold_pending() {
            return true;
        }
        if typed {
            self.app.field_changed(&mut self.desk, window);
            self.desk.redraw(window);
        } else if self.app.pointer(&mut self.desk, window, event) {
            self.desk.redraw(window);
        }
        self.desk.state(window).map_or(0, |state| state.text.asked) != asked
    }

    fn settle_fields(&mut self) {
        let Some(window) = self.desk.key_window() else {
            return;
        };
        if self
            .desk
            .fences
            .iter()
            .any(|fence| fence.window() == window)
        {
            return;
        }
        let now = self.desk.now();
        let overlay = self
            .desk
            .windows
            .iter()
            .position(|s| s.id == window && s.commands.mode.is_some());
        if let Some(index) = overlay {
            let _appearance = self.desk.card_appearance(window);
            if self
                .desk
                .input
                .poll(&mut self.desk.windows[index].commands, now)
            {
                self.desk.redraw(window);
            }
        } else if !A::ROUTES_ITS_OWN_FIELDS {
            let changed = {
                let mut fields = self.app.fields(window);
                let before = fields.text_field().map(|v| v.field.content_token());
                let changed = self.desk.input.poll(&mut fields, now);
                let committed = before != fields.text_field().map(|v| v.field.content_token());
                (changed, committed)
            };
            if changed.0 {
                if changed.1 {
                    self.app.field_changed(&mut self.desk, window);
                }
                self.desk.redraw(window);
            }
        }
        if let Some(pasted) = self.desk.input.clipboard.take_pasted() {
            self.app.pasted(&mut self.desk, pasted);
        }
        if let Some(dropped) = self.desk.input.clipboard.take_dropped() {
            // Detach this exact offer before calling application code: the
            // callback may close a window or start another transfer.
            if let Some(receipt) = self
                .take_x11_drop()
                .map(PendingDrop::X11)
                .or_else(|| self.desk.carry.take_drop().map(PendingDrop::Wayland))
            {
                let (window, action) = receipt.target();
                let arrived = dropped.is_ok();
                let target_exists = self
                    .desk
                    .windows
                    .iter()
                    .any(|state| state.id == window && !state.closing);
                let completion = DropCompletion::new(receipt, arrived);
                self.desk.carry.track_completion(&completion);
                if target_exists {
                    self.app.receive_drop_with_completion(
                        &mut self.desk,
                        window,
                        action,
                        dropped,
                        completion,
                    );
                }
                // A missing target drops/refuses the completion here.
            }
        }
    }

    /// Destroy the windows that were closed; true when that was all of them,
    /// which ends the process with the app's surfaces still standing.
    fn close_windows(&mut self) -> bool {
        if self.desk.windows.iter().all(|state| state.closing) {
            return true;
        }
        while let Some(index) = self.desk.windows.iter().position(|state| state.closing) {
            let window = self.desk.windows[index].id;
            // Mark closing before callbacks and hold owner until after window removal.
            self.desk.windows[index].begin_close();
            let owner = self.desk.windows[index]
                .on_screen()
                .map(|surface| surface.window.clone());
            self.cancel_contacts(window);
            self.desk.mouse.window_closed(window);
            self.cancel_text_input(window);
            self.observe_pointer_target(window, false, 0);
            self.app.window_closed(&mut self.desk, window);
            crate::motion::window_closed(window);
            if self.desk.held_window() == Some(window) {
                self.desk.release_pointer();
            }
            self.desk.carry.window_closed(window);
            self.x11_drag_window_closed(window);
            if let Shown::X11(surface) = &self.desk.windows[index].shown {
                let native = surface.window.id;
                if let Some(wire) = &mut self.desk.x11 {
                    wire.window_closed(window, native);
                }
            }
            if self.desk.focus == Some(window) {
                self.desk.focus = None;
                self.desk.repeat.cancel();
            }
            if self.desk.pointed == Some(window) {
                self.desk.pointed = None;
            }
            // Retire window roles before removal so remaining leases keep only the wl_surface.
            self.desk.retire_roles(index);
            self.desk.windows.remove(index);
            drop(owner);
        }
        false
    }

    /// Draw every window that is due, configured, and not waiting for the
    /// compositor to show its last frame.
    fn draw_due(&mut self) {
        crate::motion::drawing_at(self.desk.now());
        let due = self
            .desk
            .windows
            .iter()
            .filter(|state| state.can_draw(self.desk.now()))
            .map(|state| state.id)
            .collect::<Vec<_>>();
        for window in due {
            let Some(index) = self.desk.index_of(window) else {
                continue;
            };
            let due = self.desk.windows[index].due.frame();
            self.desk.windows[index].geometry.dirty |= due;
            if self.desk.windows[index].presented {
                draw::present(self, index);
            } else {
                draw::paint(self, index);
            }
        }
    }

    fn carry_out_drag(&mut self) {
        self.x11_carry_out();
        if let Some((window, drag)) = self.desk.carry.take_asked() {
            carry::start(self, window, drag);
        }
    }
}

#[cfg(test)]
mod app_calls_tests;
#[cfg(test)]
mod tests;
