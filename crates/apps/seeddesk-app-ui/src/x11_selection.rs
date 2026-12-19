//! ICCCM selections, including bounded incremental transfers in both directions.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    error::Error,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    clipboard::{
        ContentAdmission, ContentBytes, PasteFailure, Payload, ReadScratch, Received, Selection,
        SharedPayload, Want,
    },
    x11::{
        x11rb::{
            connection::{Connection, RequestConnection},
            protocol::xfixes::ConnectionExt as _,
            protocol::{xfixes, xproto::*, Event},
            wrapper::ConnectionExt as _,
        },
        Atoms, XCBConnection,
    },
};

const DEADLINE: Duration = Duration::from_secs(10);
const OUTGOING_IDLE: Duration = Duration::from_secs(10);
const MAX_TRANSFERS: usize = 8;
const MAX_TARGETS: u32 = 64;
const PER_TURN: u32 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    owner: u32,
    revision: u64,
    time: u32,
}

/// The shell dispatches X11 events here; fields and apps use Clipboard's
/// ordinary copy/paste methods. No selection waits for another application.
#[derive(Clone)]
pub struct Selections(Rc<RefCell<Client>>);

/// The negotiated XDND source and its actual selection owner, captured before
/// a later drop. The two windows may differ; neither is replaced at read time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragSource {
    source: u32,
    owner: u32,
}

impl DragSource {
    fn capture(source: u32, owner: u32) -> Option<Self> {
        (source != 0 && owner != 0).then_some(Self { source, owner })
    }

    /// The window named by the drag's negotiation, for status and completion.
    pub fn window(self) -> u32 {
        self.source
    }

    fn admit(self, owner: u32, time: u32) -> Result<u32, PasteFailure> {
        if owner != self.owner || time == 0 {
            return Err(PasteFailure::Unreadable);
        }
        Ok(self.owner)
    }
}

/// One read of one selection owner. A drop or paste names the owner that held
/// the selection when it began and the time it was asked at; every conversion
/// uses that time, and a later owner's bytes are never taken for it.
struct Incoming {
    window: u32,
    selection: u32,
    owner: u32,
    time: u32,
    want: Want,
    content_admission: ContentAdmission,
    phase: Phase,
    identity: Option<Identity>,
    started: Instant,
    result: Option<Result<Received, PasteFailure>>,
    optional_absent: bool,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if let Some(Ok(received)) = &mut self.result {
            crate::clipboard::wipe_received(received);
        }
    }
}

enum Phase {
    Targets,
    Data {
        format: &'static str,
        target: u32,
        latin1: bool,
    },
    Incremental {
        format: &'static str,
        target: u32,
        latin1: bool,
        bytes: Arriving,
    },
    Reading {
        format: &'static str,
        target: u32,
        latin1: bool,
        bytes: Arriving,
        incremental: bool,
        offset: u32,
    },
    Finished,
}

/// What one read of a selection's data has brought so far: ordinary bytes,
/// or the pieces the person's own content is kept in ([`Want::content`]),
/// which taking in more never moves.
enum Arriving {
    Bytes(ReadScratch<Vec<u8>>),
    Content(ContentBytes),
}

impl Arriving {
    fn for_want(want: Want, admission: &ContentAdmission) -> Result<Self, PasteFailure> {
        if want.is_content() {
            Ok(Self::Content(ContentBytes::transport(admission)?))
        } else {
            Ok(Self::Bytes(ReadScratch(Vec::new())))
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Content(content) => content.len(),
        }
    }

    /// Keep one property's bytes after cleanup admission. Content refuses
    /// allocation failure; ordinary bytes also refuse what goes past `limit`.
    fn append(
        &mut self,
        chunk: &[u8],
        limit: Option<usize>,
        latin1: bool,
    ) -> Result<(), PasteFailure> {
        match self {
            Self::Bytes(bytes) => crate::clipboard::append(bytes, chunk, limit),
            Self::Content(content) if latin1 => append_latin1(content, chunk),
            Self::Content(content) => content.try_append(chunk).map_err(|_| PasteFailure::TooLong),
        }
    }

    fn received(
        self,
        format: &'static str,
        latin1: bool,
        limit: Option<usize>,
        identity: Option<Identity>,
    ) -> Result<Received, PasteFailure> {
        match self {
            Self::Bytes(bytes) => received(format, latin1, bytes.into_bytes(), limit, identity),
            Self::Content(content) => Ok(Received {
                format,
                bytes: Vec::new(),
                selection: identity.map(Selection::X11),
                companions: Vec::new(),
                content: Some(content),
            }),
        }
    }
}

struct Outgoing {
    window: u32,
    property: u32,
    target: u32,
    bytes: Payload,
    position: usize,
    last_progress: Instant,
}

impl Outgoing {
    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_progress) >= OUTGOING_IDLE
    }

    fn deadline(&self) -> Instant {
        self.last_progress + OUTGOING_IDLE
    }
}

