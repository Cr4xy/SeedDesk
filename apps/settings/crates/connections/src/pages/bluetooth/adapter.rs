//! Adapts Wayland events to Bluetooth App: a dedicated thread holds the system bus (pairing blocks
//! on a physical button and cannot stall drawing) and slow connections run on temporary threads,
//! both replying on a channel. Reads the radio only while shown and stops discovery when hidden.

use std::any::Any;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_storage::wake_channel as channel;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_window::shell as window_shell;
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use super::app::{App, Effect, WHEEL_ROWS};
use super::bluez::link::{self, Order, Update};
use super::bluez::ordinary::Order as OrdinaryOrder;
use super::bluez::{
    pair_worker::{self, Change, Event as PairEvent, Failure},
    pairing::{Answer, RequestId},
    Ask,
};
use super::pair_panel::{Effect as PairEffect, Panel as PairPanel};
use seeddesk_app_drawing::geom::Rect;

pub trait PairControl {
    fn respond(&self, id: RequestId, answer: Answer) -> bool;
    fn cancel(&self);
}
impl PairControl for pair_worker::Handle {
    fn respond(&self, id: RequestId, answer: Answer) -> bool {
        self.respond(id, answer)
    }
    fn cancel(&self) {
        self.cancel();
    }
}
pub type PairFactory = Box<
    dyn FnMut(
        u64,
        String,
        String,
        String,
        channel::Sender<PairEvent>,
    ) -> Result<Box<dyn PairControl>, Failure>,
>;
/// Starts carrying one ask that waits on a device, off the window's thread.
pub type LinkFactory =
    Box<dyn FnMut(Ask) -> Result<(), seeddesk_locale::message_value::DeferredText>>;
pub type Ordinary =
    Box<dyn FnMut(OrdinaryOrder) -> Result<(), seeddesk_locale::message_value::DeferredText>>;
pub struct ActivePair {
    pub operation: u64,
    pub ask: Ask,
    adapter: String,
    address: String,
    control: Box<dyn PairControl>,
    pub revoked: Option<Failure>,
}
static NEXT_PAIR: std::sync::Mutex<u64> = std::sync::Mutex::new(1);
use super::exchange::{Action, Availability, Chooser, Panel};
use super::theme;
use crate::page::{Page, Preclose};
use crate::pages::Environment;
use seeddesk_app_widgets::keys;

/// How long the mark beside running work takes to go round once.
const TURN: Duration = Duration::from_millis(1100);

pub struct BluetoothPage {
    #[cfg(not(feature = "test-support"))]
    app: App,
    #[cfg(feature = "test-support")]
    pub app: App,
    /// The native owner survives page navigation and desktop reload. Its
    /// construction starts no helper, worker thread or receive mode.
    #[cfg(not(feature = "test-support"))]
    exchange: Result<crate::obex::Controller, String>,
    #[cfg(feature = "test-support")]
    pub exchange: Result<crate::obex::Controller, String>,
    files: Panel,
    chooser: Chooser,
    closing: bool,
    close_withdrawn: bool,
    asks: mpsc::Sender<Order>,
    pair_updates: channel::Sender<PairEvent>,
    updates: mpsc::Receiver<Update>,
    pair_events: mpsc::Receiver<PairEvent>,
    pair_ready: bool,
    make_pair: PairFactory,
    make_link: LinkFactory,
    ordinary: Ordinary,
    #[cfg(not(feature = "test-support"))]
    active: Option<ActivePair>,
    #[cfg(feature = "test-support")]
    pub active: Option<ActivePair>,
    focused: bool,
    shown: bool,
    turned_at: Option<Instant>,
}

fn field_pointer<H: seeddesk_app_widgets::field_input::Host>(
    input: &mut Input,
    host: &mut H,
    kind: &PointerEventKind,
    (x, y): (f64, f64),
    shift: bool,
) -> bool {
    match kind {
        PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => input.motion(host, x),
        PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
            input.clipboard.serial(*serial);
            input.press(host, x, y, shift)
        }
        PointerEventKind::Release { button, .. } if *button == BTN_LEFT => input.release(host),
        _ => false,
    }
}

