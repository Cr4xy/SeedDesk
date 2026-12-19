//! The X Input Method protocol, as an X11 program's Xlib speaks it to a server.
//!
//! An X11 program that types through an input method opens a connection to an
//! input-method server, creates an input context for each of its text fields,
//! and tells the server which context has the focus and where its text cursor
//! stands. The server answers with composed text: committed, or still being
//! composed. This module is that server's half of the conversation for one
//! connection, with no I/O of its own: bytes in, messages and focus changes
//! out. [`super::input_method`] carries the bytes over the X server and turns
//! the focus into an ordinary Wayland text field.
//!
//! Only what Xlib, and the toolkits and programs built on it, actually use is
//! spoken. Keys are never forwarded through the protocol: the engine takes the
//! keyboard in the compositor, before the X server sees a key, and hands back
//! the keys it does not want, which then reach the program as ordinary key
//! events. Text is sent as COMPOUND_TEXT, the one encoding Xlib negotiates,
//! with anything beyond ASCII in its UTF-8 segment.

use std::collections::BTreeMap;

const XIM_CONNECT: u8 = 1;
const XIM_CONNECT_REPLY: u8 = 2;
const XIM_DISCONNECT: u8 = 3;
const XIM_DISCONNECT_REPLY: u8 = 4;
const XIM_ERROR: u8 = 20;
const XIM_OPEN: u8 = 30;
const XIM_OPEN_REPLY: u8 = 31;
const XIM_CLOSE: u8 = 32;
const XIM_CLOSE_REPLY: u8 = 33;
const XIM_TRIGGER_NOTIFY: u8 = 35;
const XIM_TRIGGER_NOTIFY_REPLY: u8 = 36;
const XIM_ENCODING_NEGOTIATION: u8 = 38;
const XIM_ENCODING_NEGOTIATION_REPLY: u8 = 39;
const XIM_QUERY_EXTENSION: u8 = 40;
const XIM_QUERY_EXTENSION_REPLY: u8 = 41;
const XIM_SET_IM_VALUES: u8 = 42;
const XIM_SET_IM_VALUES_REPLY: u8 = 43;
const XIM_GET_IM_VALUES: u8 = 44;
const XIM_GET_IM_VALUES_REPLY: u8 = 45;
const XIM_CREATE_IC: u8 = 50;
const XIM_CREATE_IC_REPLY: u8 = 51;
const XIM_DESTROY_IC: u8 = 52;
const XIM_DESTROY_IC_REPLY: u8 = 53;
const XIM_SET_IC_VALUES: u8 = 54;
const XIM_SET_IC_VALUES_REPLY: u8 = 55;
const XIM_GET_IC_VALUES: u8 = 56;
const XIM_GET_IC_VALUES_REPLY: u8 = 57;
const XIM_SET_IC_FOCUS: u8 = 58;
const XIM_UNSET_IC_FOCUS: u8 = 59;
const XIM_FORWARD_EVENT: u8 = 60;
const XIM_SYNC: u8 = 61;
const XIM_SYNC_REPLY: u8 = 62;
const XIM_COMMIT: u8 = 63;
const XIM_RESET_IC: u8 = 64;
const XIM_RESET_IC_REPLY: u8 = 65;
const XIM_STR_CONVERSION_REPLY: u8 = 72;
const XIM_PREEDIT_START: u8 = 73;
const XIM_PREEDIT_START_REPLY: u8 = 74;
const XIM_PREEDIT_DRAW: u8 = 75;
const XIM_PREEDIT_CARET_REPLY: u8 = 77;
const XIM_PREEDIT_DONE: u8 = 78;

/// `XIM_ERROR`'s flags: which of its two identifiers mean anything.
const ERROR_IM_VALID: u16 = 1;
const ERROR_IC_VALID: u16 = 2;
const BAD_STYLE: u16 = 2;
const BAD_PROTOCOL: u16 = 13;

/// The flag of an `XIM_FORWARD_EVENT` or `XIM_COMMIT` that asks for an
/// `XIM_SYNC_REPLY` before the client goes on.
const SYNCHRONOUS: u16 = 1;
/// The flag of an `XIM_COMMIT` that carries a string.
const LOOKUP_CHARS: u16 = 2;

/// `XIM_PREEDIT_DRAW`'s status bits.
const PREEDIT_NO_STRING: u32 = 1;
const PREEDIT_NO_FEEDBACK: u32 = 2;
/// `XIMUnderline`: how text still being composed is marked.
const FEEDBACK_UNDERLINE: u32 = 2;

const PREEDIT_CALLBACKS: u32 = 0x0002;
const PREEDIT_POSITION: u32 = 0x0004;
const PREEDIT_NOTHING: u32 = 0x0008;
const PREEDIT_NONE: u32 = 0x0010;
const STATUS_CALLBACKS: u32 = 0x0200;
const STATUS_NOTHING: u32 = 0x0400;
const STATUS_NONE: u32 = 0x0800;

/// Accepted XIM styles: PREEDIT_CALLBACKS receives live preedit updates; other styles get committed
/// text only while candidates track the cursor.
/// STATUS_CALLBACKS is accepted, but status callbacks are never invoked since no status area is
/// drawn.
const STYLES: [u32; 8] = [
    PREEDIT_CALLBACKS | STATUS_NOTHING,
    PREEDIT_CALLBACKS | STATUS_CALLBACKS,
    PREEDIT_CALLBACKS | STATUS_NONE,
    PREEDIT_POSITION | STATUS_NOTHING,
    PREEDIT_POSITION | STATUS_NONE,
    PREEDIT_NOTHING | STATUS_NOTHING,
    PREEDIT_NOTHING | STATUS_NONE,
    PREEDIT_NONE | STATUS_NONE,
];

/// The X event mask bits a program is told to pass through `XFilterEvent`.
const KEY_PRESS_MASK: u32 = 1;
const KEY_RELEASE_MASK: u32 = 2;

