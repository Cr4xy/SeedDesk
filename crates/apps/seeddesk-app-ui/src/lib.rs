//! Standard visual and pointer feedback for SeedDesk applications.

// Denied rather than forbidden for a few items: the frame-stall mark is a
// static placed in a linker section, which the lint counts as unsafe code
// although nothing dereferences anything; those items alone allow it.
#![deny(unsafe_code)]

use std::{
    env,
    sync::{Arc, Mutex},
};

/// The exact revisions that produced this executable, stamped after linking.
pub use seeddesk_app_storage::build_identity;
/// The window's clipboard: text, pictures and files copied and pasted, and
/// the bytes a drop brings in, all bounded and none of them stopping it.
pub mod clipboard;
/// A combobox's open list, highlight, keys, and placement, drawn by each app
/// in its own style.
pub mod combobox;
pub mod contact;
pub mod inventory;
pub mod native;
/// Opt-in measurement support every application's own ignored workloads
/// share. Compiled into the ordinary build and called by nothing there.
pub use seeddesk_app_storage::performance;
pub use seeddesk_app_storage::retirement;
/// Client bindings for `seeddesk-host-card-v1`, whose one client copy lives in
/// `seeddesk-protocol-clients`.
pub use seeddesk_protocol_clients::host_card as host_card_protocol;
/// `seeddesk-hosted-content-v1`, how a window says it shows content of
/// another launch.
pub use seeddesk_protocol_clients::hosted_content as hosted_content_protocol;
pub mod stall;
pub mod text_input;
pub use seeddesk_protocol_clients::delegate_text_input;
#[cfg(feature = "footage")]
pub use seeddesk_protocol_clients::footage_clock as footage_clock_protocol;
pub mod x11;
mod x11_selection;

/// Single shared client binding for `seeddesk-widget-inspector-v1.xml` (used by **Point at...** and
/// semantic UI inventory).
/// `tests/vm/test_repository_app_inventory.py` enforces that this XML matches the desktop's copy.
pub mod widget_inspector_protocol {
    #![allow(
        clippy::all,
        dead_code,
        missing_docs,
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        unsafe_code,
        unsafe_op_in_unsafe_fn,
        unused_imports,
        unused_unsafe,
        unused_variables
    )]

    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("seeddesk-widget-inspector-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("seeddesk-widget-inspector-v1.xml");
}

pub use seeddesk_ui::wheel_scroll::WheelScroll;

pub use seeddesk_ui::{hover_tint_argb, ButtonState, PointerIcon};
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    globals::GlobalData,
    reexports::{
        client::{
            globals::{BindError, GlobalList},
            protocol::{wl_pointer::WlPointer, wl_seat::WlSeat, wl_surface::WlSurface},
            Dispatch, QueueHandle,
        },
        protocols::wp::cursor_shape::v1::client::{
            wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
            wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
        },
        protocols::xdg::activation::v1::client::{
            xdg_activation_token_v1::XdgActivationTokenV1, xdg_activation_v1::XdgActivationV1,
        },
    },
    seat::{
        pointer::{
            cursor_shape::CursorShapeManager, PointerData, PointerEvent, PointerEventKind,
            PointerHandler,
        },
        SeatError, SeatState,
    },
};

/// Converts modern wheel events to detents for the existing application widgets.
/// Smooth touchpad pixels retain their original scale.
pub fn normalize_pointer_scroll(event: &PointerEvent, scroll: &mut WheelScroll) -> PointerEvent {
    let mut event = event.clone();
    normalize_scroll(&mut event.kind, scroll);
    event
}

pub fn normalize_scroll(kind: &mut PointerEventKind, scroll: &mut WheelScroll) {
    if let PointerEventKind::Axis {
        horizontal,
        vertical,
        ..
    } = kind
    {
        (horizontal.discrete, horizontal.absolute) = scroll.horizontal(
            horizontal.discrete,
            horizontal.value120,
            horizontal.absolute,
        );
        (vertical.discrete, vertical.absolute) =
            scroll.vertical(vertical.discrete, vertical.value120, vertical.absolute);
    }
}