impl BluetoothPage {
    #[allow(clippy::too_many_arguments)]
    fn build(
        app: App,
        exchange: Result<crate::obex::Controller, String>,
        asks: mpsc::Sender<Order>,
        updates: mpsc::Receiver<Update>,
        pair_updates: channel::Sender<PairEvent>,
        pair_events: mpsc::Receiver<PairEvent>,
        make_pair: PairFactory,
        make_link: LinkFactory,
        ordinary: Ordinary,
    ) -> Self {
        let files_text = Text::new().expect("the compiled-in typeface loads");
        files_text.set_scale(app.text.scale());
        Self {
            files: Panel::new(files_text),
            chooser: Chooser::default(),
            closing: false,
            close_withdrawn: false,
            app,
            exchange,
            asks,
            pair_updates,
            updates,
            pair_events,
            pair_ready: true,
            make_pair,
            make_link,
            ordinary,
            active: None,
            focused: false,
            shown: true,
            turned_at: None,
        }
    }

    pub fn new(text: Text, environment: &Environment) -> Self {
        let (sender, updates) = channel::channel::<Update>(environment.wake.clone());
        let asks = link::start(&sender);
        let (pair_updates, pair_events) = channel::channel::<PairEvent>(environment.wake.clone());
        let pair_workers = environment.workers.clone();
        let link_workers = environment.workers.clone();
        let ordinary = super::bluez::ordinary::Handle::start(&environment.workers, sender.clone());
        let exchange = crate::obex::next_owner()
            .ok_or_else(|| "The Bluetooth file transfer identities are exhausted.".to_owned())
            .and_then(|owner| {
                crate::obex::Controller::with_wake(
                    owner,
                    environment.workers.clone(),
                    environment.wake.clone(),
                )
            });
        let mut page = Self::build(
            App::new(text),
            exchange,
            asks,
            updates,
            pair_updates,
            pair_events,
            Box::new(move |operation, adapter, device, address, updates| {
                pair_worker::Handle::start(
                    &pair_workers,
                    operation,
                    adapter,
                    device,
                    address,
                    updates,
                )
                .map(|handle| Box::new(handle) as Box<dyn PairControl>)
            }),
            Box::new(move |ask| link::spawn_carrier(&link_workers, ask, sender.clone())),
            Box::new(move |order| match &ordinary {
                Ok(handle) => handle.send(order),
                Err(reason) => Err(reason.clone()),
            }),
        );
        page.sync_files();
        page
    }

    fn availability(&self) -> Availability {
        // The current backend binding and helper's checked native receipts
        // still govern every admission. An open Controller permits attempts,
        // without declaring the provider or a receive agent ready.
        Availability::for_controller(!self.closing && self.exchange.is_ok())
    }

    fn sync_files(&mut self) -> bool {
        let availability = self.availability();
        if let Ok(controller) = &self.exchange {
            if !controller.busy() {
                self.chooser.forget_finished_labels(controller.snapshot());
            }
        }
        self.files.synchronize(
            self.exchange
                .as_ref()
                .map(|c| c.snapshot())
                .map_err(String::as_str),
            self.app.exchange_snapshot(),
            &self.app.snapshot,
            self.app.selected.as_deref(),
            availability,
            &self.chooser,
        )
    }

    fn file_effects(&mut self, input: &mut Input) {
        for intent in std::mem::take(&mut self.files.effects) {
            if self.closing && intent.action == Action::CheckFileAccess {
                continue;
            }
            if intent.action == Action::Back {
                input.focus(&mut self.files, false);
                self.close_files();
                input.focus(&mut self.app, true);
                return;
            }
            if !self.files.action_available(&intent.action) {
                continue;
            }
            let availability = self.availability();
            let result = match &mut self.exchange {
                Ok(controller) => self.chooser.act(intent, controller, availability),
                Err(error) => Err(error.clone()),
            };
            if let Err(error) = result {
                self.chooser.notice = Some(error);
            }
            self.sync_files();
        }
    }

    fn open_files(&mut self) {
        self.app.pointer_left();
        self.files.set_open(true);
        self.sync_files();
    }

    fn close_files(&mut self) {
        self.chooser.cancel();
        self.files.set_open(false);
    }