/// One matching acknowledgement writes one chunk, including the empty final
/// property. A failed write drops the transfer. The result says whether this
/// requestor still needs its property subscription; unrelated events do nothing.
fn advance_outgoing(
    transfers: &mut Vec<Outgoing>,
    window: u32,
    property: u32,
    chunk: usize,
    now: Instant,
    write: impl FnOnce(&Outgoing, &[u8]) -> bool,
) -> Option<bool> {
    let index = transfers
        .iter()
        .position(|outgoing| outgoing.window == window && outgoing.property == property)?;
    let mut outgoing = transfers.remove(index);
    let end = outgoing
        .position
        .saturating_add(chunk)
        .min(outgoing.bytes.len());
    if write(&outgoing, &outgoing.bytes[outgoing.position..end]) && end > outgoing.position {
        outgoing.position = end;
        outgoing.last_progress = now;
        transfers.push(outgoing);
    }
    Some(transfers.iter().any(|outgoing| outgoing.window == window))
}

struct DragSelection {
    owner: u32,
    payloads: Vec<(u32, Payload)>,
    timestamp: u32,
}

fn prepare_drag_payloads<'a, E>(
    payloads: impl Iterator<Item = (&'a str, Payload)>,
    mut atom: impl FnMut(&str) -> Result<u32, E>,
) -> Result<Vec<(u32, Payload)>, E> {
    payloads
        .map(|(format, bytes)| Ok((atom(format)?, bytes)))
        .collect()
}

impl DragSelection {
    /// X timestamps wrap. CurrentTime is valid for foreign selection clients;
    /// our drop reader always uses the negotiated event's explicit timestamp.
    fn accepts(&self, owner: u32, time: u32) -> bool {
        owner == self.owner && (time == 0 || (time.wrapping_sub(self.timestamp) as i32) >= 0)
    }
}

struct Client {
    connection: Arc<XCBConnection>,
    atoms: Atoms,
    window: u32,
    root: u32,
    timestamp: u32,
    revision: u64,
    payloads: Vec<(u32, Payload)>,
    incoming: BTreeMap<u64, Incoming>,
    outgoing: Vec<Outgoing>,
    next: u64,
    chunk: usize,
    fixes: bool,
    drag: Option<DragSelection>,
}

impl Selections {
    pub fn drag_source(&self, source: u32) -> Result<Option<DragSource>, PasteFailure> {
        let client = self.0.borrow();
        let owner = client
            .connection
            .get_selection_owner(client.atoms.XdndSelection)
            .map_err(|_| PasteFailure::Unreadable)?
            .reply()
            .map_err(|_| PasteFailure::Unreadable)?
            .owner;
        Ok(DragSource::capture(source, owner))
    }

