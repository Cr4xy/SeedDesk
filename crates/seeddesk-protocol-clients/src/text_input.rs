//! One reusable text-input-v3 client. No global means ordinary keyboard input.
//! Each done batch attests the exact enabled context at its client commit.

use seeddesk_text::composition::{Context, Preedit, Purpose, Transaction, Update};
use wayland_client::{
    globals::{Global, GlobalList},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat, wl_surface::WlSurface},
    Connection, Dispatch, Proxy, QueueHandle,
};
pub use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3 as Manager,
    zwp_text_input_v3::{self, ZwpTextInputV3 as Input},
};

pub struct ManagerData;
pub struct InputData;

pub trait Handler {
    fn text_input(&mut self) -> &mut TextInput;
    fn text_input_enter(&mut self, _surface: &WlSurface) {}
    fn text_input_leave(&mut self, _surface: &WlSurface) {}
    fn text_input_transaction(&mut self, surface: &WlSurface, transaction: Transaction);
}

/// The event half of the real protocol client, also used by deterministic peers.
/// The peer commits context requests and delivers protocol events individually.
#[derive(Debug, Default)]
pub struct ProtocolState {
    context: Option<Context>,
    epoch_start: Option<u32>,
    epoch_span: u64,
    serial: u32,
    pending: Update,
    invalid: bool,
    acknowledge: bool,
}
impl ProtocolState {
    pub fn context(&self) -> Option<&Context> {
        self.context.as_ref()
    }
    pub const fn serial(&self) -> u32 {
        self.serial
    }
    /// Commit a new request, including withdrawal. Unchanged idle requests
    /// emit nothing; acknowledging done forces one new commit.
    pub fn set_context(&mut self, context: Option<Context>, force: bool) -> bool {
        let context = context.filter(|c| c.validate().is_ok());
        if !force && self.context == context {
            return false;
        }
        let same_epoch = self
            .context
            .as_ref()
            .zip(context.as_ref())
            .is_some_and(|(old, new)| {
                old.target == new.target
                    && old.purpose == new.purpose
                    && old.sensitive == new.sensitive
                    && old.surrounding == new.surrounding
            });
        if !same_epoch {
            self.pending = Update::default();
            self.invalid = false;
            self.acknowledge = false;
        }
        self.context = context;
        self.serial = self.serial.wrapping_add(1);
        if self.context.is_none() {
            self.epoch_start = None;
            self.epoch_span = 0;
        } else if same_epoch {
            self.epoch_span = self.epoch_span.saturating_add(1);
        } else {
            self.epoch_start = Some(self.serial);
            self.epoch_span = 0;
        }
        true
    }
    pub fn reset(&mut self) {
        self.context = None;
        self.epoch_start = None;
        self.epoch_span = 0;
        self.pending = Update::default();
        self.invalid = false;
        self.acknowledge = false;
    }
    /// Consume after applying the batch, before publishing the resulting model.
    /// Only done matching the latest client commit requests an acknowledgement.
    pub fn take_acknowledgement(&mut self) -> bool {
        std::mem::take(&mut self.acknowledge)
    }
    pub fn preedit(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        let preedit = Preedit {
            text: text.unwrap_or_default(),
            cursor_begin,
            cursor_end,
        };
        if preedit.validate().is_err() {
            self.invalid = true;
            return;
        }
        self.pending.preedit = Some(preedit);
    }
    pub fn commit(&mut self, text: Option<String>) {
        if text.as_ref().is_some_and(|t| t.contains('\0')) {
            self.invalid = true;
        } else {
            self.pending.commit = text;
        }
    }
    pub fn delete(&mut self, before: u32, after: u32) {
        self.pending.delete_before = before;
        self.pending.delete_after = after;
    }
    pub fn done(&mut self, serial: u32) -> Option<Transaction> {
        let update = std::mem::take(&mut self.pending);
        let invalid = std::mem::take(&mut self.invalid);
        if invalid {
            return None;
        }
        let target = self.context.as_ref()?.target;
        let start = self.epoch_start?;
        if u64::from(serial.wrapping_sub(start)) > self.epoch_span {
            return None;
        }
        self.acknowledge |= serial == self.serial;
        Some(Transaction {
            target,
            serial,
            update,
        })
    }
}

#[derive(Default)]
pub struct TextInput {
    manager: Option<Manager>,
    seats: Vec<Seat>,
    requested: Option<(WlSurface, Context)>,
}
struct Seat {
    seat: WlSeat,
    input: Input,
    surface: Option<WlSurface>,
    state: ProtocolState,
}
impl TextInput {
    pub fn bind<S>(globals: &GlobalList, qh: &QueueHandle<S>) -> Self
    where
        S: Dispatch<Manager, ManagerData> + 'static,
    {
        globals
            .contents()
            .with_list(|list| Self::bind_registry(globals.registry(), list, qh))
    }
    fn bind_registry<S>(registry: &WlRegistry, globals: &[Global], qh: &QueueHandle<S>) -> Self
    where
        S: Dispatch<Manager, ManagerData> + 'static,
    {
        let manager = globals
            .iter()
            .find(|g| g.interface == Manager::interface().name)
            .filter(|g| g.version >= 1)
            .map(|g| registry.bind(g.name, 1, qh, ManagerData));
        Self {
            manager,
            seats: Vec::new(),
            requested: None,
        }
    }