const XDG_ACTIVATION_TOKEN_ENVIRONMENT: &str = "XDG_ACTIVATION_TOKEN";
const DESKTOP_STARTUP_ID_ENVIRONMENT: &str = "DESKTOP_STARTUP_ID";
const MAX_ACTIVATION_TOKEN_BYTES: usize = 512;

/// Bind during setup before dispatch; opening a second registry queue while dispatching can
/// deadlock on the source's read guard.
#[derive(Debug)]
pub struct Activation {
    state: Option<ActivationState>,
    launch_token: Option<String>,
}

impl Activation {
    /// Binds the optional global and immediately removes both standard launch
    /// variables from this process. The credential remains only in this
    /// bounded object until the first surface consumes it.
    pub fn bind<State>(globals: &GlobalList, queue: &QueueHandle<State>) -> Self
    where
        State: Dispatch<XdgActivationV1, GlobalData> + 'static,
    {
        let launch_token = env::var(XDG_ACTIVATION_TOKEN_ENVIRONMENT)
            .ok()
            .filter(|token| valid_activation_token(token));
        env::remove_var(XDG_ACTIVATION_TOKEN_ENVIRONMENT);
        env::remove_var(DESKTOP_STARTUP_ID_ENVIRONMENT);
        Self {
            state: ActivationState::bind(globals, queue).ok(),
            launch_token,
        }
    }

    /// Redeems the launch token on the first mapped window; call immediately after the first
    /// `wl_surface.commit`.
    /// Failure is intentionally quiet: the window still opens under ordinary background-window
    /// policy.
    pub fn activate_window_from_environment(&mut self, surface: &WlSurface) {
        let Some(token) = self.launch_token.take() else {
            return;
        };
        if let Some(state) = &self.state {
            state.activate::<()>(surface, token);
        }
    }

    /// Submit a supplied bearer token for this exact surface. Shape validation
    /// grants nothing; the compositor authenticates and consumes the token.
    pub fn activate_window_with_token(&self, surface: &WlSurface, token: &str) -> bool {
        if !valid_activation_token(token) {
            return false;
        }
        let Some(state) = &self.state else {
            return false;
        };
        state.activate::<()>(surface, token.to_owned());
        true
    }

    /// Requests an activation token for a physical input event; poll
    /// [`PendingActivationToken::take`] after dispatch and never block an input callback waiting
    /// for the compositor.
    /// MIME handlers normally leave `intended_app_id` unspecified.
    pub fn token_for_input<State>(
        &self,
        queue: &QueueHandle<State>,
        seat: &WlSeat,
        surface: &WlSurface,
        serial: u32,
        intended_app_id: Option<&str>,
    ) -> Option<PendingActivationToken>
    where
        State: ActivationHandler<RequestUdata = ActivationRequest>
            + Dispatch<XdgActivationTokenV1, RequestData<ActivationRequest>>
            + 'static,
    {
        let state = self.state.as_ref()?;
        let pending = PendingActivationToken::new();
        state.request_token(
            queue,
            RequestData {
                app_id: intended_app_id
                    .filter(|app_id| !app_id.is_empty())
                    .map(str::to_owned),
                seat_and_serial: Some((seat.clone(), serial)),
                surface: Some(surface.clone()),
                udata: ActivationRequest {
                    completion: Arc::clone(&pending.completion),
                },
            },
        );
        Some(pending)
    }
}

fn valid_activation_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_ACTIVATION_TOKEN_BYTES
        && !token.chars().any(char::is_control)
}

#[derive(Debug)]
enum TokenCompletion {
    Pending,
    Complete(Option<String>),
    Taken,
}

#[derive(Clone, Debug)]
pub struct PendingActivationToken {
    completion: Arc<Mutex<TokenCompletion>>,
}

impl PendingActivationToken {
    fn new() -> Self {
        Self {
            completion: Arc::new(Mutex::new(TokenCompletion::Pending)),
        }
    }

    /// A request the compositor never answers: what a test holds in place of
    /// one that was asked for, to prove what waits for an answer gives up.
    #[must_use]
    pub fn unanswered() -> Self {
        Self::new()
    }