    pub fn new(
        connection: Arc<XCBConnection>,
        screen: usize,
        atoms: Atoms,
    ) -> Result<Self, Box<dyn Error>> {
        let window = connection.generate_id()?;
        connection
            .create_window(
                0,
                window,
                connection.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        let fixes = connection
            .extension_information(xfixes::X11_EXTENSION_NAME)?
            .is_some();
        if fixes {
            connection.xfixes_query_version(5, 0)?.reply()?;
            connection
                .xfixes_select_selection_input(
                    window,
                    atoms.CLIPBOARD,
                    xfixes::SelectionEventMask::SET_SELECTION_OWNER
                        | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
                        | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE,
                )?
                .check()?;
        }
        let chunk = connection
            .maximum_request_bytes()
            .saturating_sub(64)
            .min(256 * 1024);
        connection.flush()?;
        Ok(Self(Rc::new(RefCell::new(Client {
            root: connection.setup().roots[screen].root,
            connection,
            atoms,
            window,
            timestamp: 0,
            revision: 0,
            payloads: Vec::new(),
            incoming: BTreeMap::new(),
            outgoing: Vec::new(),
            next: 0,
            chunk,
            fixes,
            drag: None,
        }))))
    }

    pub(crate) fn offer(&self, payloads: Vec<(&'static str, Payload)>, time: u32) -> bool {
        self.0.borrow_mut().offer(payloads, time).is_ok()
    }

    pub fn own_drag(&self, owner: u32, payloads: &[(String, Arc<[u8]>)], time: u32) -> bool {
        self.own_drag_payloads(
            owner,
            payloads
                .iter()
                .map(|(format, bytes)| (format.as_str(), bytes.clone().into())),
            time,
        )
    }

    /// Keep already prepared drag storage through selection ownership and
    /// each incremental writer, without copying its byte allocations.
    pub fn own_shared_drag(
        &self,
        owner: u32,
        payloads: &[(String, SharedPayload)],
        time: u32,
    ) -> bool {
        self.own_drag_payloads(
            owner,
            payloads
                .iter()
                .map(|(format, bytes)| (format.as_str(), bytes.0.clone())),
            time,
        )
    }

    fn own_drag_payloads<'a>(
        &self,
        owner: u32,
        payloads: impl Iterator<Item = (&'a str, Payload)>,
        time: u32,
    ) -> bool {
        let mut client = self.0.borrow_mut();
        let result = (|| {
            let payloads = prepare_drag_payloads(payloads, |format| client.atom(format))?;
            client
                .connection
                .set_selection_owner(owner, client.atoms.XdndSelection, time)?
                .check()?;
            if client
                .connection
                .get_selection_owner(client.atoms.XdndSelection)?
                .reply()?
                .owner
                != owner
            {
                return Err("X11 refused the drag selection".into());
            }
            client.drag = Some(DragSelection {
                owner,
                payloads,
                timestamp: time,
            });
            client.connection.flush()?;
            Ok::<_, Box<dyn Error>>(())
        })();
        result.is_ok()
    }

    pub fn end_drag(&self, time: u32) {
        let mut client = self.0.borrow_mut();
        if let Some(DragSelection { owner, .. }) = client.drag.take() {
            if client
                .connection
                .get_selection_owner(client.atoms.XdndSelection)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|current| current.owner == owner)
            {
                let _ =
                    client
                        .connection
                        .set_selection_owner(0u32, client.atoms.XdndSelection, time);
            }
            let _ = client.connection.flush();
        }
    }

    pub(crate) fn request(&self, want: Want, time: u32) -> Result<Option<u64>, PasteFailure> {
        let selection = self.0.borrow().atoms.CLIPBOARD;
        self.request_selection(selection, want, time, true)
    }

    pub(crate) fn request_selection(
        &self,
        selection: u32,
        want: Want,
        time: u32,
        clipboard: bool,
    ) -> Result<Option<u64>, PasteFailure> {
        self.0
            .borrow_mut()
            .request(selection, want, time, clipboard, None)
            .map_err(|_| PasteFailure::Unreadable)
    }

    pub(crate) fn request_drag(
        &self,
        source: DragSource,
        want: Want,
        time: u32,
    ) -> Result<Option<u64>, PasteFailure> {
        let mut client = self.0.borrow_mut();
        let selection = client.atoms.XdndSelection;
        client
            .request(selection, want, time, false, Some(source))
            .map_err(|_| PasteFailure::Unreadable)
    }

    pub(crate) fn take(&self, id: u64) -> Option<Result<Received, PasteFailure>> {
        let mut client = self.0.borrow_mut();
        let result = client.incoming.get_mut(&id)?.result.take()?;
        client.cancel(id);
        Some(result)
    }

    /// Missing optional formats differ from an advertised form whose data
    /// failed. Only a valid TARGETS list lacking the format means absence.
    pub(crate) fn take_optional(&self, id: u64) -> Option<Result<Option<Received>, PasteFailure>> {
        let mut client = self.0.borrow_mut();
        let incoming = client.incoming.get_mut(&id)?;
        let result = incoming.result.take()?;
        let absent = incoming.optional_absent;
        client.cancel(id);
        Some(if absent { Ok(None) } else { result.map(Some) })
    }

    pub(crate) fn compound_identity(&self, id: u64) -> Option<Identity> {
        let client = self.0.borrow();
        let identity = client.incoming.get(&id)?.identity.as_ref()?;
        // XFixes supplies same-owner replacement identity. Without it a
        // foreign owner cannot provide an exact compound clipboard receipt.
        (client.fixes || identity.owner == client.window).then(|| identity.clone())
    }

    pub(crate) fn compound_identity_is_current(
        &self,
        identity: &Identity,
        final_check: bool,
    ) -> bool {
        let client = self.0.borrow();
        client.revision == identity.revision
            && (client.fixes || identity.owner == client.window)
            && (!final_check
                || client
                    .connection
                    .get_selection_owner(client.atoms.CLIPBOARD)
                    .ok()
                    .and_then(|reply| reply.reply().ok())
                    .is_some_and(|owner| owner.owner == identity.owner))
    }

    pub(crate) fn cancel(&self, id: u64) {
        self.0.borrow_mut().cancel(id);
    }

    pub(crate) fn clear(&self, identity: &Identity, _time: u32) {
        let mut client = self.0.borrow_mut();
        // Only XFixes can distinguish a fresh copy from the same external
        // owner. Without it, leave external selections alone rather than
        // erasing something newer than the cut that just finished.
        if (client.fixes || identity.owner == client.window)
            && client.revision == identity.revision
            && (identity.time != 0 || identity.owner == client.window)
            && client
                .connection
                .get_selection_owner(client.atoms.CLIPBOARD)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|owner| owner.owner == identity.owner)
        {
            let _ =
                client
                    .connection
                    .set_selection_owner(0u32, client.atoms.CLIPBOARD, identity.time);
            client.payloads.clear();
            client.revision = client.revision.wrapping_add(1);
            let _ = client.connection.flush();
        }
    }

