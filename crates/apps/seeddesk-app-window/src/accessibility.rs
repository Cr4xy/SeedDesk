//! AT-SPI bridge over `seeddesk_ui::accessibility`; opaque document/terminal/game/picture content
//! is never fabricated as a tree, and nothing describes or registers until `org.a11y.Status`
//! enables screen-reader access. Bus I/O runs off the window loop, while the UI loop alone
//! dispatches actions after reconfirming targets against the current inventory and point provider
//! (`docs/agents/reference/ACCESSIBILITY.md`).

mod editing;

use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use seeddesk_app_ui::inventory::{InventoryAnswer, Value as Fact};
use seeddesk_ui::accessibility as engine;

use crate::dbus;

pub(crate) use editing::edit_field;
pub use engine::{
    Action, CharacterSelection, Range, Target, TextAnswer, TextChange, TextError, TextQuery,
    TextQueryKind, TextRectangle, TextState, TextUpdate,
};

/// One window's current observation, made on its UI thread.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowSnapshot(engine::WindowSnapshot);

impl WindowSnapshot {
    pub fn new(
        id: u32,
        title: &str,
        focused: bool,
        size: (i32, i32),
        answer: &impl InventoryAnswer,
    ) -> Self {
        Self(engine::WindowSnapshot::new(
            id,
            title,
            focused,
            size,
            answer.is_available().then_some(answer),
        ))
    }

    pub(crate) fn semantic(
        id: u32,
        title: &str,
        focused: bool,
        size: (i32, i32),
        answer: &impl InventoryAnswer,
    ) -> Self {
        Self(engine::WindowSnapshot::semantic(
            id,
            title,
            focused,
            size,
            answer.is_available().then_some(answer),
        ))
    }

    pub fn owner_text(&mut self, control_id: &str, state: TextState) -> bool {
        self.0.owner_text(control_id, state)
    }
    pub fn text_update(&mut self, update: TextUpdate) {
        self.0.text_update(update);
    }
    pub fn attach_context_menu(&mut self, at: (f64, f64)) {
        self.0.attach_context_menu(at);
    }
    pub fn arrival(&mut self, control_id: &str, identity: u64) {
        self.0.arrival(control_id, identity);
    }
    pub(crate) fn controls_revision(&self) -> Option<u64> {
        self.0.controls_revision
    }
    pub(crate) fn set_controls_revision(&mut self, revision: Option<u64>) {
        self.0.controls_revision = revision;
    }
    pub(crate) fn clear_owner_text(&mut self) {
        self.0.clear_owner_text();
    }
    pub(crate) fn matches_window(
        &self,
        id: u32,
        title: &str,
        focused: bool,
        size: (i32, i32),
    ) -> bool {
        self.0.matches_window(id, title, focused, size)
    }
    pub(crate) fn confirms_text(&self, target: &Target, revision: u64) -> bool {
        self.0.confirms_text(target, revision)
    }

    /// Attach the active shared field to the control whose visible region
    /// contains its content box. Never infer a field from nearby wording.
    pub fn field(&mut self, area: crate::geom::Rect, field: &crate::field::Field) {
        if self.owner_field(area, field, None) {
            return;
        }
        let text = if field.is_secret() {
            None
        } else {
            field.inventory_value().and_then(|value| match value {
                Fact::Text {
                    text,
                    complete,
                    selection,
                } => Some(engine::Text {
                    text,
                    complete,
                    selection: selection.map(|selection| engine::TextSelection {
                        anchor: selection.anchor,
                        cursor: selection.cursor,
                    }),
                }),
                _ => None,
            })
        };
        self.0
            .attach_text_field(centre(area), text, field.is_sensitive());
    }

    pub(crate) fn owner_field(
        &mut self,
        area: crate::geom::Rect,
        field: &crate::field::Field,
        activation: Option<&crate::field::FieldActivation>,
    ) -> bool {
        if let Some(state) = field.accessibility_state(activation) {
            return self
                .0
                .attach_owner_field(centre(area), &field.accessibility_id(), state);
        }
        if field.accessibility_secret() {
            self.0.attach_text_field(centre(area), None, true);
            return true;
        }
        false
    }

    /// Augment a described control without changing the diagnostic schema.
    /// Numeric values are never guessed from localized label text.
    pub fn range(&mut self, area: crate::geom::Rect, value: Range) {
        self.0.attach_range(centre(area), value);
    }