    fn settle_effects(&mut self, mut input: Option<&mut Input>) {
        for effect in std::mem::take(&mut self.app.effects) {
            match effect {
                Effect::OpenFiles => {
                    if let Some(input) = input.as_deref_mut() {
                        input.focus(&mut self.app, false);
                        input.focus(&mut self.files, true);
                    }
                    self.open_files();
                }
                Effect::Ask(ask) => {
                    if ask.is_pairing() {
                        self.begin_pair(ask);
                        continue;
                    }
                    if ask.runs_alone() {
                        if let Err(refusal) = (self.make_link)(ask.clone()) {
                            self.app.update(Update::Settled {
                                ask,
                                refusal: Some(refusal),
                            });
                        }
                        continue;
                    }
                    if ask != Ask::Refresh {
                        if let Some(ticket) = self.app.ordinary_ticket(&ask) {
                            let id = ticket.id;
                            if let Err(reason) = (self.ordinary)(OrdinaryOrder::Ask(ticket)) {
                                self.app.update(Update::OrdinarySettled {
                                    id,
                                    ask,
                                    refusal: Some(reason),
                                });
                            }
                        }
                        continue;
                    }
                    if self.asks.send(Order::Ask(ask)).is_err() {
                        // The thread has ended, which is only possible if it could not
                        // be started. The page says why along the bottom already.
                        self.app.abandon();
                    }
                }
            }
        }
    }

    fn begin_pair(&mut self, ask: Ask) {
        if self.active.is_some() {
            return;
        }
        self.app.pointer_left();
        let target =
            self.app
                .selection()
                .filter(|device| {
                    Some(device.path.as_str()) == ask.device()
                        && !device.paired
                        && self.app.adapter().is_some_and(|adapter| {
                            adapter.powered && adapter.path == device.adapter
                        })
                })
                .cloned();
        let result = if !self.pair_ready {
            Err(Failure::Connection)
        } else if let Some(device) = target {
            NEXT_PAIR
                .lock()
                .map_err(|_| Failure::Registration)
                .and_then(|mut next| {
                    // Only the increment holds this lock; no UI or bus work does.
                    // Never reuse an exhausted ID.
                    let operation = *next;
                    *next = operation.checked_add(1).ok_or(Failure::Registration)?;
                    Ok(operation)
                })
                .and_then(|operation| {
                    let control = (self.make_pair)(
                        operation,
                        device.adapter.clone(),
                        device.path,
                        device.address.clone(),
                        self.pair_updates.clone(),
                    )?;
                    let labels = super::pair_locale::labels(ask.label(), &device.address, None);
                    self.app.pairing = Some(PairPanel::new(
                        operation,
                        Rect::new(0, 0, self.app.width, self.app.height),
                        labels,
                    ));
                    self.active = Some(ActivePair {
                        operation,
                        ask: ask.clone(),
                        adapter: device.adapter,
                        address: device.address,
                        control,
                        revoked: None,
                    });
                    Ok(())
                })
        } else {
            Err(Failure::DeviceGone)
        };
        if let Err(failure) = result {
            let refusal = super::pair_locale::failure(failure, ask.label());
            self.app.update(Update::Settled {
                ask,
                refusal: Some(refusal.into()),
            });
        }
    }
    fn radio_update(&mut self, update: Update) -> bool {
        // Authority follows the newest authenticated observation.
        let lost = self.active.as_ref().is_some_and(|active| match &update {
            Update::Lost(_) => true,
            Update::Seen(snapshot) => {
                !snapshot
                    .adapters
                    .iter()
                    .any(|a| a.path == active.adapter && a.powered)
                    || !snapshot
                        .device(active.ask.device().unwrap_or_default())
                        .is_some_and(|d| d.adapter == active.adapter)
            }
            Update::Settled { .. }
            | Update::OrdinarySettled { .. }
            | Update::Superseded(_)
            | Update::Discovery { .. } => false,
        });
        if lost {
            self.revoke_pair(Failure::DeviceGone);
        }
        // An ask carried on a connection of its own is answered before the
        // status thread has read what it did. Read now rather than at the next
        // turn of its timer, so the control it changed is confirmed at once.
        if let Update::Seen(snapshot) = &update {
            let _ = (self.ordinary)(OrdinaryOrder::Observe(snapshot.clone()));
        } else if matches!(&update, Update::Lost(_)) {
            let _ = (self.ordinary)(OrdinaryOrder::Observe(Box::default()));
        }
        let reread = matches!(&update, Update::Settled { ask, .. } if ask.runs_alone())
            || matches!(&update, Update::OrdinarySettled { .. });
        let changed = self.app.update(update);
        if reread {
            let _ = self.asks.send(Order::Ask(Ask::Refresh));
        }
        self.sync_files() | changed
    }
    fn refresh_pair_labels(&mut self) {
        if let (Some(active), Some(panel)) = (&self.active, &mut self.app.pairing) {
            let mut labels = super::pair_locale::labels(
                active.ask.label(),
                &active.address,
                panel.form.prompt.as_ref(),
            );
            if active.revoked.is_some() {
                labels.instruction = crate::service_locale::text("Canceling pairing…").into();
            }
            panel.relabel(labels);
        }
    }
    fn cancel_pair(&mut self) {
        self.revoke_pair(Failure::Canceled);
    }