    /// Move deadlines on the shell's clock, including abandoned peer reads.
    pub fn poll(&self, now: Instant) {
        let mut client = self.0.borrow_mut();
        for incoming in client.incoming.values_mut() {
            incoming.expire(now);
        }
        let expired = client
            .outgoing
            .iter()
            .filter(|transfer| transfer.expired(now))
            .map(|transfer| transfer.window)
            .collect::<Vec<_>>();
        client.outgoing.retain(|transfer| !transfer.expired(now));
        for window in expired {
            client.unsubscribe(window);
        }
        let continuing = client
            .incoming
            .iter()
            .filter_map(|(id, incoming)| {
                (incoming.result.is_none() && matches!(incoming.phase, Phase::Reading { .. }))
                    .then_some(*id)
            })
            .collect::<Vec<_>>();
        for id in continuing {
            let mut incoming = client.incoming.remove(&id).expect("selection read");
            if let Err(failure) = client.read(&mut incoming) {
                incoming.result = Some(Err(failure));
            }
            client.incoming.insert(id, incoming);
        }
    }

    /// The next protocol deadline, or an immediate continuation of a large property.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        let client = self.0.borrow();
        if client.incoming.values().any(|incoming| {
            matches!(incoming.phase, Phase::Reading { .. }) && incoming.result.is_none()
        }) {
            return Some(Duration::ZERO);
        }
        client
            .incoming
            .values()
            .filter(|incoming| incoming.result.is_none())
            .map(|incoming| incoming.started + DEADLINE)
            .chain(client.outgoing.iter().map(|outgoing| outgoing.deadline()))
            .map(|deadline| deadline.saturating_duration_since(now))
            .min()
    }

    /// Whether this event belongs to a selection this connection owns.
    pub fn event(&self, event: &Event) -> Result<bool, Box<dyn Error>> {
        self.event_at(event, seeddesk_ui::clock::behaviour())
    }

    pub fn event_at(&self, event: &Event, now: Instant) -> Result<bool, Box<dyn Error>> {
        self.0.borrow_mut().event_at(event, now)
    }
}

impl Client {
    fn atom(&self, name: &str) -> Result<u32, Box<dyn Error>> {
        Ok(self
            .connection
            .intern_atom(false, name.as_bytes())?
            .reply()?
            .atom)
    }