const TYPE_SEPARATOR: u16 = 0;
const TYPE_CARD32: u16 = 3;
const TYPE_WINDOW: u16 = 5;
const TYPE_STYLES: u16 = 10;
const TYPE_RECTANGLE: u16 = 11;
const TYPE_POINT: u16 = 12;
const TYPE_FONT_SET: u16 = 13;
const TYPE_NEST: u16 = 0x7fff;

const QUERY_INPUT_STYLE: u16 = 0;
const IM_ATTRIBUTES: [(u16, u16, &str); 1] = [(QUERY_INPUT_STYLE, TYPE_STYLES, "queryInputStyle")];

const INPUT_STYLE: u16 = 0;
const CLIENT_WINDOW: u16 = 1;
const FOCUS_WINDOW: u16 = 2;
const FILTER_EVENTS: u16 = 3;
const PREEDIT_ATTRIBUTES: u16 = 4;
const STATUS_ATTRIBUTES: u16 = 5;
const FONT_SET: u16 = 6;
const AREA: u16 = 7;
const AREA_NEEDED: u16 = 8;
const SPOT_LOCATION: u16 = 14;
const LINE_SPACE: u16 = 15;
const SEPARATOR: u16 = 16;

/// The input-context attributes, by the identifiers this server gives them.
/// The names are Xlib's own; a program may set any of them, and the ones this
/// server has no use for are accepted and kept no further.
const IC_ATTRIBUTES: [(u16, u16, &str); 17] = [
    (INPUT_STYLE, TYPE_CARD32, "inputStyle"),
    (CLIENT_WINDOW, TYPE_WINDOW, "clientWindow"),
    (FOCUS_WINDOW, TYPE_WINDOW, "focusWindow"),
    (FILTER_EVENTS, TYPE_CARD32, "filterEvents"),
    (PREEDIT_ATTRIBUTES, TYPE_NEST, "preeditAttributes"),
    (STATUS_ATTRIBUTES, TYPE_NEST, "statusAttributes"),
    (FONT_SET, TYPE_FONT_SET, "fontSet"),
    (AREA, TYPE_RECTANGLE, "area"),
    (AREA_NEEDED, TYPE_RECTANGLE, "areaNeeded"),
    (9, TYPE_CARD32, "colorMap"),
    (10, TYPE_CARD32, "stdColorMap"),
    (11, TYPE_CARD32, "foreground"),
    (12, TYPE_CARD32, "background"),
    (13, TYPE_CARD32, "backgroundPixmap"),
    (SPOT_LOCATION, TYPE_POINT, "spotLocation"),
    (LINE_SPACE, TYPE_CARD32, "lineSpace"),
    (SEPARATOR, TYPE_SEPARATOR, "separatorofNestedList"),
];

/// How much one connection may hold of a message it has not finished
/// sending. The largest message the protocol can state is a quarter of a
/// megabyte; nothing a real program sends comes near it.
const MAX_INBOX: usize = 1 << 20;

/// The most bytes of text one message carries. A committed or composed string
/// is a few characters; this keeps every length within its 16-bit field.
const MAX_TEXT: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Big,
    Little,
}

impl Order {
    fn u16(self, bytes: [u8; 2]) -> u16 {
        match self {
            Self::Big => u16::from_be_bytes(bytes),
            Self::Little => u16::from_le_bytes(bytes),
        }
    }

    fn u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::Big => u32::from_be_bytes(bytes),
            Self::Little => u32::from_le_bytes(bytes),
        }
    }
}

/// A malformed message, or one out of order. The connection ends on it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ProtocolError(&'static str);

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

type Result<T> = std::result::Result<T, ProtocolError>;