    /// Takes a completed request at most once: `None` is pending, `Some(None)` is an unusable reply
    /// (launch without credential), and `Some(Some(token))` is the single-use credential.
    pub fn take(&self) -> Option<Option<String>> {
        let mut completion = self
            .completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match std::mem::replace(&mut *completion, TokenCompletion::Taken) {
            TokenCompletion::Pending => {
                *completion = TokenCompletion::Pending;
                None
            }
            TokenCompletion::Complete(token) => Some(token),
            TokenCompletion::Taken => None,
        }
    }
}

#[derive(Debug)]
pub struct ActivationRequest {
    completion: Arc<Mutex<TokenCompletion>>,
}

impl ActivationRequest {
    #[doc(hidden)]
    pub fn complete(&self, token: String) {
        let mut completion = self
            .completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*completion, TokenCompletion::Pending) {
            *completion =
                TokenCompletion::Complete(valid_activation_token(&token).then_some(token));
        }
    }
}

/// Handles standard xdg-activation replies alongside SCTK's `delegate_dispatch2!`.
/// Token replies complete their request handle directly, so each frontend only
/// needs to retain and poll that handle after dispatch.
#[macro_export]
macro_rules! delegate_activation {
    ($state:ty) => {
        impl smithay_client_toolkit::activation::ActivationHandler for $state {
            type RequestUdata = $crate::ActivationRequest;

            fn new_token(
                &mut self,
                token: String,
                data: &smithay_client_toolkit::activation::RequestData<Self::RequestUdata>,
            ) {
                data.udata.complete(token);
            }
        }
    };
}

/// Three theme colors for button renderers; hover is intentionally absent because every app derives
/// the standard hover tint from `idle` without a fourth theme constant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonPalette {
    idle: u32,
    pressed: u32,
    disabled: u32,
}

/// Pointer shapes apps can request without taking over the Wayland cursor protocol directly; derive
/// button shapes via [`Self::for_button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Default,
    Hand,
    ColumnResize,
    RowResize,
    Grab,
    Grabbing,
    Text,
    /// Hides the pointer; needed while holding a pointer lock (e.g. for app-drawn crosshairs) so a
    /// frozen arrow does not remain stuck over the aim.
    Hidden,
}

impl CursorShape {
    pub const fn for_button(button: Option<ButtonState>) -> Self {
        let state = match button {
            Some(state) => state,
            None => ButtonState::Idle,
        };
        match state.pointer_icon() {
            PointerIcon::Default => Self::Default,
            PointerIcon::Hand => Self::Hand,
        }
    }

    /// The cursor-shape protocol's name for this shape, or nothing for the
    /// one shape that protocol cannot name: no pointer, which is asked of the
    /// pointer itself.
    const fn wayland(self) -> Option<Shape> {
        match self {
            Self::Default => Some(Shape::Default),
            Self::Hand => Some(Shape::Pointer),
            Self::ColumnResize => Some(Shape::ColResize),
            Self::RowResize => Some(Shape::RowResize),
            Self::Grab => Some(Shape::Grab),
            Self::Grabbing => Some(Shape::Grabbing),
            Self::Text => Some(Shape::Text),
            Self::Hidden => None,
        }
    }
}

/// Tracks the last enter serial and requested shape so every pointer enter re-asks (since SeedDesk
/// forgets shape on leave) while suppressing duplicate asks between enter and shape changes.
/// Isolated from Wayland protocol objects for compositor-free testing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Standing {
    enter_serial: Option<u32>,
    shape: Option<CursorShape>,
}

impl Standing {
    /// Take in one pointer event. A leave answers false: nothing may be asked
    /// for a pointer that is no longer over the window.
    fn event(&mut self, event: &PointerEventKind) -> bool {
        match event {
            PointerEventKind::Enter { serial } => {
                *self = Self {
                    enter_serial: Some(*serial),
                    shape: None,
                };
                true
            }
            PointerEventKind::Leave { .. } => {
                *self = Self::default();
                false
            }
            PointerEventKind::Motion { .. }
            | PointerEventKind::Press { .. }
            | PointerEventKind::Release { .. }
            | PointerEventKind::Axis { .. } => true,
        }
    }