    fn watch(&mut self, shown: bool) {
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        if !shown {
            // A search keeps the radio busy and slows every connection, and
            // nobody is looking at what it finds.
            self.app.stop_search();
            self.app.pointer_left();
            self.revoke_pair(Failure::Left);
        }
        self.settle_effects(None);
        let _ = (self.ordinary)(OrdinaryOrder::Watch(shown));
        let _ = self.asks.send(Order::Watch(shown));
    }
    fn revoke_pair(&mut self, reason: Failure) {
        if let Some(active) = &mut self.active {
            if active.revoked.is_none() {
                active.revoked = Some(reason);
                active.control.cancel();
            }
        }
        if let Some(panel) = &mut self.app.pairing {
            panel.revoke();
        }
        self.refresh_pair_labels();
    }
    fn pair_event(&mut self, event: PairEvent) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        if active.operation != event.operation {
            return false;
        }
        match event.change {
            Change::Prompt(prompt) => {
                // A question that arrives while the window has no keyboard
                // waits in the dialog; only answering it needs the keyboard.
                if active.revoked.is_some() {
                    self.cancel_pair();
                    return false;
                }
                let changed = self
                    .app
                    .pairing
                    .as_mut()
                    .is_some_and(|panel| panel.update(prompt));
                self.refresh_pair_labels();
                changed
            }
            Change::Finished(result) => {
                let active = self.active.take().expect("matched active operation");
                self.app.pairing = None;
                let failure = active.revoked.or(result.err());
                let label = active.ask.label().to_owned();
                self.app.update(Update::Settled {
                    ask: active.ask.clone(),
                    refusal: failure
                        .map(|failure| super::pair_locale::failure(failure, &label).into()),
                });
                if failure.is_none() {
                    self.app.connect_after_pairing(&active.ask);
                    self.settle_effects(None);
                }
                let _ = self.asks.send(Order::Ask(Ask::Refresh));
                true
            }
        }
    }
    fn pair_effect(&mut self, effect: Option<PairEffect>) {
        match effect {
            Some(PairEffect::Cancel) => self.cancel_pair(),
            Some(PairEffect::Answer(id, answer)) => {
                if self
                    .active
                    .as_ref()
                    .is_none_or(|a| a.operation != id.operation)
                {
                    return;
                }
                if !self.focused
                    || !self.active.as_ref().is_some_and(|a| {
                        a.revoked.is_none()
                            && a.operation == id.operation
                            && a.control.respond(id, answer)
                    })
                {
                    self.cancel_pair();
                }
                self.refresh_pair_labels();
            }
            None => {}
        }
    }
    /// Whether a mark that turns is on the page, which then draws every frame
    /// its display shows.
    fn animating(&self) -> bool {
        self.app.pairing.is_none() && !self.files.open && self.app.is_working()
    }
}

impl Drop for BluetoothPage {
    fn drop(&mut self) {
        self.cancel_pair();
    }
}