    pub fn available(&self) -> bool {
        self.manager.is_some()
    }
    pub fn add_seat<S>(&mut self, qh: &QueueHandle<S>, seat: &WlSeat)
    where
        S: Dispatch<Input, InputData> + 'static,
    {
        if self.seats.iter().any(|s| &s.seat == seat) {
            return;
        }
        if let Some(manager) = &self.manager {
            self.seats.push(Seat {
                seat: seat.clone(),
                input: manager.get_text_input(seat, qh, InputData),
                surface: None,
                state: ProtocolState::default(),
            });
        }
    }
    pub fn remove_seat(&mut self, seat: &WlSeat) {
        self.seats.retain(|s| {
            if &s.seat == seat {
                s.input.destroy();
                false
            } else {
                true
            }
        });
    }
    /// Publish the model after dispatch, even when unchanged: a matching done
    /// schedules one acknowledgement here, after its adapter applied the batch.
    /// Idle calls without done or a context change emit no protocol commit.
    pub fn set_context(&mut self, surface: &WlSurface, context: Option<Context>) -> bool {
        self.requested = context
            .filter(|c| c.validate().is_ok())
            .map(|c| (surface.clone(), c));
        let mut changed = false;
        for seat in &mut self.seats {
            let context = self
                .requested
                .as_ref()
                .filter(|(s, _)| seat.surface.as_ref() == Some(s))
                .map(|(_, c)| c.clone());
            let acknowledge = seat.state.take_acknowledgement();
            changed |= seat.send(context, acknowledge);
        }
        changed
    }
    /// Force an engine reset after a local key, pointer edit or modal change.
    /// The next context update enables it with a fresh serial.
    pub fn clear(&mut self) {
        self.requested = None;
        for seat in &mut self.seats {
            seat.state.take_acknowledgement();
            seat.send(None, false);
        }
    }
}
impl Seat {
    fn send(&mut self, context: Option<Context>, force: bool) -> bool {
        let old = self.state.context().cloned();
        if !self.state.set_context(context, force) {
            return false;
        }
        let Some(context) = self.state.context() else {
            self.input.disable();
            self.input.commit();
            return true;
        };
        let reset = old.as_ref().is_none_or(|previous| {
            previous.target.identity != context.target.identity
                || previous.purpose != context.purpose
                || previous.surrounding.is_some() != context.surrounding.is_some()
        });
        if reset {
            if old.is_some() {
                self.input.disable();
            }
            self.input.enable();
        }
        use zwp_text_input_v3::{ChangeCause, ContentHint, ContentPurpose};
        let purpose = match context.purpose {
            Purpose::Normal => ContentPurpose::Normal,
            Purpose::Search => ContentPurpose::Normal,
            Purpose::Password => ContentPurpose::Password,
            Purpose::Terminal => ContentPurpose::Terminal,
            Purpose::Email => ContentPurpose::Email,
            Purpose::Url => ContentPurpose::Url,
            Purpose::Number => ContentPurpose::Number,
        };
        self.input.set_content_type(ContentHint::None, purpose);
        if let Some(surrounding) = &context.surrounding {
            self.input.set_surrounding_text(
                surrounding.text.clone(),
                surrounding.cursor as i32,
                surrounding.anchor as i32,
            );
        }
        self.input.set_text_change_cause(if force {
            ChangeCause::InputMethod
        } else {
            ChangeCause::Other
        });
        let r = context.cursor_rectangle;
        self.input.set_cursor_rectangle(r.x, r.y, r.width, r.height);
        self.input.commit();
        true
    }
}
impl Drop for TextInput {
    fn drop(&mut self) {
        for seat in &self.seats {
            seat.input.destroy();
        }
        if let Some(manager) = &self.manager {
            manager.destroy();
        }
    }
}
impl<S: Dispatch<Manager, ManagerData>> Dispatch<Manager, ManagerData, S> for TextInput {
    fn event(
        _: &mut S,
        _: &Manager,
        _: <Manager as Proxy>::Event,
        _: &ManagerData,
        _: &Connection,
        _: &QueueHandle<S>,
    ) {
    }
}
impl<S: Handler + Dispatch<Input, InputData> + 'static> Dispatch<Input, InputData, S>
    for TextInput
{
    fn event(
        state: &mut S,
        proxy: &Input,
        event: zwp_text_input_v3::Event,
        _: &InputData,
        _: &Connection,
        _: &QueueHandle<S>,
    ) {
        use zwp_text_input_v3::Event;
        let client = state.text_input();
        let Some(seat) = client.seats.iter_mut().find(|s| &s.input == proxy) else {
            return;
        };
        match event {
            Event::Enter { surface } => {
                seat.surface = Some(surface.clone());
                seat.state.reset();
                let requested = client
                    .requested
                    .as_ref()
                    .filter(|(s, _)| s == &surface)
                    .map(|(_, c)| c.clone());
                seat.send(requested, false);
                state.text_input_enter(&surface);
            }
            Event::Leave { surface } => {
                seat.surface = None;
                seat.state.reset();
                state.text_input_leave(&surface);
            }
            Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => seat.state.preedit(text, cursor_begin, cursor_end),
            Event::CommitString { text } => seat.state.commit(text),
            Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => seat.state.delete(before_length, after_length),
            Event::Done { serial } => {
                let done = seat.state.done(serial).zip(seat.surface.clone());
                if let Some((transaction, surface)) = done {
                    state.text_input_transaction(&surface, transaction);
                }
            }
            _ => {}
        }
    }
}

#[macro_export]
macro_rules! delegate_text_input {
    ($state:ty) => {
        wayland_client::delegate_dispatch!($state: [$crate::text_input::Manager: $crate::text_input::ManagerData] => $crate::text_input::TextInput);
        wayland_client::delegate_dispatch!($state: [$crate::text_input::Input: $crate::text_input::InputData] => $crate::text_input::TextInput);
    };
}

#[cfg(test)]
mod tests;