    /// The enter to name in an ask for `shape`, or nothing when SeedDesk
    /// already has that shape or the pointer has not entered.
    fn due(self, shape: CursorShape) -> Option<u32> {
        if self.shape == Some(shape) {
            return None;
        }
        self.enter_serial
    }
}

impl ButtonPalette {
    pub fn standard() -> Self {
        seeddesk_ui::appearance::theme::with(|t| {
            Self::new(
                t.palette.widgets.shared_button_idle.argb(),
                t.palette.widgets.shared_button_pressed.argb(),
                t.palette.widgets.shared_button_disabled.argb(),
            )
        })
    }

    pub const fn new(idle: u32, pressed: u32, disabled: u32) -> Self {
        Self {
            idle,
            pressed,
            disabled,
        }
    }

    pub const fn face(self, state: ButtonState) -> u32 {
        match state {
            ButtonState::Disabled => self.disabled,
            ButtonState::Idle => self.idle,
            ButtonState::Hovered => hover_tint_argb(self.idle),
            ButtonState::Pressed => self.pressed,
        }
    }
}

/// Manages Wayland pointer cursor state (enter serial, protocol lifetime, deduplication) across
/// seat pointer capability events.
/// Pass pointer events to [`Self::update`] for buttons or [`Self::update_shape`] for custom
/// controls.
#[derive(Debug)]
pub struct ButtonCursor {
    manager: CursorShapeManager,
    pointer: Option<WlPointer>,
    shape_device: Option<WpCursorShapeDeviceV1>,
    standing: Standing,
}

impl ButtonCursor {
    pub fn bind<State>(globals: &GlobalList, queue: &QueueHandle<State>) -> Result<Self, BindError>
    where
        State: Dispatch<WpCursorShapeManagerV1, GlobalData> + 'static,
    {
        Ok(Self {
            manager: CursorShapeManager::bind(globals, queue)?,
            pointer: None,
            shape_device: None,
            standing: Standing::default(),
        })
    }

    pub const fn is_acquired(&self) -> bool {
        self.pointer.is_some()
    }

    /// The pointer this acquired, for a window that also asks for its
    /// relative motion or holds it still.
    pub const fn pointer(&self) -> Option<&WlPointer> {
        self.pointer.as_ref()
    }

    pub fn acquire<State>(
        &mut self,
        seats: &mut SeatState,
        queue: &QueueHandle<State>,
        seat: &WlSeat,
    ) -> Result<(), SeatError>
    where
        State: Dispatch<WlPointer, PointerData<()>>
            + Dispatch<WpCursorShapeManagerV1, GlobalData>
            + Dispatch<WpCursorShapeDeviceV1, GlobalData>
            + PointerHandler
            + 'static,
    {
        let pointer = seats.get_pointer(queue, seat)?;
        self.shape_device = Some(self.manager.get_shape_device(&pointer, queue));
        self.pointer = Some(pointer);
        self.standing = Standing::default();
        Ok(())
    }

    pub fn release(&mut self) {
        if let Some(device) = self.shape_device.take() {
            device.destroy();
        }
        if let Some(pointer) = self.pointer.take() {
            pointer.release();
        }
        self.standing = Standing::default();
    }

    pub fn update(&mut self, event: &PointerEventKind, button: Option<ButtonState>) {
        self.update_shape(event, CursorShape::for_button(button));
    }

    pub fn update_shape(&mut self, event: &PointerEventKind, shape: CursorShape) {
        if self.standing.event(event) {
            self.show(shape);
        }
    }

    /// Requests `shape` outside a pointer event (e.g. when a pointer hold starts or ends), naming
    /// the latest enter serial.
    /// No-ops before enter or while SeedDesk already has that shape.
    pub fn show(&mut self, shape: CursorShape) {
        let Some(serial) = self.standing.due(shape) else {
            return;
        };
        match shape.wayland() {
            Some(wayland) => {
                let Some(device) = self.shape_device.as_ref() else {
                    return;
                };
                device.set_shape(serial, wayland);
            }
            None => {
                let Some(pointer) = self.pointer.as_ref() else {
                    return;
                };
                pointer.set_cursor(serial, None, 0, 0);
            }
        }
        self.standing.shape = Some(shape);
    }
}