struct Reader<'a> {
    order: Order,
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(order: Order, bytes: &'a [u8]) -> Self {
        Self {
            order,
            bytes,
            at: 0,
        }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(ProtocolError("a message is shorter than its contents"))?;
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(self.order.u16([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(self.order.u32([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        self.take(count).map(|_| ())
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }
}

fn pad(length: usize) -> usize {
    (4 - length % 4) % 4
}

struct Writer {
    order: Order,
    bytes: Vec<u8>,
}

impl Writer {
    fn new(order: Order) -> Self {
        Self {
            order,
            bytes: Vec::new(),
        }
    }

    fn u16(&mut self, value: u16) -> &mut Self {
        self.bytes.extend_from_slice(&match self.order {
            Order::Big => value.to_be_bytes(),
            Order::Little => value.to_le_bytes(),
        });
        self
    }

    fn u32(&mut self, value: u32) -> &mut Self {
        self.bytes.extend_from_slice(&match self.order {
            Order::Big => value.to_be_bytes(),
            Order::Little => value.to_le_bytes(),
        });
        self
    }

    fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.bytes.extend_from_slice(bytes);
        self
    }

    fn pad(&mut self, length: usize) -> &mut Self {
        self.bytes.resize(self.bytes.len() + pad(length), 0);
        self
    }

    fn message(mut self, major: u8) -> Vec<u8> {
        let length = self.bytes.len();
        self.pad(length);
        let units = u16::try_from(self.bytes.len() / 4).unwrap_or(u16::MAX);
        let mut message = Writer::new(self.order);
        message.bytes.extend_from_slice(&[major, 0]);
        message.u16(units);
        message.bytes.extend(self.bytes);
        message.bytes
    }
}

/// Encode as COMPOUND_TEXT with UTF-8 segment; strip control chars (except \t/\n) to prevent
/// escape-sequence injection.
pub(super) fn compound_text(text: &str) -> Vec<u8> {
    let text = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\t' || *c == '\n')
        .collect::<String>();
    if text.is_ascii() {
        return text.into_bytes();
    }
    let mut encoded = b"\x1b%G".to_vec();
    encoded.extend_from_slice(text.as_bytes());
    encoded.extend_from_slice(b"\x1b%@");
    encoded
}

fn bounded(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Context {
    pub(super) style: u32,
    pub(super) client_window: u32,
    pub(super) focus_window: u32,
    /// Where the text cursor stands, in the focus window's pixels: the
    /// baseline at which composed text would be drawn.
    pub(super) spot: Option<(i16, i16)>,
    /// The height of a line of the field's text, in pixels.
    pub(super) line_space: Option<u32>,
    /// How many characters of composed text the program is showing, while it
    /// shows any.
    preedit: Option<usize>,
}

impl Context {
    /// The window the context's coordinates are measured in.
    pub(super) fn window(&self) -> u32 {
        if self.focus_window != 0 {
            self.focus_window
        } else {
            self.client_window
        }
    }

    fn draws_preedit(&self) -> bool {
        self.style & PREEDIT_CALLBACKS != 0
    }
}

#[derive(Default)]
struct Method {
    contexts: BTreeMap<u16, Context>,
    next_context: u16,
}

/// A context, by the input method and the context identifier its connection
/// gave it.
pub(super) type ContextId = (u16, u16);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Send(Vec<u8>),
    Focus(ContextId),
    Unfocus(ContextId),
    /// The context's window or text cursor moved.
    Moved(ContextId),
    Gone(ContextId),
}

#[derive(Default)]
pub(super) struct Connection {
    order: Option<Order>,
    inbox: Vec<u8>,
    methods: BTreeMap<u16, Method>,
    next_method: u16,
}

impl Connection {
    pub(super) fn context(&self, id: ContextId) -> Option<&Context> {
        self.methods.get(&id.0)?.contexts.get(&id.1)
    }

    fn context_mut(&mut self, id: ContextId) -> Option<&mut Context> {
        self.methods.get_mut(&id.0)?.contexts.get_mut(&id.1)
    }

    pub(super) fn contexts(&self) -> Vec<ContextId> {
        self.methods
            .iter()
            .flat_map(|(method, entry)| entry.contexts.keys().map(|context| (*method, *context)))
            .collect()
    }

    /// Parses incoming bytes and returns outcomes for every completed message.
    /// When padded is true (fixed-size frames), trailing zeroes after the last whole message are
    /// dropped instead of read as a new message.
    pub(super) fn receive(&mut self, bytes: &[u8], padded: bool) -> Result<Vec<Outcome>> {
        if self.inbox.len() + bytes.len() > MAX_INBOX {
            return Err(ProtocolError("a client sent an oversized message"));
        }
        self.inbox.extend_from_slice(bytes);
        let mut outcomes = Vec::new();
        loop {
            if self.inbox.len() < 4 || (padded && self.inbox[0] == 0) {
                break;
            }
            let order = match self.order {
                Some(order) => order,
                None => {
                    if self.inbox.len() < 5 {
                        break;
                    }
                    match self.inbox[4] {
                        0x42 => Order::Big,
                        0x6c => Order::Little,
                        _ => return Err(ProtocolError("a client named no byte order")),
                    }
                }
            };
            let units = usize::from(order.u16([self.inbox[2], self.inbox[3]]));
            let length = 4 + units * 4;
            if self.inbox.len() < length {
                break;
            }
            let message = self.inbox.drain(..length).collect::<Vec<_>>();
            self.answer(order, &message, &mut outcomes)?;
        }
        if padded {
            self.inbox.clear();
        }
        Ok(outcomes)
    }

    fn answer(&mut self, order: Order, message: &[u8], outcomes: &mut Vec<Outcome>) -> Result<()> {
        let major = message[0];
        let mut body = Reader::new(order, &message[4..]);
        if self.order.is_none() {
            if major != XIM_CONNECT {
                return Err(ProtocolError("a client spoke before connecting"));
            }
            self.order = Some(order);
            outcomes.push(Outcome::Send(
                {
                    let mut reply = Writer::new(order);
                    reply.u16(1).u16(0);
                    reply
                }
                .message(XIM_CONNECT_REPLY),
            ));
            return Ok(());
        }
        let send = |outcomes: &mut Vec<Outcome>, major: u8, write: &dyn Fn(&mut Writer)| {
            let mut writer = Writer::new(order);
            write(&mut writer);
            outcomes.push(Outcome::Send(writer.message(major)));
        };
        match major {
            XIM_DISCONNECT => {
                for id in self.contexts() {
                    outcomes.push(Outcome::Gone(id));
                }
                self.methods.clear();
                send(outcomes, XIM_DISCONNECT_REPLY, &|_| {});
            }
            XIM_OPEN => {
                let length = usize::from(body.u8()?);
                body.skip(length)?;
                self.next_method = self.next_method.wrapping_add(1).max(1);
                let method = self.next_method;
                self.methods.insert(method, Method::default());
                send(outcomes, XIM_OPEN_REPLY, &|reply| {
                    let im = attribute_list(order, &IM_ATTRIBUTES);
                    let ic = attribute_list(order, &IC_ATTRIBUTES);
                    reply.u16(method).u16(len16(im.len())).bytes(&im);
                    reply.u16(len16(ic.len())).u16(0).bytes(&ic);
                });
            }
            XIM_CLOSE => {
                let method = body.u16()?;
                if let Some(entry) = self.methods.remove(&method) {
                    outcomes.extend(entry.contexts.keys().map(|c| Outcome::Gone((method, *c))));
                }
                send(outcomes, XIM_CLOSE_REPLY, &|reply| {
                    reply.u16(method).u16(0);
                });
            }
            XIM_ENCODING_NEGOTIATION => {
                let method = body.u16()?;
                let length = usize::from(body.u16()?);
                let mut names = Reader::new(order, body.take(length)?);
                let mut index = None;
                let mut position = 0u16;
                while names.remaining() > 0 {
                    let length = usize::from(names.u8()?);
                    if names.take(length)? == b"COMPOUND_TEXT" && index.is_none() {
                        index = Some(position);
                    }
                    position = position.wrapping_add(1);
                }
                send(outcomes, XIM_ENCODING_NEGOTIATION_REPLY, &|reply| {
                    reply
                        .u16(method)
                        .u16(0)
                        .u16(index.unwrap_or(u16::MAX))
                        .u16(0);
                });
            }
            XIM_QUERY_EXTENSION => {
                let method = body.u16()?;
                send(outcomes, XIM_QUERY_EXTENSION_REPLY, &|reply| {
                    reply.u16(method).u16(0);
                });
            }
            XIM_SET_IM_VALUES => {
                let method = body.u16()?;
                send(outcomes, XIM_SET_IM_VALUES_REPLY, &|reply| {
                    reply.u16(method).u16(0);
                });
            }
            XIM_GET_IM_VALUES => {
                let method = body.u16()?;
                let length = usize::from(body.u16()?);
                let mut ids = Reader::new(order, body.take(length)?);
                let mut values = Writer::new(order);
                while ids.remaining() >= 2 {
                    if ids.u16()? == QUERY_INPUT_STYLE {
                        let mut styles = Writer::new(order);
                        styles.u16(len16(STYLES.len())).u16(0);
                        for style in STYLES {
                            styles.u32(style);
                        }
                        attribute(&mut values, QUERY_INPUT_STYLE, &styles.bytes);
                    }
                }
                send(outcomes, XIM_GET_IM_VALUES_REPLY, &|reply| {
                    reply
                        .u16(method)
                        .u16(len16(values.bytes.len()))
                        .bytes(&values.bytes);
                });
            }
            XIM_CREATE_IC => {
                let method = body.u16()?;
                let length = usize::from(body.u16()?);
                let mut context = Context::default();
                read_attributes(&mut Reader::new(order, body.take(length)?), &mut context)?;
                let Some(entry) = self.methods.get_mut(&method) else {
                    error(outcomes, order, Some(method), None, BAD_PROTOCOL);
                    return Ok(());
                };
                if !STYLES.contains(&context.style) {
                    error(outcomes, order, Some(method), None, BAD_STYLE);
                    return Ok(());
                }
                entry.next_context = entry.next_context.wrapping_add(1).max(1);
                let id = entry.next_context;
                entry.contexts.insert(id, context);
                send(outcomes, XIM_CREATE_IC_REPLY, &|reply| {
                    reply.u16(method).u16(id);
                });
            }
            XIM_DESTROY_IC => {
                let id = (body.u16()?, body.u16()?);
                if let Some(entry) = self.methods.get_mut(&id.0) {
                    if entry.contexts.remove(&id.1).is_some() {
                        outcomes.push(Outcome::Gone(id));
                    }
                }
                send(outcomes, XIM_DESTROY_IC_REPLY, &|reply| {
                    reply.u16(id.0).u16(id.1);
                });
            }
            XIM_SET_IC_VALUES => {
                let id = (body.u16()?, body.u16()?);
                let length = usize::from(body.u16()?);
                body.skip(2)?;
                let attributes = body.take(length)?;
                let Some(context) = self.context_mut(id) else {
                    error(outcomes, order, Some(id.0), Some(id.1), BAD_PROTOCOL);
                    return Ok(());
                };
                let before = context.clone();
                read_attributes(&mut Reader::new(order, attributes), context)?;
                if !STYLES.contains(&context.style) {
                    *context = before;
                    error(outcomes, order, Some(id.0), Some(id.1), BAD_STYLE);
                    return Ok(());
                }
                if (context.window(), context.spot, context.line_space)
                    != (before.window(), before.spot, before.line_space)
                {
                    outcomes.push(Outcome::Moved(id));
                }
                send(outcomes, XIM_SET_IC_VALUES_REPLY, &|reply| {
                    reply.u16(id.0).u16(id.1);
                });
            }
            XIM_GET_IC_VALUES => {
                let id = (body.u16()?, body.u16()?);
                let length = usize::from(body.u16()?);
                let mut ids = Reader::new(order, body.take(length)?);
                let Some(context) = self.context(id) else {
                    error(outcomes, order, Some(id.0), Some(id.1), BAD_PROTOCOL);
                    return Ok(());
                };
                let values = context_values(order, &mut ids, context)?;
                send(outcomes, XIM_GET_IC_VALUES_REPLY, &|reply| {
                    reply
                        .u16(id.0)
                        .u16(id.1)
                        .u16(len16(values.len()))
                        .u16(0)
                        .bytes(&values);
                });
            }
            XIM_SET_IC_FOCUS | XIM_UNSET_IC_FOCUS => {
                let id = (body.u16()?, body.u16()?);
                if self.context(id).is_some() {
                    outcomes.push(if major == XIM_SET_IC_FOCUS {
                        Outcome::Focus(id)
                    } else {
                        Outcome::Unfocus(id)
                    });
                }
            }
            XIM_RESET_IC => {
                let id = (body.u16()?, body.u16()?);
                // What was being composed is the program's to forget; the
                // engine starts its next composition afresh when the field
                // is next enabled.
                if let Some(context) = self.context_mut(id) {
                    context.preedit = None;
                }
                send(outcomes, XIM_RESET_IC_REPLY, &|reply| {
                    reply.u16(id.0).u16(id.1).u16(0).pad(2);
                });
            }
            XIM_FORWARD_EVENT => {
                // Every forwarding mask is empty, so keys are never requested.
                // Any event a client forwards anyway is echoed straight back for the client to
                // process itself.
                let id = (body.u16()?, body.u16()?);
                let flag = body.u16()?;
                let serial = body.u16()?;
                let event = body.take(32)?;
                send(outcomes, XIM_FORWARD_EVENT, &|reply| {
                    reply.u16(id.0).u16(id.1).u16(0).u16(serial).bytes(event);
                });
                if flag & SYNCHRONOUS != 0 {
                    send(outcomes, XIM_SYNC_REPLY, &|reply| {
                        reply.u16(id.0).u16(id.1);
                    });
                }
            }
            XIM_SYNC => {
                let id = (body.u16()?, body.u16()?);
                send(outcomes, XIM_SYNC_REPLY, &|reply| {
                    reply.u16(id.0).u16(id.1);
                });
            }
            XIM_TRIGGER_NOTIFY => {
                let id = (body.u16()?, body.u16()?);
                send(outcomes, XIM_TRIGGER_NOTIFY_REPLY, &|reply| {
                    reply.u16(id.0).u16(id.1);
                });
            }
            // Answers to what this server sent, and errors it is told of:
            // nothing waits on them.
            XIM_SYNC_REPLY
            | XIM_ERROR
            | XIM_PREEDIT_START_REPLY
            | XIM_PREEDIT_CARET_REPLY
            | XIM_STR_CONVERSION_REPLY => {}
            _ => error(outcomes, order, None, None, BAD_PROTOCOL),
        }
        Ok(())
    }

    pub(super) fn commit(&self, id: ContextId, text: &str) -> Option<Vec<u8>> {
        let order = self.order?;
        self.context(id)?;
        let text = compound_text(bounded(text, MAX_TEXT));
        let mut message = Writer::new(order);
        message
            .u16(id.0)
            .u16(id.1)
            .u16(LOOKUP_CHARS)
            .u16(len16(text.len()))
            .bytes(&text);
        Some(message.message(XIM_COMMIT))
    }

    /// Builds preedit messages for the context with cursor as a byte offset (or clears preedit when
    /// None).
    /// Only sent for styles where the client draws composed text itself; otherwise the engine
    /// displays preedit.
    pub(super) fn preedit(
        &mut self,
        id: ContextId,
        preedit: Option<(&str, usize)>,
    ) -> Vec<Vec<u8>> {
        let Some(order) = self.order else {
            return Vec::new();
        };
        let Some(context) = self.context_mut(id).filter(|c| c.draws_preedit()) else {
            return Vec::new();
        };
        let preedit = preedit.filter(|(text, _)| !text.is_empty());
        let mut messages = Vec::new();
        let shown = context.preedit;
        match preedit {
            Some((text, cursor)) => {
                let text = bounded(text, MAX_TEXT);
                let characters = text.chars().count();
                let caret = text
                    .char_indices()
                    .take_while(|(at, _)| *at < cursor.min(text.len()))
                    .count();
                if shown.is_none() {
                    let mut start = Writer::new(order);
                    start.u16(id.0).u16(id.1);
                    messages.push(start.message(XIM_PREEDIT_START));
                }
                let encoded = compound_text(text);
                let mut draw = Writer::new(order);
                draw.u16(id.0)
                    .u16(id.1)
                    .u32(caret as u32)
                    .u32(0)
                    .u32(shown.unwrap_or(0) as u32)
                    .u32(0)
                    .u16(len16(encoded.len()))
                    .bytes(&encoded)
                    .pad(2 + encoded.len())
                    .u16(len16(characters * 4))
                    .u16(0);
                for _ in 0..characters {
                    draw.u32(FEEDBACK_UNDERLINE);
                }
                messages.push(draw.message(XIM_PREEDIT_DRAW));
                context.preedit = Some(characters);
            }
            None => {
                let Some(shown) = shown else {
                    return messages;
                };
                let mut draw = Writer::new(order);
                draw.u16(id.0)
                    .u16(id.1)
                    .u32(0)
                    .u32(0)
                    .u32(shown as u32)
                    .u32(PREEDIT_NO_STRING | PREEDIT_NO_FEEDBACK)
                    .u16(0)
                    .u16(0);
                messages.push(draw.message(XIM_PREEDIT_DRAW));
                let mut done = Writer::new(order);
                done.u16(id.0).u16(id.1);
                messages.push(done.message(XIM_PREEDIT_DONE));
                context.preedit = None;
            }
        }
        messages
    }
}

fn len16(length: usize) -> u16 {
    u16::try_from(length).unwrap_or(u16::MAX)
}

fn error(
    outcomes: &mut Vec<Outcome>,
    order: Order,
    method: Option<u16>,
    context: Option<u16>,
    code: u16,
) {
    let mut message = Writer::new(order);
    let flags = method.map_or(0, |_| ERROR_IM_VALID) | context.map_or(0, |_| ERROR_IC_VALID);
    message
        .u16(method.unwrap_or(0))
        .u16(context.unwrap_or(0))
        .u16(flags)
        .u16(code)
        .u16(0)
        .u16(0);
    outcomes.push(Outcome::Send(message.message(XIM_ERROR)));
}

fn attribute_list(order: Order, attributes: &[(u16, u16, &str)]) -> Vec<u8> {
    let mut list = Writer::new(order);
    for (id, kind, name) in attributes {
        list.u16(*id)
            .u16(*kind)
            .u16(len16(name.len()))
            .bytes(name.as_bytes())
            .pad(2 + name.len());
    }
    list.bytes
}

fn attribute(list: &mut Writer, id: u16, value: &[u8]) {
    list.u16(id)
        .u16(len16(value.len()))
        .bytes(value)
        .pad(value.len());
}

fn read_attributes(list: &mut Reader, context: &mut Context) -> Result<()> {
    while list.remaining() >= 4 {
        let id = list.u16()?;
        let length = usize::from(list.u16()?);
        let value = list.take(length)?;
        list.skip(pad(length).min(list.remaining()))?;
        let mut value = Reader::new(list.order, value);
        match id {
            INPUT_STYLE => context.style = value.u32()?,
            CLIENT_WINDOW => context.client_window = value.u32()?,
            FOCUS_WINDOW => context.focus_window = value.u32()?,
            PREEDIT_ATTRIBUTES => read_attributes(&mut value, context)?,
            SPOT_LOCATION => {
                let x = value.u16()? as i16;
                let y = value.u16()? as i16;
                context.spot = Some((x, y));
            }
            LINE_SPACE => context.line_space = Some(value.u32()?).filter(|space| *space > 0),
            // The status area is never drawn, and colours, fonts and areas
            // belong to drawing this server leaves to the engine.
            _ => {}
        }
    }
    Ok(())
}

/// The values a program asked for, in the order it asked. A nested list's
/// identifier is followed by the identifiers asked of it and a separator.
fn context_values(order: Order, ids: &mut Reader, context: &Context) -> Result<Vec<u8>> {
    let mut values = Writer::new(order);
    while ids.remaining() >= 2 {
        let id = ids.u16()?;
        if id == PREEDIT_ATTRIBUTES || id == STATUS_ATTRIBUTES {
            let mut nested = Writer::new(order);
            while ids.remaining() >= 2 {
                let inner = ids.u16()?;
                if inner == SEPARATOR {
                    break;
                }
                if let Some(value) = context_value(order, inner, context) {
                    attribute(&mut nested, inner, &value);
                }
            }
            attribute(&mut values, id, &nested.bytes);
        } else if let Some(value) = context_value(order, id, context) {
            attribute(&mut values, id, &value);
        }
    }
    Ok(values.bytes)
}

fn context_value(order: Order, id: u16, context: &Context) -> Option<Vec<u8>> {
    let mut value = Writer::new(order);
    match id {
        INPUT_STYLE => value.u32(context.style),
        CLIENT_WINDOW => value.u32(context.client_window),
        FOCUS_WINDOW => value.u32(context.focus_window),
        FILTER_EVENTS => value.u32(KEY_PRESS_MASK | KEY_RELEASE_MASK),
        SPOT_LOCATION => {
            let (x, y) = context.spot.unwrap_or_default();
            value.u16(x as u16).u16(y as u16)
        }
        AREA | AREA_NEEDED => value.u16(0).u16(0).u16(0).u16(0),
        LINE_SPACE => value.u32(context.line_space.unwrap_or(0)),
        FONT_SET => value.u16(0).u16(0),
        9..=13 => value.u32(0),
        _ => return None,
    };
    Some(value.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(major: u8, body: impl FnOnce(&mut Writer)) -> Vec<u8> {
        let mut writer = Writer::new(Order::Little);
        body(&mut writer);
        writer.message(major)
    }

    fn connect() -> Vec<u8> {
        // Byte order, an unused byte, protocol 1.0, no authentication.
        message(XIM_CONNECT, |body| {
            body.bytes(&[0x6c, 0]).u16(1).u16(0).u16(0);
        })
    }

    fn sent(outcomes: &[Outcome]) -> Vec<&[u8]> {
        outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                Outcome::Send(bytes) => Some(bytes.as_slice()),
                _ => None,
            })
            .collect()
    }

    fn le16(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn le32(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    fn open_context(connection: &mut Connection, style: u32) -> ContextId {
        connection.receive(&connect(), false).unwrap();
        let opened = connection
            .receive(
                &message(XIM_OPEN, |body| {
                    body.bytes(&[5]).bytes(b"en_US").pad(6);
                }),
                false,
            )
            .unwrap();
        let method = le16(sent(&opened)[0], 4);
        let mut attributes = Writer::new(Order::Little);
        attribute(&mut attributes, INPUT_STYLE, &style.to_le_bytes());
        attribute(&mut attributes, CLIENT_WINDOW, &0x40_0001u32.to_le_bytes());
        let mut nested = Writer::new(Order::Little);
        attribute(&mut nested, SPOT_LOCATION, &[10, 0, 20, 0]);
        attribute(&mut attributes, PREEDIT_ATTRIBUTES, &nested.bytes);
        let created = connection
            .receive(
                &message(XIM_CREATE_IC, |body| {
                    body.u16(method)
                        .u16(len16(attributes.bytes.len()))
                        .bytes(&attributes.bytes);
                }),
                false,
            )
            .unwrap();
        let reply = sent(&created)[0];
        assert_eq!(reply[0], XIM_CREATE_IC_REPLY, "{created:?}");
        (method, le16(reply, 6))
    }

    #[test]
    fn a_connection_is_answered_in_the_clients_byte_order() {
        let mut connection = Connection::default();
        let outcomes = connection.receive(&connect(), false).unwrap();
        assert_eq!(
            outcomes,
            [Outcome::Send(vec![XIM_CONNECT_REPLY, 0, 1, 0, 1, 0, 0, 0])]
        );
        let mut big = Connection::default();
        let mut request = vec![XIM_CONNECT, 0, 0, 2, 0x42, 0, 0, 1, 0, 0, 0, 0];
        let outcomes = big.receive(&request, false).unwrap();
        assert_eq!(
            outcomes,
            [Outcome::Send(vec![XIM_CONNECT_REPLY, 0, 0, 1, 0, 1, 0, 0])]
        );
        request[0] = XIM_OPEN;
        assert!(Connection::default().receive(&request, false).is_err());
    }

    #[test]
    fn a_message_split_across_pieces_is_answered_once_whole() {
        let mut connection = Connection::default();
        let bytes = connect();
        assert!(connection.receive(&bytes[..3], false).unwrap().is_empty());
        assert_eq!(connection.receive(&bytes[3..], false).unwrap().len(), 1);
        // A fixed-size piece pads its last message with zeroes, which are not
        // a message of their own.
        let mut sync = message(XIM_SYNC, |body| {
            body.u16(1).u16(1);
        });
        sync.resize(20, 0);
        let outcomes = connection.receive(&sync, true).unwrap();
        assert_eq!(sent(&outcomes).len(), 1);
        assert_eq!(sent(&outcomes)[0][0], XIM_SYNC_REPLY);
    }

    #[test]
    fn opening_names_every_attribute_and_the_styles_this_server_accepts() {
        let mut connection = Connection::default();
        connection.receive(&connect(), false).unwrap();
        let opened = connection
            .receive(
                &message(XIM_OPEN, |body| {
                    body.bytes(&[1]).bytes(b"C").pad(2);
                }),
                false,
            )
            .unwrap();
        let reply = sent(&opened)[0];
        assert_eq!(reply[0], XIM_OPEN_REPLY);
        let im_length = usize::from(le16(reply, 6));
        let im = &reply[8..8 + im_length];
        assert_eq!(le16(im, 2), TYPE_STYLES);
        assert_eq!(&im[6..6 + 15], b"queryInputStyle");
        let ic_length = usize::from(le16(reply, 8 + im_length));
        let ic = &reply[12 + im_length..12 + im_length + ic_length];
        let mut names = Vec::new();
        let mut at = 0;
        while at < ic.len() {
            let length = usize::from(le16(ic, at + 4));
            names.push(String::from_utf8(ic[at + 6..at + 6 + length].to_vec()).unwrap());
            at += 6 + length + pad(2 + length);
        }
        assert!(names.iter().any(|name| name == "spotLocation"), "{names:?}");
        assert_eq!(names.len(), IC_ATTRIBUTES.len());

        let method = le16(reply, 4);
        let styles = connection
            .receive(
                &message(XIM_GET_IM_VALUES, |body| {
                    body.u16(method).u16(2).u16(QUERY_INPUT_STYLE).pad(2);
                }),
                false,
            )
            .unwrap();
        let reply = sent(&styles)[0];
        assert_eq!(reply[0], XIM_GET_IM_VALUES_REPLY);
        assert_eq!(le16(reply, 8), QUERY_INPUT_STYLE);
        assert_eq!(usize::from(le16(reply, 12)), STYLES.len());
        assert_eq!(le32(reply, 16), PREEDIT_CALLBACKS | STATUS_NOTHING);
    }

    #[test]
    fn the_encoding_chosen_is_the_one_named_compound_text() {
        let mut connection = Connection::default();
        connection.receive(&connect(), false).unwrap();
        let mut names = Writer::new(Order::Little);
        names.bytes(&[5]).bytes(b"UTF-8");
        names.bytes(&[13]).bytes(b"COMPOUND_TEXT");
        let negotiated = connection
            .receive(
                &message(XIM_ENCODING_NEGOTIATION, |body| {
                    body.u16(1)
                        .u16(len16(names.bytes.len()))
                        .bytes(&names.bytes)
                        .pad(names.bytes.len())
                        .u16(0)
                        .u16(0);
                }),
                false,
            )
            .unwrap();
        let reply = sent(&negotiated)[0];
        assert_eq!(reply[0], XIM_ENCODING_NEGOTIATION_REPLY);
        assert_eq!((le16(reply, 6), le16(reply, 8)), (0, 1));
    }

    #[test]
    fn a_context_reports_its_focus_and_where_its_text_cursor_moved() {
        let mut connection = Connection::default();
        let id = open_context(&mut connection, PREEDIT_POSITION | STATUS_NOTHING);
        let context = connection.context(id).unwrap();
        assert_eq!(context.spot, Some((10, 20)));
        assert_eq!(context.window(), 0x40_0001);

        let focus = message(XIM_SET_IC_FOCUS, |body| {
            body.u16(id.0).u16(id.1);
        });
        assert_eq!(
            connection.receive(&focus, false).unwrap(),
            [Outcome::Focus(id)]
        );

        let mut nested = Writer::new(Order::Little);
        attribute(&mut nested, SPOT_LOCATION, &[30, 0, 40, 0]);
        let mut attributes = Writer::new(Order::Little);
        attribute(&mut attributes, FOCUS_WINDOW, &0x40_0002u32.to_le_bytes());
        attribute(&mut attributes, PREEDIT_ATTRIBUTES, &nested.bytes);
        let moved = connection
            .receive(
                &message(XIM_SET_IC_VALUES, |body| {
                    body.u16(id.0)
                        .u16(id.1)
                        .u16(len16(attributes.bytes.len()))
                        .u16(0)
                        .bytes(&attributes.bytes);
                }),
                false,
            )
            .unwrap();
        assert_eq!(moved[0], Outcome::Moved(id));
        assert_eq!(sent(&moved)[0][0], XIM_SET_IC_VALUES_REPLY);
        let context = connection.context(id).unwrap();
        assert_eq!(
            (context.window(), context.spot),
            (0x40_0002, Some((30, 40)))
        );

        let unfocus = message(XIM_UNSET_IC_FOCUS, |body| {
            body.u16(id.0).u16(id.1);
        });
        assert_eq!(
            connection.receive(&unfocus, false).unwrap(),
            [Outcome::Unfocus(id)]
        );
        let destroyed = connection
            .receive(
                &message(XIM_DESTROY_IC, |body| {
                    body.u16(id.0).u16(id.1);
                }),
                false,
            )
            .unwrap();
        assert_eq!(destroyed[0], Outcome::Gone(id));
        assert!(connection.context(id).is_none());
    }

    #[test]
    fn an_unsupported_style_is_refused_with_an_error() {
        let mut connection = Connection::default();
        connection.receive(&connect(), false).unwrap();
        let opened = connection
            .receive(
                &message(XIM_OPEN, |body| {
                    body.bytes(&[1]).bytes(b"C").pad(2);
                }),
                false,
            )
            .unwrap();
        let method = le16(sent(&opened)[0], 4);
        let mut attributes = Writer::new(Order::Little);
        attribute(&mut attributes, INPUT_STYLE, &0x0101u32.to_le_bytes());
        let refused = connection
            .receive(
                &message(XIM_CREATE_IC, |body| {
                    body.u16(method)
                        .u16(len16(attributes.bytes.len()))
                        .bytes(&attributes.bytes);
                }),
                false,
            )
            .unwrap();
        let reply = sent(&refused)[0];
        assert_eq!(reply[0], XIM_ERROR);
        assert_eq!(le16(reply, 10), BAD_STYLE);
    }

    #[test]
    fn a_context_answers_the_values_asked_of_it_including_nested_ones() {
        let mut connection = Connection::default();
        let id = open_context(&mut connection, PREEDIT_CALLBACKS | STATUS_NOTHING);
        let answered = connection
            .receive(
                &message(XIM_GET_IC_VALUES, |body| {
                    body.u16(id.0)
                        .u16(id.1)
                        .u16(8)
                        .u16(FILTER_EVENTS)
                        .u16(PREEDIT_ATTRIBUTES)
                        .u16(SPOT_LOCATION)
                        .u16(SEPARATOR)
                        .pad(2);
                }),
                false,
            )
            .unwrap();
        let reply = sent(&answered)[0];
        assert_eq!(reply[0], XIM_GET_IC_VALUES_REPLY);
        let values = &reply[12..12 + usize::from(le16(reply, 8))];
        assert_eq!((le16(values, 0), le16(values, 2)), (FILTER_EVENTS, 4));
        assert_eq!(le32(values, 4), KEY_PRESS_MASK | KEY_RELEASE_MASK);
        assert_eq!((le16(values, 8), le16(values, 10)), (PREEDIT_ATTRIBUTES, 8));
        assert_eq!((le16(values, 12), le16(values, 14)), (SPOT_LOCATION, 4));
        assert_eq!((le16(values, 16), le16(values, 18)), (10, 20));
    }

    #[test]
    fn committed_text_is_compound_text_with_a_utf8_segment() {
        assert_eq!(compound_text("hello"), b"hello");
        assert_eq!(
            compound_text("你好"),
            b"\x1b%G\xe4\xbd\xa0\xe5\xa5\xbd\x1b%@"
        );
        assert_eq!(
            compound_text("a\x1b%@b"),
            b"a%@b",
            "an escape cannot end the segment"
        );

        let mut connection = Connection::default();
        let id = open_context(&mut connection, PREEDIT_POSITION | STATUS_NOTHING);
        let commit = connection.commit(id, "你好").unwrap();
        assert_eq!(commit[0], XIM_COMMIT);
        assert_eq!(usize::from(le16(&commit, 2)) * 4 + 4, commit.len());
        assert_eq!((le16(&commit, 4), le16(&commit, 6)), id);
        assert_eq!(le16(&commit, 8), LOOKUP_CHARS);
        let length = usize::from(le16(&commit, 10));
        assert_eq!(&commit[12..12 + length], compound_text("你好").as_slice());
        assert!(connection.commit((id.0, id.1 + 1), "x").is_none());
    }

    #[test]
    fn composed_text_is_drawn_only_by_a_program_that_draws_it() {
        let mut connection = Connection::default();
        let position = open_context(&mut connection, PREEDIT_POSITION | STATUS_NOTHING);
        assert!(connection.preedit(position, Some(("ni", 2))).is_empty());

        let mut connection = Connection::default();
        let id = open_context(&mut connection, PREEDIT_CALLBACKS | STATUS_NOTHING);
        let shown = connection.preedit(id, Some(("ni", 1)));
        assert_eq!(
            shown.iter().map(|m| m[0]).collect::<Vec<_>>(),
            [XIM_PREEDIT_START, XIM_PREEDIT_DRAW]
        );
        let draw = &shown[1];
        assert_eq!(usize::from(le16(draw, 2)) * 4 + 4, draw.len());
        // Caret one character in, nothing replaced, string and feedback.
        assert_eq!((le32(draw, 8), le32(draw, 12), le32(draw, 16)), (1, 0, 0));
        assert_eq!(le32(draw, 20), 0);
        assert_eq!(le16(draw, 24), 2);
        assert_eq!(&draw[26..28], b"ni");
        assert_eq!(le16(draw, 28), 8);
        assert_eq!(le32(draw, 32), FEEDBACK_UNDERLINE);

        let replaced = connection.preedit(id, Some(("你", 3)));
        assert_eq!(replaced.len(), 1, "a composition already shown is redrawn");
        assert_eq!((le32(&replaced[0], 8), le32(&replaced[0], 16)), (1, 2));

        let cleared = connection.preedit(id, None);
        assert_eq!(
            cleared.iter().map(|m| m[0]).collect::<Vec<_>>(),
            [XIM_PREEDIT_DRAW, XIM_PREEDIT_DONE]
        );
        assert_eq!(le32(&cleared[0], 16), 1);
        assert_eq!(
            le32(&cleared[0], 20),
            PREEDIT_NO_STRING | PREEDIT_NO_FEEDBACK
        );
        assert!(connection.preedit(id, None).is_empty());
    }

    #[test]
    fn disconnecting_ends_every_context_the_connection_held() {
        let mut connection = Connection::default();
        let id = open_context(&mut connection, PREEDIT_NOTHING | STATUS_NOTHING);
        let outcomes = connection
            .receive(&message(XIM_DISCONNECT, |_| {}), false)
            .unwrap();
        assert_eq!(outcomes[0], Outcome::Gone(id));
        assert_eq!(sent(&outcomes)[0][0], XIM_DISCONNECT_REPLY);
        assert!(connection.contexts().is_empty());
    }

    #[test]
    fn an_oversized_or_unterminated_message_ends_the_connection() {
        let mut connection = Connection::default();
        connection.receive(&connect(), false).unwrap();
        assert!(connection.receive(&vec![1; MAX_INBOX + 1], false).is_err());
        let mut truncated = Connection::default();
        truncated.receive(&connect(), false).unwrap();
        // An attribute list claiming more bytes than its message holds.
        let bad = message(XIM_CREATE_IC, |body| {
            body.u16(1).u16(40);
        });
        assert!(truncated.receive(&bad, false).is_err());
    }
}
