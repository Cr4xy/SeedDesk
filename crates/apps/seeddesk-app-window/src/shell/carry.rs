//! Window drag-and-drop via a dedicated data device alongside the clipboard, using bounded
//! non-blocking reads (`read_drop`). Sends finish only after all bytes arrive (leaving
//! empty/incomplete drops unfinished) so a move source never deletes data prematurely.

use seeddesk_app_ui::clipboard::{PasteFailure, PreparedContent, SharedPayload, Want};
use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{DataSourceHandler, DragSource};
use smithay_client_toolkit::data_device_manager::{DataDeviceManagerState, WritePipe};
use smithay_client_toolkit::reexports::client::protocol::wl_data_device_manager::DndAction;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_data_device::WlDataDevice, wl_data_source::WlDataSource, wl_seat::WlSeat, wl_shm,
    wl_surface::WlSurface,
};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};

use super::{Application, DropCompletion, DropCompletions, Frame, Shell, WindowId};
use crate::frames::Damage;

/// What of a drag a drop where it is would take: one of the forms it offers,
/// and the actions this window allows with the one it prefers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropWish {
    pub format: String,
    pub actions: DndAction,
    pub preferred: DndAction,
}

impl DropWish {
    #[must_use]
    pub fn copy(format: impl Into<String>) -> Self {
        Self {
            format: format.into(),
            actions: DndAction::Copy,
            preferred: DndAction::Copy,
        }
    }

    #[must_use]
    pub fn moving(format: impl Into<String>) -> Self {
        Self {
            format: format.into(),
            actions: DndAction::Move,
            preferred: DndAction::Move,
        }
    }