impl Page for BluetoothPage {
    fn prepare_close(&mut self) {
        let _ = (self.ordinary)(OrdinaryOrder::Watch(false));
        self.revoke_pair(Failure::Closing);
        self.closing = true;
        self.close_withdrawn = false;
        self.chooser.cancel();
        if let Ok(exchange) = &mut self.exchange {
            exchange.stop_for_close();
        }
        self.sync_files();
    }

    fn cancel_close(&mut self) {
        self.close_withdrawn = true;
        if let Ok(exchange) = &mut self.exchange {
            exchange.cancel_close();
        }
    }

    fn preclose(&self) -> Preclose<'_> {
        if self.exchange.as_ref().is_ok_and(|exchange| exchange.busy()) {
            Preclose::Saving(crate::localization::text("Bluetooth"))
        } else {
            Preclose::Clean
        }
    }

    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        if self.app.pairing.is_some() {
            return Default::default();
        }
        if self.files.open {
            return self.files.command_table();
        }
        self.app.command_table()
    }
    fn command(&mut self, input: &mut Input, action: u32) -> bool {
        if self.app.pairing.is_some() {
            return false;
        }
        if self.files.open {
            let changed = self.files.command(action);
            self.file_effects(input);
            return changed;
        }
        let changed = self.app.run_table_command(action);
        self.settle_effects(Some(input));
        changed
    }

    fn resized(&mut self, width: i32, height: i32) {
        self.app.resized(width, height);
        self.files.resized(width, height);
    }

    fn set_scale(&mut self, scale: i32) {
        self.app.text.set_scale(scale);
        self.files.text.set_scale(scale);
        self.files.appearance_changed();
        self.refresh_pair_labels();
    }

    fn appearance_changed(&mut self) {
        self.app.appearance_changed();
        self.files.appearance_changed();
        self.sync_files();
        self.refresh_pair_labels();
    }

    fn poll(&mut self, mut input: Option<&mut Input>, now: Instant) -> bool {
        let mut received = false;
        while let Ok(update) = self.updates.try_recv() {
            self.radio_update(update);
            received = true;
        }
        while let Ok(event) = self.pair_events.try_recv() {
            self.pair_event(event);
            received = true;
        }
        let mut changed = received | self.exchange.as_mut().is_ok_and(|exchange| exchange.poll());
        changed |= self.app.tick(now) && self.shown;
        if self.closing && self.close_withdrawn && !self.exchange.as_ref().is_ok_and(|c| c.busy()) {
            self.closing = false;
            self.close_withdrawn = false;
            let _ = (self.ordinary)(OrdinaryOrder::Watch(self.shown));
            changed = true;
        }
        changed |= self.sync_files();
        let availability = self.availability();
        if let Ok(controller) = &mut self.exchange {
            let files = &self.files;
            changed |= self
                .chooser
                .poll(controller, availability, |a| files.action_available(a));
        }
        changed |= self.sync_files();
        if self.animating() {
            // How far it has turned follows the clock, and the frames say
            // when to draw it. The first is drawn here: nothing has asked to
            // hear about a frame yet.
            let last = self.turned_at.replace(now);
            changed |= last.is_none();
            let elapsed = now.saturating_duration_since(last.unwrap_or(now));
            self.app.turned(elapsed.as_secs_f64() / TURN.as_secs_f64());
        } else {
            self.turned_at = None;
        }
        if let Some(input) = input.as_deref_mut() {
            changed |= if self.files.open {
                input.poll(&mut self.files, now)
            } else {
                input.poll(&mut self.app, now)
            };
        }
        self.settle_effects(input);
        changed
    }

    fn wait(&self) -> Option<Duration> {
        [self.chooser.wait(), self.app.wait()]
            .into_iter()
            .flatten()
            .min()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        if self.files.open {
            self.files.paint(canvas);
            return;
        }
        super::paint::frame(canvas, &self.app);
        if let Some(panel) = &self.app.pairing {
            panel.paint(canvas, &self.app.text);
        }
    }

    fn key_before_commands(&mut self, _: &mut Input, key: &window_shell::Key<'_>) -> bool {
        self.app
            .pairing
            .as_mut()
            .is_some_and(|panel| panel.key_before_commands(&self.app.text, key))
    }

    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        let modifiers = keys::modifiers(modifiers);
        if self.files.open {
            if input.key(
                &mut self.files,
                event.keysym.raw(),
                event.utf8.as_deref(),
                modifiers,
            ) {
                return true;
            }
            let Some(key) = keys::Key::from_keysym_as_command(event.keysym.raw()) else {
                return false;
            };
            let changed = self.files.key(key, modifiers);
            self.file_effects(input);
            return changed;
        }
        if input.key(
            &mut self.app,
            event.keysym.raw(),
            event.utf8.as_deref(),
            modifiers,
        ) {
            return true;
        }
        let Some((key, typed)) =
            keys::pressed(event.keysym.raw(), event.utf8.as_deref(), modifiers)
        else {
            return false;
        };
        if let Some(panel) = &mut self.app.pairing {
            let effect = panel.key(&self.app.text, key, modifiers.shift);
            self.pair_effect(effect);
            return true;
        }
        let changed = self.app.key(key, modifiers, typed.as_deref());
        self.settle_effects(Some(input));
        changed
    }

    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        // Losing the keyboard to another window, or for a moment to the
        // launcher, leaves a pairing alone: the device is still waiting, and
        // answering it needs the keyboard back anyway.
        self.focused = focused;
        if self.files.open {
            input.focus(&mut self.files, focused);
            return true;
        }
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
        if self.files.open {
            let moved = matches!(
                kind,
                PointerEventKind::Enter { .. }
                    | PointerEventKind::Motion { .. }
                    | PointerEventKind::Press { .. }
                    | PointerEventKind::Release { .. }
            ) && self.files.pointer_moved(x, y);
            if field_pointer(input, &mut self.files, kind, (x, y), modifiers.shift) {
                match kind {
                    PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                        self.files.press();
                    }
                    PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                        self.files.release();
                    }
                    _ => {}
                }
                return true;
            }
            let changed = match kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => moved,
                PointerEventKind::Leave { .. } => self.files.pointer_left(),
                PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                    moved | self.files.press()
                }
                PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                    moved | self.files.release()
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let pixels = Wheel::of(vertical)
                        .distance(WHEEL_ROWS, f64::from(theme::row_height()))
                        .saturating_mul(isize::try_from(theme::row_height()).unwrap_or(1));
                    self.files.scroll_by(pixels) | self.files.pointer_moved(x, y)
                }
                _ => false,
            };
            self.file_effects(input);
            return changed;
        }
        if let Some(panel) = &mut self.app.pairing {
            panel.motion(x, y);
        }
        if field_pointer(input, &mut self.app, kind, (x, y), modifiers.shift) {
            return true;
        }
        if let Some(panel) = &mut self.app.pairing {
            let effect = match kind {
                PointerEventKind::Leave { .. } => {
                    panel.leave();
                    None
                }
                PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                    panel.press(&self.app.text);
                    None
                }
                PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                    if self.focused {
                        panel.release(&self.app.text)
                    } else {
                        panel.release_without_answering(&self.app.text)
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    panel.scroll_message(&self.app.text, Wheel::of(vertical));
                    None
                }
                _ => None,
            };
            self.pair_effect(effect);
            return true;
        }
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y) | self.app.press()
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                let changed = self.app.pointer_moved(x, y) | self.app.release();
                self.settle_effects(Some(input));
                changed
            }
            PointerEventKind::Axis { vertical, .. } => {
                // A touchpad measures in pixels, and a row is however tall
                // this page draws one.
                let rows = Wheel::of(vertical).distance(WHEEL_ROWS, f64::from(theme::row_height()));
                rows != 0 && (self.app.scroll_by(rows) | self.app.pointer_moved(x, y))
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    /// Show the list of devices or the file transfers over it, whichever a search result is on. A
    /// pairing under way keeps the page.
    fn reveal(&mut self, setting: &str) -> bool {
        let files = matches!(setting, "File transfers" | "Send files" | "Receive files");
        if self.app.pairing.is_some() || self.files.open == files {
            return false;
        }
        if files {
            self.open_files();
        } else {
            self.close_files();
        }
        true
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        if self.files.open {
            return self.files.hovered_button_state();
        }
        if let Some(panel) = &self.app.pairing {
            panel.hovered_button_state(&self.app.text)
        } else {
            self.app.hovered_button_state()
        }
    }

    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        if self.files.open {
            return self.files.inspect(x, y);
        }
        serde_json::to_value(super::inspect::payload(&self.app, x, y)?).ok()
    }

    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        if self.files.open {
            return self.files.inventory(max_nodes);
        }
        serde_json::to_value(super::inspect::inventory(&self.app, max_nodes)).ok()
    }

    fn wants_frames(&self) -> bool {
        self.animating()
    }

    fn frame_done(&mut self, _: u32) -> bool {
        self.animating()
    }

    fn shown(&mut self, shown: bool) {
        self.watch(shown);
    }

    fn closing(&mut self) {
        self.revoke_pair(Failure::Closing);
        self.app.stop_search();
        self.settle_effects(None);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(feature = "test-support")]