    pub fn confirms(&self, target: &Target, action: &Action) -> bool {
        self.0.confirms(target, action)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn into_engine(self) -> engine::WindowSnapshot {
        self.0
    }
}

fn centre(area: crate::geom::Rect) -> (f64, f64) {
    (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    )
}

pub(crate) struct Session(
    engine::Session,
    std::cell::Cell<(bool, u64)>,
    crate::field::FieldActivation,
);

impl Session {
    pub(crate) fn start(application: &str, wake: calloop::channel::Sender<()>) -> Self {
        Self::with_transport(application, wake, engine::Discovery::Environment, Transport)
    }

    pub(crate) fn with_transport(
        application: &str,
        wake: calloop::channel::Sender<()>,
        discovery: engine::Discovery,
        transport: impl engine::Transport,
    ) -> Self {
        let wake: engine::Wake = Arc::new(move || {
            let _ = wake.send(());
        });
        Self(
            engine::Session::start(application, discovery, transport, wake),
            std::cell::Cell::new((false, 0)),
            crate::field::FieldActivation::default(),
        )
    }

    /// A session with no bus thread, whose wish for access a test sets.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn detached() -> Self {
        Self(
            engine::Session::detached(),
            std::cell::Cell::new((false, 0)),
            crate::field::FieldActivation::default(),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_wanted(&self, wanted: bool) {
        self.0.set_wanted(wanted);
    }

    pub(crate) fn enabled_changed(&self) -> Option<bool> {
        let (epoch, wanted) = loop {
            let epoch = self.0.activation_epoch();
            let wanted = self.0.wanted();
            if epoch == self.0.activation_epoch() {
                break (epoch, wanted);
            }
        };
        let (previous, observed) = self.1.get();
        // An idle UI can receive off/on wakes together. Retire journals before
        // enabling the new lifetime even when it never sampled wanted=false.
        let next = wanted && !(previous && observed != epoch);
        self.1.set((next, epoch));
        if previous != next {
            self.2.set(next);
            Some(next)
        } else {
            None
        }
    }
    pub(crate) fn field_activation(&self) -> &crate::field::FieldActivation {
        &self.2
    }
    pub(crate) fn window_snapshot(&self, id: u32) -> Option<WindowSnapshot> {
        self.0.window_snapshot(id).map(WindowSnapshot)
    }
    pub(crate) fn take_query(&self) -> Option<engine::QueryRequest> {
        self.0.take_query()
    }
    pub(crate) fn answer_query(
        &self,
        request: engine::QueryRequest,
        result: Result<TextAnswer, TextError>,
    ) {
        self.0.answer_query(request, result);
    }

    pub(crate) fn needs_update(
        &self,
        windows: &[(u32, &str, bool, (i32, i32))],
        dirty: bool,
    ) -> bool {
        self.0
            .needs_update_in_activation(self.1.get().1, windows, dirty)
    }

    pub(crate) fn update(&self, windows: Vec<WindowSnapshot>) {
        self.0
            .update(windows.into_iter().map(|window| window.0).collect());
    }

    pub(crate) fn stop(&self) {
        self.2.set(false);
        self.0.stop();
    }

    pub(crate) fn take(&self) -> Option<engine::Request> {
        self.0.take()
    }

    pub(crate) fn answer(&self, request: engine::Request, accepted: bool) {
        self.0.answer(request, accepted);
    }
}

struct Transport;

struct Bus(dbus::Connection);

impl engine::Transport for Transport {
    type Bus = Bus;

    fn connect(&mut self, socket: &Path, budget: Duration) -> io::Result<Bus> {
        let mut connection = dbus::Connection::connect_with_timeout(socket, budget).map_err(io)?;
        connection.set_read_timeout(budget).map_err(io)?;
        connection.set_write_timeout(budget).map_err(io)?;
        Ok(Bus(connection))
    }

    fn interrupter(&self, bus: &Bus) -> io::Result<UnixStream> {
        bus.0.interrupter().map_err(io)
    }
}

impl engine::Bus for Bus {
    fn unique_name(&self) -> &str {
        self.0.unique_name()
    }

    fn send(&mut self, message: engine::Message) -> io::Result<u32> {
        self.0.send_serial(outgoing(message)).map_err(io)
    }

    fn wait_for_message(&mut self, wait: Duration) -> io::Result<Option<engine::Message>> {
        Ok(self.0.wait_for_message(wait).map_err(io)?.map(incoming))
    }