    #[must_use]
    pub fn copy_of(want: Want, offered: &[String]) -> Option<Self> {
        want.choose(offered).map(Self::copy)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DropTaking {
    /// Read it in the best form `want` takes; it arrives through
    /// [`Application::drop_received`].
    Read(Want),
    /// It is already taken — a tab moved within this process, whose drag
    /// carried everything — and the drop is finished as it is.
    Taken,
    Refused,
}

/// What a window carries out of itself: each form it is offered in, the
/// actions a drop may do with it, and the size of the picture under the
/// pointer, in logical pixels, which [`Application::paint_drag_icon`] paints.
#[derive(Clone, Debug)]
pub struct Drag {
    pub(super) payloads: Vec<(String, SharedPayload)>,
    pub(super) actions: DndAction,
    pub(super) icon: Option<(i32, i32)>,
    // Prepared content has no byte quota; legacy X11 constructors retain
    // their historical validation.
    pub(super) prepared: bool,
}

impl Drag {
    #[must_use]
    pub fn new(payloads: Vec<(String, Vec<u8>)>, actions: DndAction) -> Self {
        Self {
            payloads: payloads
                .into_iter()
                .map(|(format, bytes)| (format, bytes.into()))
                .collect(),
            actions,
            icon: None,
            prepared: false,
        }
    }

    /// Carries off-thread `PreparedContent` via shared handles; final wiping and destruction always
    /// run on its admitted cleanup worker, even if the drag is refused, cancelled, or outlived by a
    /// writer.
    #[must_use]
    pub fn prepared(content: PreparedContent, actions: DndAction) -> Self {
        Self {
            payloads: content
                .into_shared_payloads()
                .map(|(format, bytes)| (format.to_owned(), bytes))
                .collect(),
            actions,
            icon: None,
            prepared: true,
        }
    }

    /// Show a picture of `width` by `height` logical pixels under the pointer
    /// while it is carried.
    #[must_use]
    pub const fn icon(mut self, width: i32, height: i32) -> Self {
        self.icon = Some((width, height));
        self
    }

    #[must_use]
    pub fn payload(&self, format: &str) -> Option<&[u8]> {
        self.shared_payload(format).map(AsRef::as_ref)
    }

    fn shared_payload(&self, format: &str) -> Option<&SharedPayload> {
        self.payloads
            .iter()
            .find(|(offered, _)| offered == format)
            .map(|(_, bytes)| bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragEnd {
    Cancelled,
    Finished(DndAction),
}

struct Icon {
    surface: WlSurface,
    size: (i32, i32),
    scale: i32,
    pool: Option<SlotPool>,
    buffer: Option<Buffer>,
}

struct Carrying {
    origin: WindowId,
    source: DragSource,
    drag: Drag,
    icon: Option<Icon>,
    action: DndAction,
}

pub(super) struct Carry {
    manager: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    pub(super) over: Option<WindowId>,
    /// Capture agreed action at drop time so an intervening drag cannot change it before payload
    /// arrival.
    dropping: Option<(WindowId, DragOffer, DndAction)>,
    /// A drag the app asked to carry, started once its answer has returned.
    asked: Option<(WindowId, Drag)>,
    carrying: Option<Carrying>,
    /// A test window's: it carries drags itself, and this is the one under
    /// way, until the test ends it.
    bench: Option<Option<(WindowId, Drag)>>,
    bench_drop: Option<(WindowId, DndAction)>,
    bench_finished: Option<std::rc::Rc<std::cell::Cell<Option<bool>>>>,
    completions: DropCompletions,
}

impl Carry {
    pub(super) const fn new(manager: Option<DataDeviceManagerState>) -> Self {
        Self {
            manager,
            device: None,
            over: None,
            dropping: None,
            asked: None,
            carrying: None,
            bench: None,
            bench_drop: None,
            bench_finished: None,
            completions: DropCompletions(Vec::new()),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn on_bench() -> Self {
        Self {
            bench: Some(None),
            bench_finished: Some(std::rc::Rc::new(std::cell::Cell::new(None))),
            ..Self::new(None)
        }
    }

    pub(super) fn carried(&self) -> Option<&(WindowId, Drag)> {
        self.bench.as_ref()?.as_ref()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn put_down(&mut self) -> Option<WindowId> {
        self.bench.as_mut()?.take().map(|(window, _)| window)
    }

    /// A drop on a test window is being read: finish with it once it has
    /// arrived, as with a compositor's offer.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn dropping_on_bench(&mut self, window: WindowId, action: DndAction) {
        self.over = None;
        self.bench_drop = Some((window, action));
        if let Some(finished) = &self.bench_finished {
            finished.set(None);
        }
    }

    pub(super) fn seat_added<A: Application>(
        &mut self,
        seat: &WlSeat,
        queue: &QueueHandle<Shell<A>>,
    ) {
        if self.device.is_none() {
            if let Some(manager) = &self.manager {
                self.device = Some(manager.get_data_device(queue, seat));
            }
        }
    }

    pub(super) fn seat_removed(&mut self) {
        self.over = None;
        if let Some((_, offer, _)) = self.dropping.take() {
            offer.destroy();
        }
        self.end_carrying();
        self.device = None;
    }

    fn ours(&self, device: &WlDataDevice) -> bool {
        self.device
            .as_ref()
            .is_some_and(|ours| ours.inner() == device)
    }

    fn drag_offer(&self) -> Option<DragOffer> {
        self.device.as_ref()?.data().drag_offer()
    }

    pub(super) fn can_carry(&self) -> bool {
        match &self.bench {
            Some(carried) => carried.is_none(),
            None => self.manager.is_some() && self.device.is_some() && self.carrying.is_none(),
        }
    }

    pub(super) fn carrying(&self) -> bool {
        self.carrying.is_some()
            || self.asked.is_some()
            || self.bench.as_ref().is_some_and(Option::is_some)
    }

    pub(super) fn ask(&mut self, window: WindowId, drag: Drag) {
        self.asked = Some((window, drag));
    }

    pub(super) fn take_asked(&mut self) -> Option<(WindowId, Drag)> {
        self.asked.take()
    }

    pub(super) fn end_carrying(&mut self) {
        self.asked = None;
        if let Some(carried) = self.bench.as_mut() {
            *carried = None;
        }
        if let Some(carrying) = self.carrying.take() {
            if let Some(icon) = carrying.icon {
                icon.surface.destroy();
            }
            drop(carrying.source);
        }
    }

    pub(super) fn window_closed(&mut self, window: WindowId) {
        self.cancel_completions(window);
        if self.over == Some(window) {
            self.over = None;
        }
        if self
            .dropping
            .as_ref()
            .is_some_and(|(landed, _, _)| *landed == window)
        {
            if let Some((_, offer, _)) = self.dropping.take() {
                offer.destroy();
            }
        }
        if self
            .carrying
            .as_ref()
            .is_some_and(|carrying| carrying.origin == window)
            || self
                .asked
                .as_ref()
                .is_some_and(|(origin, _)| *origin == window)
            || self.carried().is_some_and(|(origin, _)| *origin == window)
        {
            self.end_carrying();
        }
        if self.bench_drop.is_some_and(|(target, _)| target == window) {
            self.bench_drop = None;
        }
    }

    pub(super) fn track_completion(&mut self, completion: &DropCompletion) {
        self.completions.track(completion);
    }
    pub(super) fn cancel_completions(&mut self, window: WindowId) {
        self.completions
            .cancel_matching(|receipt| receipt.target().0 == window);
    }
    pub(super) fn cancel_all_completions(&mut self) {
        self.completions.cancel_matching(|_| true);
    }
    pub(super) fn x11_source_gone(&mut self, source: u32) {
        self.completions.cancel_matching(|receipt| matches!(receipt, super::PendingDrop::X11(receipt) if receipt.source() == source));
    }

    /// Detach the exact pending offer before application adoption runs.
    pub(super) fn take_drop(&mut self) -> Option<PendingDrop> {
        if let Some((window, action)) = self.bench_drop.take() {
            return Some(PendingDrop {
                window,
                action,
                offer: None,
                finished: self.bench_finished.clone(),
            });
        }
        let (window, offer, action) = self.dropping.take()?;
        Some(PendingDrop {
            window,
            action,
            offer: Some(offer),
            finished: None,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn drop_adopted(&self) -> Option<bool> {
        self.bench_finished
            .as_ref()
            .and_then(|finished| finished.get())
    }
}

pub(super) struct PendingDrop {
    window: WindowId,
    action: DndAction,
    offer: Option<DragOffer>,
    finished: Option<std::rc::Rc<std::cell::Cell<Option<bool>>>>,
}
impl PendingDrop {
    pub(super) fn target(&self) -> (WindowId, DndAction) {
        (self.window, self.action)
    }
    pub(super) fn finish(mut self, adopted: bool) {
        if let Some(offer) = self.offer.take() {
            if adopted {
                offer.finish();
            }
            offer.destroy();
        }
        if let Some(finished) = self.finished.take() {
            finished.set(Some(adopted));
        }
    }
}
impl Drop for PendingDrop {
    fn drop(&mut self) {
        if let Some(offer) = self.offer.take() {
            offer.destroy();
        }
        if let Some(finished) = self.finished.take() {
            finished.set(Some(false));
        }
    }
}

pub(super) fn start<A: Application>(shell: &mut Shell<A>, window: WindowId, drag: Drag) {
    let Shell { app, desk } = shell;
    if let Some(carried) = desk.carry.bench.as_mut() {
        *carried = Some((window, drag));
        return;
    }
    let origin = desk.surface(window).cloned();
    let (Some(serial), Some(origin), true, true, Some(wire)) = (
        desk.press_serial,
        origin,
        desk.carry.manager.is_some(),
        desk.carry.device.is_some(),
        desk.wire.as_deref(),
    ) else {
        app.drag_ended(desk, DragEnd::Cancelled);
        return;
    };
    let formats = drag
        .payloads
        .iter()
        .map(|(format, _)| format.clone())
        .collect::<Vec<_>>();
    let mut icon = drag.icon.map(|size| Icon {
        surface: wire.compositor.create_surface(&wire.queue),
        size,
        scale: desk.scale(window),
        pool: None,
        buffer: None,
    });
    if let Some(icon) = icon.as_mut() {
        paint_icon(app, icon, &wire.shm, desk.component.id());
    }
    let (Some(manager), Some(device)) = (desk.carry.manager.as_ref(), desk.carry.device.as_ref())
    else {
        return;
    };
    let source = manager.create_drag_and_drop_source(&wire.queue, formats, drag.actions);
    source.start_drag(
        device,
        &origin,
        icon.as_ref().map(|icon| &icon.surface),
        serial,
    );
    // The picture's first frame is committed once the drag gave its surface
    // the role it is shown in.
    if let Some(icon) = icon.as_ref() {
        icon.surface.commit();
    }
    desk.carry.carrying = Some(Carrying {
        origin: window,
        source,
        drag,
        icon,
        action: DndAction::empty(),
    });
}

/// Paint a drag's picture at its surface's scale and attach it, uncommitted.
fn paint_icon<A: Application>(
    app: &mut A,
    icon: &mut Icon,
    shm: &smithay_client_toolkit::shm::Shm,
    name: &str,
) {
    let scale = icon.scale.max(1);
    let (width, height) = (icon.size.0.max(1) * scale, icon.size.1.max(1) * scale);
    let Ok(bytes) = usize::try_from(i64::from(width) * i64::from(height) * 4) else {
        return;
    };
    // A picture is painted once per drag and once more for each scale it
    // meets, so its memory is made for each painting rather than kept.
    let pool = match SlotPool::new(bytes.max(4), shm) {
        Ok(pool) => icon.pool.insert(pool),
        Err(error) => {
            eprintln!("{name}: cannot make the picture a drag carries: {error}");
            return;
        }
    };
    let Ok((buffer, pixels)) =
        pool.create_buffer(width, height, width * 4, wl_shm::Format::Argb8888)
    else {
        return;
    };
    pixels.fill(0);
    app.paint_drag_icon(&mut Frame::new(
        pixels,
        (width, height),
        scale,
        Damage::Everything,
        None,
    ));
    icon.surface.set_buffer_scale(scale);
    icon.surface.damage_buffer(0, 0, width, height);
    if buffer.attach_to(&icon.surface).is_ok() {
        icon.buffer = Some(buffer);
    }
}

pub(super) fn rescale_icon<A: Application>(
    shell: &mut Shell<A>,
    surface: &WlSurface,
    scale: i32,
) -> bool {
    let Shell { app, desk } = shell;
    let Some(wire) = desk.wire.as_deref() else {
        return false;
    };
    let shm = &wire.shm;
    let name = desk.component.id();
    let Some(icon) = desk
        .carry
        .carrying
        .as_mut()
        .and_then(|carrying| carrying.icon.as_mut())
        .filter(|icon| &icon.surface == surface)
    else {
        return false;
    };
    if icon.scale != scale {
        icon.scale = scale;
        paint_icon(app, icon, shm, name);
        icon.surface.commit();
    }
    true
}

impl<A: Application> Shell<A> {
    fn answer_drag(&mut self, window: WindowId, x: f64, y: f64) {
        let Some(offer) = self.desk.carry.drag_offer() else {
            return;
        };
        let offered = offer.with_mime_types(<[String]>::to_vec);
        match self.app.drag_over(&mut self.desk, window, x, y, &offered) {
            Some(wish) => {
                offer.accept_mime_type(offer.serial, Some(wish.format));
                offer.set_actions(wish.actions, wish.preferred);
            }
            None => {
                offer.accept_mime_type(offer.serial, None);
                offer.set_actions(DndAction::empty(), DndAction::empty());
            }
        }
    }
}

#[cfg(test)]
#[path = "carry_tests.rs"]
mod tests;

impl<A: Application> DataDeviceHandler for Shell<A> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        device: &WlDataDevice,
        x: f64,
        y: f64,
        surface: &WlSurface,
    ) {
        if !self.desk.carry.ours(device) {
            return;
        }
        let Some(window) = self.desk.window_of(surface) else {
            return;
        };
        self.desk.carry.over = Some(window);
        self.answer_drag(window, x, y);
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, device: &WlDataDevice) {
        if !self.desk.carry.ours(device) {
            return;
        }
        if let Some(window) = self.desk.carry.over.take() {
            if self.app.drag_left(&mut self.desk, window) {
                self.desk.redraw(window);
            }
        }
    }

    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        device: &WlDataDevice,
        x: f64,
        y: f64,
    ) {
        if !self.desk.carry.ours(device) {
            return;
        }
        if let Some(window) = self.desk.carry.over {
            self.answer_drag(window, x, y);
        }
    }

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, device: &WlDataDevice) {
        if !self.desk.carry.ours(device) {
            return;
        }
        let window = self.desk.carry.over.take();
        let Some(offer) = self.desk.carry.drag_offer() else {
            return;
        };
        let Some(window) = window else {
            offer.destroy();
            return;
        };
        let offered = offer.with_mime_types(<[String]>::to_vec);
        let taking = self.app.drop_here(
            &mut self.desk,
            window,
            offer.x,
            offer.y,
            &offered,
            offer.selected_action,
        );
        match taking {
            DropTaking::Read(want) => {
                if self
                    .desk
                    .input
                    .clipboard
                    .read_drop(offer.inner(), &offered, want)
                {
                    // A later drop takes an earlier one's place, which is let
                    // go of unfinished.
                    let agreed = offer.selected_action;
                    if let Some((_, earlier, _)) =
                        self.desk.carry.dropping.replace((window, offer, agreed))
                    {
                        earlier.destroy();
                    }
                } else {
                    let action = offer.selected_action;
                    offer.destroy();
                    self.app.receive_drop(
                        &mut self.desk,
                        window,
                        action,
                        Err(PasteFailure::Unsuitable),
                    );
                }
            }
            DropTaking::Taken => {
                offer.finish();
                offer.destroy();
            }
            DropTaking::Refused => offer.destroy(),
        }
        self.desk.redraw(window);
    }
}

impl<A: Application> DataOfferHandler for Shell<A> {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }

    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        action: DndAction,
    ) {
        if let Some(window) = self.desk.carry.over {
            if self.app.drag_action(&mut self.desk, window, action) {
                self.desk.redraw(window);
            }
        }
    }
}

impl<A: Application> DataSourceHandler for Shell<A> {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        format: String,
        pipe: WritePipe,
    ) {
        let Some(carrying) = self
            .desk
            .carry
            .carrying
            .as_ref()
            .filter(|carrying| carrying.source.inner() == source)
        else {
            return;
        };
        if let Some(bytes) = carrying.drag.shared_payload(&format) {
            self.desk
                .input
                .clipboard
                .hand_over_shared(pipe.into(), bytes);
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self.is_carrying(source) {
            self.desk.press_serial = None;
            self.desk.carry.end_carrying();
            self.app.drag_ended(&mut self.desk, DragEnd::Cancelled);
        } else {
            source.destroy();
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if !self.is_carrying(source) {
            return;
        }
        let action = self
            .desk
            .carry
            .carrying
            .as_ref()
            .map_or(DndAction::empty(), |carrying| carrying.action);
        self.desk.press_serial = None;
        self.desk.carry.end_carrying();
        self.app
            .drag_ended(&mut self.desk, DragEnd::Finished(action));
    }

    fn action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        action: DndAction,
    ) {
        if let Some(carrying) = self
            .desk
            .carry
            .carrying
            .as_mut()
            .filter(|carrying| carrying.source.inner() == source)
        {
            carrying.action = action;
        }
    }
}

impl<A: Application> Shell<A> {
    fn is_carrying(&self, source: &WlDataSource) -> bool {
        self.desk
            .carry
            .carrying
            .as_ref()
            .is_some_and(|carrying| carrying.source.inner() == source)
    }
}