impl BluetoothPage {
    pub fn test_permits_new(&self) -> bool {
        self.availability().permits_new()
    }
    pub fn test_radio_update(&mut self, update: Update) -> bool {
        self.radio_update(update)
    }
    pub fn test_pair_effect(&mut self, effect: Option<PairEffect>) {
        self.pair_effect(effect);
    }
    pub fn test_begin_pair(&mut self, ask: Ask) {
        self.begin_pair(ask);
    }
    pub fn test_pair_event(&mut self, event: PairEvent) {
        self.pair_event(event);
    }
    pub fn controlled(
        app: App,
        asks: mpsc::Sender<Order>,
        make_pair: PairFactory,
        make_link: LinkFactory,
        ordinary: Ordinary,
    ) -> Self {
        let (pair_updates, pair_events) = channel::channel(std::sync::Arc::new(|| {}));
        Self::build(
            app,
            Err("This controlled pairing fixture has no transfer owner.".into()),
            asks,
            mpsc::channel().1,
            pair_updates,
            pair_events,
            make_pair,
            make_link,
            ordinary,
        )
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::super::{fixture, layout};
    use super::{BluetoothPage, TURN};
    use crate::page::Page;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn page() -> BluetoothPage {
        BluetoothPage::controlled(
            fixture::app(),
            mpsc::channel().0,
            Box::new(|_, _, _, _, _| unreachable!("nothing is paired")),
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        )
    }

    #[test]
    fn the_turning_mark_follows_the_frames_its_display_shows() {
        let mut turns = Vec::new();
        for rate in [60_u32, 144, 165] {
            let mut page = page();
            assert!(page.app.searching());
            assert!(page.wants_frames());
            let start = Instant::now();
            assert!(page.poll(None, start), "the first frame is asked for");
            let phase = page.app.phase;
            for frame in 1..=rate {
                assert!(page.frame_done(0), "every frame shown draws the next");
                let before = page.app.phase;
                let now = start + Duration::from_secs(1) * frame / rate;
                assert!(
                    !page.poll(None, now),
                    "only a frame draws the mark, never a timer"
                );
                assert_ne!(page.app.phase, before, "every frame moves it");
                assert!(
                    page.wait().is_none_or(|wait| wait > TURN),
                    "no timer wakes the window to turn it"
                );
            }
            turns.push((page.app.phase - phase).rem_euclid(1.0));
        }
        let expected = 1.0 / TURN.as_secs_f64();
        for turned in turns {
            assert!((turned - expected).abs() < 1e-6, "{turned} {expected}");
        }
    }

    #[test]
    fn a_page_with_no_mark_turning_asks_for_no_frames() {
        let mut page = page();
        page.poll(None, Instant::now());
        page.files.set_open(true);
        assert!(!page.wants_frames(), "the mark is not on the file pane");
        page.files.set_open(false);
        assert!(page.wants_frames());
        fixture::discovery_stopped(&mut page.app);
        assert!(!layout::compute(&page.app).window.is_empty());
        assert!(!page.wants_frames());
        assert!(!page.frame_done(0));
        assert!(!page.poll(None, Instant::now()));
        let phase = page.app.phase;
        page.poll(None, Instant::now() + Duration::from_secs(1));
        assert_eq!(page.app.phase, phase);
    }
}