    fn offer(
        &mut self,
        payloads: Vec<(&'static str, Payload)>,
        time: u32,
    ) -> Result<(), Box<dyn Error>> {
        let payloads = payloads
            .into_iter()
            .map(|(format, bytes)| Ok((self.atom(format)?, bytes)))
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        self.connection
            .set_selection_owner(self.window, self.atoms.CLIPBOARD, time)?
            .check()?;
        if self
            .connection
            .get_selection_owner(self.atoms.CLIPBOARD)?
            .reply()?
            .owner
            != self.window
        {
            return Err("X11 refused clipboard ownership".into());
        }
        self.payloads = payloads;
        self.timestamp = time;
        self.revision = self.revision.wrapping_add(1);
        self.connection.flush()?;
        Ok(())
    }

    fn request(
        &mut self,
        selection: u32,
        want: Want,
        time: u32,
        clipboard: bool,
        source: Option<DragSource>,
    ) -> Result<Option<u64>, Box<dyn Error>> {
        if self.incoming.len() >= MAX_TRANSFERS {
            return Err("too many X11 selection reads".into());
        }
        let owner = self
            .connection
            .get_selection_owner(selection)?
            .reply()?
            .owner;
        // A delayed Drop may arrive after another drag claimed the selection.
        // Admit only the owner captured during this source's negotiation,
        // before allocating a request window or converting TARGETS.
        let owner = match source {
            Some(source) => source
                .admit(owner, time)
                .map_err(|_| "the negotiated X11 drag selection changed")?,
            None => owner,
        };
        if owner == 0 {
            return Ok(None);
        }
        let window = self.connection.generate_id()?;
        let root = self.root;
        self.connection
            .create_window(
                0,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        self.next = self.next.wrapping_add(1);
        let id = self.next;
        self.incoming.insert(
            id,
            Incoming {
                window,
                selection,
                owner,
                time,
                want,
                content_admission: ContentAdmission::default(),
                phase: Phase::Targets,
                identity: clipboard.then_some(Identity {
                    owner,
                    revision: self.revision,
                    time,
                }),
                started: Instant::now(),
                result: None,
                optional_absent: false,
            },
        );
        if let Err(error) = self
            .connection
            .convert_selection(
                window,
                selection,
                self.atoms.TARGETS,
                self.atoms._SEEDDESK_SELECTION,
                time,
            )
            .and_then(|_| self.connection.flush())
        {
            self.cancel(id);
            return Err(error.into());
        }
        Ok(Some(id))
    }

    fn cancel(&mut self, id: u64) {
        if let Some(incoming) = self.incoming.remove(&id) {
            let _ = self
                .connection
                .destroy_window(incoming.window)
                .ok()
                .and_then(|cookie| cookie.check().ok());
            let _ = self.connection.flush();
        }
    }

    fn event_at(&mut self, event: &Event, now: Instant) -> Result<bool, Box<dyn Error>> {
        match event {
            Event::XfixesSelectionNotify(event) if event.selection == self.atoms.CLIPBOARD => {
                self.revision = self.revision.wrapping_add(1);
                // Notifications can be queued before a newer local copy.
                // Selection requests only reach an owner, so retained bytes
                // cannot accidentally serve an old external selection.
                Ok(true)
            }
            Event::SelectionClear(event) if event.owner == self.window => {
                if self
                    .connection
                    .get_selection_owner(self.atoms.CLIPBOARD)?
                    .reply()?
                    .owner
                    != self.window
                {
                    self.payloads.clear();
                }
                self.revision = self.revision.wrapping_add(1);
                Ok(true)
            }
            Event::SelectionRequest(event)
                if (event.owner == self.window && event.selection == self.atoms.CLIPBOARD)
                    || (event.selection == self.atoms.XdndSelection
                        && self
                            .drag
                            .as_ref()
                            .is_some_and(|drag| drag.owner == event.owner)) =>
            {
                self.serve(event, now);
                Ok(true)
            }
            Event::SelectionNotify(event) => {
                let Some(id) = self.incoming.iter().find_map(|(id, incoming)| {
                    (incoming.window == event.requestor
                        && incoming.selection == event.selection
                        && incoming.result.is_none())
                    .then_some(*id)
                }) else {
                    return Ok(false);
                };
                let mut incoming = self.incoming.remove(&id).expect("selection request");
                if !incoming.notified(event, &self.atoms) {
                    self.incoming.insert(id, incoming);
                    return Ok(true);
                }
                if event.property == 0 {
                    incoming.result = Some(Err(PasteFailure::Unsuitable));
                    incoming.phase = Phase::Finished;
                } else if event.property == self.atoms._SEEDDESK_SELECTION {
                    if let Err(failure) = self.read(&mut incoming) {
                        incoming.result = Some(Err(failure));
                    }
                }
                self.incoming.insert(id, incoming);
                Ok(true)
            }
            Event::PropertyNotify(event) if event.state == Property::NEW_VALUE => {
                let Some(id) = self.incoming.iter().find_map(|(id, incoming)| {
                    (incoming.window == event.window
                        && event.atom == self.atoms._SEEDDESK_SELECTION
                        && matches!(incoming.phase, Phase::Incremental { .. })
                        && incoming.result.is_none())
                    .then_some(*id)
                }) else {
                    return Ok(false);
                };
                let mut incoming = self.incoming.remove(&id).expect("incremental selection");
                if let Err(failure) = self.read(&mut incoming) {
                    incoming.result = Some(Err(failure));
                }
                self.incoming.insert(id, incoming);
                Ok(true)
            }
            Event::PropertyNotify(event) if event.state == Property::DELETE => {
                let connection = &self.connection;
                let Some(subscribed) = advance_outgoing(
                    &mut self.outgoing,
                    event.window,
                    event.atom,
                    self.chunk,
                    now,
                    |outgoing, bytes| {
                        // A disappearing requestor is an ordinary cancelled transfer.
                        connection
                            .change_property8(
                                PropMode::REPLACE,
                                outgoing.window,
                                outgoing.property,
                                outgoing.target,
                                bytes,
                            )
                            .ok()
                            .and_then(|cookie| cookie.check().ok())
                            .is_some()
                    },
                ) else {
                    return Ok(false);
                };
                if !subscribed {
                    self.unsubscribe(event.window);
                }
                self.connection.flush()?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn read(&self, incoming: &mut Incoming) -> Result<(), PasteFailure> {
        let offset = match incoming.phase {
            Phase::Reading { offset, .. } => offset,
            _ => 0,
        };
        let targets = matches!(incoming.phase, Phase::Targets);
        let length = if targets { MAX_TARGETS } else { PER_TURN / 4 };
        let property = self
            .connection
            .get_property(
                false,
                incoming.window,
                self.atoms._SEEDDESK_SELECTION,
                AtomEnum::ANY,
                offset,
                length,
            )
            .map_err(|_| PasteFailure::Unreadable)?
            .reply()
            .map_err(|_| PasteFailure::Unreadable)?;
        let action = incoming.advance(
            property,
            seeddesk_ui::clock::behaviour(),
            &self.atoms,
            |format| self.atom(format).map_err(|_| PasteFailure::Unreadable),
        )?;
        if matches!(action, ReadAction::Convert(_)) || matches!(incoming.result, Some(Ok(_))) {
            let owner = self
                .connection
                .get_selection_owner(incoming.selection)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map(|reply| reply.owner);
            incoming.still_owned_by(owner)?;
        }
        match action {
            ReadAction::Convert(target) => {
                self.connection
                    .delete_property(incoming.window, self.atoms._SEEDDESK_SELECTION)
                    .map_err(|_| PasteFailure::Unreadable)?;
                self.connection
                    .convert_selection(
                        incoming.window,
                        incoming.selection,
                        target,
                        self.atoms._SEEDDESK_SELECTION,
                        incoming.time,
                    )
                    .map_err(|_| PasteFailure::Unreadable)?;
            }
            ReadAction::Delete => {
                self.connection
                    .delete_property(incoming.window, self.atoms._SEEDDESK_SELECTION)
                    .map_err(|_| PasteFailure::Unreadable)?;
            }
            ReadAction::None => {}
        }
        self.connection
            .flush()
            .map_err(|_| PasteFailure::Unreadable)?;
        Ok(())
    }

    fn unsubscribe(&self, window: u32) {
        if !self
            .outgoing
            .iter()
            .any(|outgoing| outgoing.window == window)
        {
            // Selection requestors are separate unmapped windows. Preserve our
            // own event masks when copying to a window on this connection.
            if window == self.window
                || self
                    .incoming
                    .values()
                    .any(|incoming| incoming.window == window)
            {
                return;
            }
            let _ = self
                .connection
                .change_window_attributes(
                    window,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                )
                .ok()
                .and_then(|cookie| cookie.check().ok());
        }
    }

    fn serve(&mut self, event: &SelectionRequestEvent, now: Instant) {
        let property = if event.property == 0 {
            event.target
        } else {
            event.property
        };
        // Apply the drag generation's time fence to TARGETS, MULTIPLE and
        // payloads alike, including queued requests from a previous drag on
        // the same source window. Ordinary clipboard requests keep their path.
        let current = event.selection != self.atoms.XdndSelection
            || self
                .drag
                .as_ref()
                .is_some_and(|drag| drag.accepts(event.owner, event.time));
        let served = if !current {
            false
        } else if event.target == self.atoms.MULTIPLE {
            self.multiple(event.requestor, property, event.selection, now)
        } else {
            self.serve_target(
                event.requestor,
                event.target,
                property,
                event.selection,
                now,
            )
        };
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: event.time,
            requestor: event.requestor,
            selection: event.selection,
            target: event.target,
            property: if served { property } else { 0 },
        };
        let _ = self
            .connection
            .send_event(false, event.requestor, EventMask::NO_EVENT, reply)
            .ok()
            .and_then(|cookie| cookie.check().ok());
        let _ = self.connection.flush();
    }

    fn multiple(&mut self, window: u32, property: u32, selection: u32, now: Instant) -> bool {
        let Some(value) = self
            .connection
            .get_property(
                false,
                window,
                property,
                self.atoms.ATOM_PAIR,
                0,
                MAX_TARGETS * 2,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            return false;
        };
        if value.bytes_after != 0 || value.type_ != self.atoms.ATOM_PAIR || value.format != 32 {
            return false;
        }
        let mut pairs = value
            .value32()
            .map(|values| values.collect::<Vec<_>>())
            .unwrap_or_default();
        if pairs.len() % 2 != 0 {
            return false;
        }
        for pair in pairs.as_chunks_mut::<2>().0 {
            if pair[0] == self.atoms.MULTIPLE
                || pair[1] == 0
                || pair[1] == property
                || !self.serve_target(window, pair[0], pair[1], selection, now)
            {
                pair[1] = 0;
            }
        }
        self.connection
            .change_property32(
                PropMode::REPLACE,
                window,
                property,
                self.atoms.ATOM_PAIR,
                &pairs,
            )
            .ok()
            .and_then(|cookie| cookie.check().ok())
            .is_some()
    }

    fn serve_target(
        &mut self,
        window: u32,
        target: u32,
        property: u32,
        selection: u32,
        now: Instant,
    ) -> bool {
        let (payloads, timestamp) = if selection == self.atoms.XdndSelection {
            let Some(drag) = &self.drag else {
                return false;
            };
            (&drag.payloads, drag.timestamp)
        } else {
            (&self.payloads, self.timestamp)
        };
        if target == self.atoms.TARGETS {
            let targets = [
                self.atoms.TARGETS,
                self.atoms.TIMESTAMP,
                self.atoms.MULTIPLE,
            ]
            .into_iter()
            .chain(payloads.iter().map(|(atom, _)| *atom))
            .collect::<Vec<_>>();
            return self
                .connection
                .change_property32(
                    PropMode::REPLACE,
                    window,
                    property,
                    AtomEnum::ATOM,
                    &targets,
                )
                .ok()
                .and_then(|cookie| cookie.check().ok())
                .is_some();
        }
        if target == self.atoms.TIMESTAMP {
            return self
                .connection
                .change_property32(
                    PropMode::REPLACE,
                    window,
                    property,
                    AtomEnum::INTEGER,
                    &[timestamp],
                )
                .ok()
                .and_then(|cookie| cookie.check().ok())
                .is_some();
        }
        let Some((_, bytes)) = payloads.iter().find(|(atom, _)| *atom == target) else {
            return false;
        };
        if bytes.len() <= self.chunk {
            return self
                .connection
                .change_property8(PropMode::REPLACE, window, property, target, bytes)
                .ok()
                .and_then(|cookie| cookie.check().ok())
                .is_some();
        }
        if self.outgoing.len() >= MAX_TRANSFERS
            || self
                .outgoing
                .iter()
                .any(|out| out.window == window && out.property == property)
        {
            return false;
        }
        let bytes = bytes.clone();
        if self
            .connection
            .change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .ok()
            .and_then(|cookie| cookie.check().ok())
            .is_none()
        {
            return false;
        }
        if self
            .connection
            .change_property32(
                PropMode::REPLACE,
                window,
                property,
                self.atoms.INCR,
                &[bytes.len() as u32],
            )
            .ok()
            .and_then(|cookie| cookie.check().ok())
            .is_none()
        {
            return false;
        }
        self.outgoing.push(Outgoing {
            window,
            property,
            target,
            bytes,
            position: 0,
            last_progress: now,
        });
        true
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for incoming in self.incoming.values() {
            let _ = self
                .connection
                .destroy_window(incoming.window)
                .ok()
                .and_then(|cookie| cookie.check().ok());
        }
        let _ = self.connection.destroy_window(self.window);
        let _ = self.connection.flush();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ReadAction {
    None,
    Delete,
    Convert(u32),
}

impl Incoming {
    /// Go on only while the owner this read began with still holds the
    /// selection. Otherwise discard anything read and end the read as failed.
    fn still_owned_by(&mut self, owner: Option<u32>) -> Result<(), PasteFailure> {
        if owner == Some(self.owner) {
            return Ok(());
        }
        if let Some(Ok(mut received)) = self.result.take() {
            crate::clipboard::wipe_received(&mut received);
        }
        self.phase = Phase::Finished;
        Err(PasteFailure::Unreadable)
    }

    fn expire(&mut self, now: Instant) {
        if self.result.is_none() && now.saturating_duration_since(self.started) >= DEADLINE {
            self.result = Some(Err(PasteFailure::Unreadable));
            self.phase = Phase::Finished;
        }
    }

    fn notified(&self, event: &SelectionNotifyEvent, atoms: &Atoms) -> bool {
        let target = match self.phase {
            Phase::Targets => atoms.TARGETS,
            Phase::Data { target, .. } => target,
            _ => return false,
        };
        event.requestor == self.window
            && event.selection == self.selection
            && event.time == self.time
            && event.target == target
            && (event.property == 0 || event.property == atoms._SEEDDESK_SELECTION)
    }

    fn advance(
        &mut self,
        mut property: GetPropertyReply,
        now: Instant,
        atoms: &Atoms,
        atom: impl Fn(&str) -> Result<u32, PasteFailure>,
    ) -> Result<ReadAction, PasteFailure> {
        let offset = match self.phase {
            Phase::Reading { offset, .. } => offset,
            _ => 0,
        };
        let targets = matches!(self.phase, Phase::Targets);
        let phase = std::mem::replace(&mut self.phase, Phase::Finished);
        if targets {
            if property.bytes_after != 0
                || property.type_ != u32::from(AtomEnum::ATOM)
                || property.format != 32
            {
                return Err(PasteFailure::Unsuitable);
            }
            let atoms = property
                .value32()
                .ok_or(PasteFailure::Unsuitable)?
                .take(MAX_TARGETS as usize)
                .collect::<Vec<_>>();
            // Standard text pastes prefer all natural text, including X11's
            // legacy STRING, before requesting a reading of a copied picture.
            // A custom request keeps its declared preference order.
            let standard_text =
                self.want.formats == &seeddesk_ui::clipboard::TEXT_PASTE_MIME_TYPES[..];
            let formats = if standard_text {
                &crate::clipboard::TYPES[..]
            } else {
                self.want.formats
            };
            let mut chosen = None;
            for format in formats {
                let atom = atom(format).map_err(|_| PasteFailure::Unreadable)?;
                if atoms.contains(&atom) {
                    chosen = Some((*format, atom, false));
                    break;
                }
            }
            if chosen.is_none()
                && self
                    .want
                    .formats
                    .iter()
                    .any(|format| crate::clipboard::TYPES.contains(format))
                && atoms.contains(&AtomEnum::STRING.into())
            {
                chosen = Some(("text/plain;charset=utf-8", AtomEnum::STRING.into(), true));
            }
            if chosen.is_none() && standard_text {
                let format = seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE;
                let atom = atom(format).map_err(|_| PasteFailure::Unreadable)?;
                if atoms.contains(&atom) {
                    chosen = Some((format, atom, false));
                }
            }
            let Some((format, target, latin1)) = chosen else {
                self.optional_absent = true;
                return Err(PasteFailure::Unsuitable);
            };
            self.phase = Phase::Data {
                format,
                target,
                latin1,
            };
            return Ok(ReadAction::Convert(target));
        } else {
            let property_bytes = ReadScratch(std::mem::take(&mut property.value));
            let (format, target, latin1, mut bytes, incremental) = match phase {
                Phase::Data {
                    format,
                    target,
                    latin1,
                } => {
                    if property.type_ == atoms.INCR {
                        if property.format != 32
                            || property.bytes_after != 0
                            || property_bytes.len() != 4
                        {
                            return Err(PasteFailure::Unreadable);
                        }
                        let size = u32::from_ne_bytes(
                            property_bytes[..]
                                .try_into()
                                .map_err(|_| PasteFailure::Unreadable)?,
                        );
                        if self.want.limit.is_some_and(|limit| size as usize > limit) {
                            return Err(PasteFailure::TooLong);
                        }
                        self.phase = Phase::Incremental {
                            format,
                            target,
                            latin1,
                            bytes: Arriving::for_want(self.want, &self.content_admission)?,
                        };
                        return Ok(ReadAction::Delete);
                    }
                    (
                        format,
                        target,
                        latin1,
                        Arriving::for_want(self.want, &self.content_admission)?,
                        false,
                    )
                }
                Phase::Incremental {
                    format,
                    target,
                    latin1,
                    bytes,
                } => (format, target, latin1, bytes, true),
                Phase::Reading {
                    format,
                    target,
                    latin1,
                    bytes,
                    incremental,
                    ..
                } => (format, target, latin1, bytes, incremental),
                Phase::Finished | Phase::Targets => return Ok(ReadAction::None),
            };
            if property.format != 8 || property.type_ != target {
                return Err(PasteFailure::Unreadable);
            }
            let length = bytes
                .len()
                .checked_add(property_bytes.len())
                .and_then(|length| length.checked_add(property.bytes_after as usize))
                .ok_or(PasteFailure::TooLong)?;
            if self.want.limit.is_some_and(|limit| length > limit) {
                return Err(PasteFailure::TooLong);
            }
            let empty = property_bytes.is_empty();
            let advanced = (property_bytes.len() / 4) as u32;
            bytes.append(&property_bytes, self.want.limit, latin1)?;
            if !empty {
                self.started = now;
            }
            if property.bytes_after != 0 {
                if advanced == 0 {
                    return Err(PasteFailure::Unreadable);
                }
                self.phase = Phase::Reading {
                    format,
                    target,
                    latin1,
                    bytes,
                    incremental,
                    offset: offset + advanced,
                };
            } else {
                if incremental && !empty {
                    self.phase = Phase::Incremental {
                        format,
                        target,
                        latin1,
                        bytes,
                    };
                } else {
                    self.result = Some(bytes.received(
                        format,
                        latin1,
                        self.want.limit,
                        self.identity.clone(),
                    ));
                }
                return Ok(ReadAction::Delete);
            }
        }
        Ok(ReadAction::None)
    }
}

fn received(
    format: &'static str,
    latin1: bool,
    bytes: Vec<u8>,
    limit: Option<usize>,
    identity: Option<Identity>,
) -> Result<Received, PasteFailure> {
    let bytes = ReadScratch(bytes);
    let bytes = if latin1 {
        let length = bytes
            .iter()
            .try_fold(0usize, |length, &byte| {
                length.checked_add(char::from(byte).len_utf8())
            })
            .ok_or(PasteFailure::TooLong)?;
        if limit.is_some_and(|limit| length > limit) {
            return Err(PasteFailure::TooLong);
        }
        let mut text = String::new();
        text.try_reserve_exact(length)
            .map_err(|_| PasteFailure::TooLong)?;
        for &byte in bytes.iter() {
            text.push(char::from(byte));
        }
        text.into_bytes()
    } else {
        bytes.into_bytes()
    };
    let bytes = ReadScratch(bytes);
    if limit.is_some_and(|limit| bytes.len() > limit) {
        return Err(PasteFailure::TooLong);
    }
    Ok(Received {
        format,
        bytes: bytes.into_bytes(),
        selection: identity.map(Selection::X11),
        companions: Vec::new(),
        content: None,
    })
}

/// Convert one property's Latin-1 bytes while receiving it, so EOF only
/// hands over accumulated pieces and never converts the whole selection.
fn append_latin1(content: &mut ContentBytes, bytes: &[u8]) -> Result<(), PasteFailure> {
    let mut buffer = ReadScratch([0_u8; 4096]);
    let mut used = 0;
    for &byte in bytes {
        if used + 2 > buffer.len() {
            content
                .try_append(&buffer[..used])
                .map_err(|_| PasteFailure::TooLong)?;
            used = 0;
        }
        used += char::from(byte).encode_utf8(&mut buffer[used..]).len();
    }
    content
        .try_append(&buffer[..used])
        .map_err(|_| PasteFailure::TooLong)
}

#[cfg(test)]
#[path = "x11_selection_tests.rs"]
mod tests;