    fn wait_for_message_or_wake(
        &mut self,
        wait: Option<Duration>,
        wake: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> io::Result<Option<engine::Message>> {
        Ok(self
            .0
            .wait_for_message_or_wake(wait, wake)
            .map_err(io)?
            .map(incoming))
    }
}

fn io(error: dbus::Error) -> io::Error {
    let kind = match &error {
        dbus::Error::Protocol(_) => io::ErrorKind::InvalidData,
        dbus::Error::Remote { name, .. } if name == "org.freedesktop.DBus.Error.AccessDenied" => {
            io::ErrorKind::PermissionDenied
        }
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error.to_string())
}

fn outgoing(message: engine::Message) -> dbus::Message {
    dbus::Message {
        kind: message.kind,
        flags: message.flags,
        serial: message.serial,
        path: message.path,
        interface: message.interface,
        member: message.member,
        error_name: message.error_name,
        reply_serial: message.reply_serial,
        destination: message.destination,
        sender: message.sender,
        body: message.body.into_iter().map(outgoing_value).collect(),
    }
}

fn incoming(message: dbus::Message) -> engine::Message {
    engine::Message {
        kind: message.kind,
        flags: message.flags,
        serial: message.serial,
        path: message.path,
        interface: message.interface,
        member: message.member,
        error_name: message.error_name,
        reply_serial: message.reply_serial,
        destination: message.destination,
        sender: message.sender,
        body: message.body.into_iter().map(incoming_value).collect(),
    }
}

fn outgoing_value(value: engine::Value) -> dbus::Value {
    use engine::Value as V;
    match value {
        V::Byte(value) => dbus::Value::Byte(value),
        V::Bytes(value) => dbus::Value::Bytes(value),
        V::Bool(value) => dbus::Value::Bool(value),
        V::U16(value) => dbus::Value::U16(value),
        V::I16(value) => dbus::Value::I16(value),
        V::U32(value) => dbus::Value::U32(value),
        V::I32(value) => dbus::Value::I32(value),
        V::U64(value) => dbus::Value::U64(value),
        V::I64(value) => dbus::Value::I64(value),
        V::Double(value) => dbus::Value::Double(value),
        V::Str(value) => dbus::Value::Str(value),
        V::ObjectPath(value) => dbus::Value::ObjectPath(value),
        V::Signature(value) => dbus::Value::Signature(value),
        V::Array { element, items } => dbus::Value::Array {
            element,
            items: items.into_iter().map(outgoing_value).collect(),
        },
        V::Struct(fields) => dbus::Value::Struct(fields.into_iter().map(outgoing_value).collect()),
        V::DictEntry(key, value) => dbus::Value::DictEntry(
            Box::new(outgoing_value(*key)),
            Box::new(outgoing_value(*value)),
        ),
        V::Variant(value) => dbus::Value::Variant(Box::new(outgoing_value(*value))),
    }
}

fn incoming_value(value: dbus::Value) -> engine::Value {
    use dbus::Value as V;
    match value {
        V::Byte(value) => engine::Value::Byte(value),
        V::Bytes(value) => engine::Value::Bytes(value),
        V::Bool(value) => engine::Value::Bool(value),
        V::U16(value) => engine::Value::U16(value),
        V::I16(value) => engine::Value::I16(value),
        V::U32(value) => engine::Value::U32(value),
        V::I32(value) => engine::Value::I32(value),
        V::U64(value) => engine::Value::U64(value),
        V::I64(value) => engine::Value::I64(value),
        V::Double(value) => engine::Value::Double(value),
        V::Str(value) => engine::Value::Str(value),
        V::ObjectPath(value) => engine::Value::ObjectPath(value),
        V::Signature(value) => engine::Value::Signature(value),
        V::Array { element, items } => engine::Value::Array {
            element,
            items: items.into_iter().map(incoming_value).collect(),
        },
        V::Struct(fields) => {
            engine::Value::Struct(fields.into_iter().map(incoming_value).collect())
        }
        V::DictEntry(key, value) => engine::Value::DictEntry(
            Box::new(incoming_value(*key)),
            Box::new(incoming_value(*value)),
        ),
        V::Variant(value) => engine::Value::Variant(Box::new(incoming_value(*value))),
    }
}

#[cfg(test)]
mod tests;