impl Drop for ButtonCursor {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::{ButtonPalette, CursorShape, Shape, Standing};
    use seeddesk_ui::{hover_tint_argb, ButtonState};
    use smithay_client_toolkit::seat::pointer::PointerEventKind;

    #[test]
    fn palette_supplies_hover_without_a_theme_hover_colour() {
        let palette = ButtonPalette::new(0xff20_3040, 0xff10_1820, 0xff18_1818);
        assert_eq!(palette.face(ButtonState::Idle), 0xff20_3040);
        assert_eq!(
            palette.face(ButtonState::Hovered),
            hover_tint_argb(0xff20_3040)
        );
        assert_eq!(palette.face(ButtonState::Pressed), 0xff10_1820);
        assert_eq!(palette.face(ButtonState::Disabled), 0xff18_1818);
    }

    #[test]
    fn cursor_shapes_preserve_buttons_and_name_column_resizing() {
        assert_eq!(CursorShape::for_button(None), CursorShape::Default);
        assert_eq!(
            CursorShape::for_button(Some(ButtonState::Idle)),
            CursorShape::Default
        );
        assert_eq!(
            CursorShape::for_button(Some(ButtonState::Disabled)),
            CursorShape::Default
        );
        assert_eq!(
            CursorShape::for_button(Some(ButtonState::Hovered)),
            CursorShape::Hand
        );
        assert_eq!(
            CursorShape::for_button(Some(ButtonState::Pressed)),
            CursorShape::Hand
        );
        assert_eq!(CursorShape::ColumnResize.wayland(), Some(Shape::ColResize));
        assert_eq!(CursorShape::RowResize.wayland(), Some(Shape::RowResize));
        assert_eq!(CursorShape::Grab.wayland(), Some(Shape::Grab));
        assert_eq!(CursorShape::Text.wayland(), Some(Shape::Text));
        assert_eq!(CursorShape::Grabbing.wayland(), Some(Shape::Grabbing));
        assert_eq!(
            CursorShape::Hidden.wayland(),
            None,
            "no pointer is asked of the pointer, not of the shape protocol"
        );
    }

    #[test]
    fn a_shape_is_asked_for_once_per_enter_and_again_after_the_next() {
        let mut standing = Standing::default();
        assert_eq!(
            standing.due(CursorShape::Hidden),
            None,
            "there is no enter to name before the pointer has entered"
        );
        assert!(standing.event(&PointerEventKind::Enter { serial: 7 }));
        assert_eq!(standing.due(CursorShape::Default), Some(7));
        standing.shape = Some(CursorShape::Default);
        assert_eq!(
            standing.due(CursorShape::Default),
            None,
            "SeedDesk already has it"
        );
        assert!(standing.event(&PointerEventKind::Motion { time: 1 }));
        assert_eq!(
            standing.due(CursorShape::Default),
            None,
            "motion asks nothing"
        );
        assert_eq!(standing.due(CursorShape::Hidden), Some(7));
        standing.shape = Some(CursorShape::Hidden);
        assert_eq!(standing.due(CursorShape::Hidden), None);
        assert_eq!(standing.due(CursorShape::Default), Some(7));
        standing.shape = Some(CursorShape::Default);
        assert!(standing.event(&PointerEventKind::Enter { serial: 8 }));
        assert_eq!(
            standing.due(CursorShape::Default),
            Some(8),
            "a new enter asks again even for the same shape"
        );
        assert!(!standing.event(&PointerEventKind::Leave { serial: 9 }));
        assert_eq!(
            standing.due(CursorShape::Hand),
            None,
            "nothing is asked for a pointer that has left"
        );
    }
}

pub use seeddesk_ui::appearance;

pub mod file_clipboard;
pub mod paste;
pub mod search;
pub mod sort;
pub mod window;

pub mod menu;

pub mod request_id;

pub mod file_exchange;
