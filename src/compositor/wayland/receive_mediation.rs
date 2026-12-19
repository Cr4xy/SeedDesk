//! Recipient-aware, generation-declared mediation of opaque transfer bytes.
//! Protocol callbacks retain resources only. Admission and all I/O start outside
//! dispatch; neither MIME semantics nor application bus paths belong here.
use super::transfer_mediation::{TransferMediationAdmission, TransferMediationWrite};
use super::*;
use crate::desktop_protocol::{TransferBytes, TransferMediationEnd};
use smithay::wayland::selection::{data_device::DndReceiveOffer, SelectionOffer};

type Principal = (String, DesktopApplicationInstance);
const MAX_PENDING_RECEIVES: usize = 128;

#[derive(Clone)]
enum ReceiveSource {
    Drag(WlDataSource),
    Selection(SelectionSource),
    Owned(SelectionTarget, ClipboardSelection),
    X11Paste(XwmId),
}

#[derive(Clone)]
enum ReceiveOffer {
    Drag(DndReceiveOffer),
    Selection(SelectionOffer),
    X11(XwmId),
}
impl ReceiveOffer {
    fn has_resource(&self) -> bool {
        !matches!(self, Self::X11(_))
    }

    fn resource_is_alive(&self) -> bool {
        match self {
            Self::Drag(offer) => offer.offer().is_alive(),
            Self::Selection(offer) => offer.is_alive(),
            Self::X11(_) => false,
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Drag(a), Self::Drag(b)) => a.offer().id() == b.offer().id(),
            (Self::Selection(a), Self::Selection(b)) => a.id() == b.id(),
            (Self::X11(a), Self::X11(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone)]
struct ReceiveFence {
    offer: ReceiveOffer,
    source: ReceiveSource,
    source_principal: Option<Principal>,
    recipient_principal: Option<Principal>,
    recipient: ClientId,
    revision: Option<u64>,
    window: Option<u64>,
    clipboard_source: Option<SelectionSource>,
    clipboard_proxy: Option<SelectionSource>,
    x11_source: Option<(XwmId, u64)>,
}
struct PendingReceive {
    fence: ReceiveFence,
    mime: String,
    destination: OwnedFd,
    held_before_drop: bool,
}
struct MediatedReceive {
    fence: ReceiveFence,
    destination: Option<OwnedFd>,
    cancel: Arc<seeddesk_wait::Flag>,
    writing: bool,
}
struct ConsumedOffer {
    fence: ReceiveFence,
    mime: String,
}
enum ReceiveFinished {
    Read {
        request: u64,
        bytes: Option<TransferBytes>,
    },
    Written {
        request: u64,
        bytes: Option<usize>,
    },
}

#[derive(Default)]
pub(super) struct TransferReceives {
    pending: Vec<PendingReceive>,
    x11_epochs: HashMap<XwmId, u64>,
    active: BTreeMap<u64, MediatedReceive>,
    consumed: Vec<ConsumedOffer>,
    sender: Option<channel::Sender<ReceiveFinished>>,
    workers: Vec<(Arc<seeddesk_wait::Flag>, seeddesk_wait::Thread<()>)>,
}
impl Drop for TransferReceives {
    fn drop(&mut self) {
        for (cancel, _) in &self.workers {
            cancel.raise();
        }
        // WaylandState is destroyed only after the event loop stops.
        for (_, worker) in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl WaylandState {
    pub(super) fn note_x11_selection_changed(&mut self, xwm: XwmId) {
        let epoch = self.transfer_receives.x11_epochs.entry(xwm).or_default();
        *epoch = epoch.saturating_add(1);
    }

    pub(super) fn forget_x11_selection(&mut self, xwm: XwmId) {
        self.transfer_receives.x11_epochs.remove(&xwm);
    }

    pub(super) fn x11_selection_epoch(&self, xwm: XwmId) -> u64 {
        self.transfer_receives
            .x11_epochs
            .get(&xwm)
            .copied()
            .unwrap_or(0)
    }

    pub(super) fn transfer_principal(&self, client: &Client) -> Option<Principal> {
        // A synthetic X drag bridge has no ClientState application. It belongs
        // to exactly the X server recorded here, never to the focused window.
        if let Some(instance) = self.xwayland.iter().find(|instance| {
            instance.client.id() == client.id()
                || instance
                    .drag_bridge
                    .as_ref()
                    .is_some_and(|bridge| bridge.client == client.id())
        }) {
            return Some((
                instance.application_id.clone(),
                instance.application_instance?,
            ));
        }
        let identity = client.get_data::<ClientState>()?.application.as_ref()?;
        Some((identity.application_id.clone(), identity.instance))
    }

    fn receive_fence_is_current(&self, fence: &ReceiveFence) -> bool {
        if fence
            .x11_source
            .is_some_and(|(xwm, epoch)| epoch == u64::MAX || self.x11_selection_epoch(xwm) != epoch)
        {
            return false;
        }
        if fence
            .clipboard_source
            .as_ref()
            .is_some_and(|source| !source.is_alive())
            || fence
                .clipboard_proxy
                .as_ref()
                .is_some_and(|source| !source.is_alive())
        {
            return false;
        }
        if fence
            .revision
            .is_some_and(|revision| revision != self.clipboard_revision)
        {
            return false;
        }
        let recipient = match &fence.offer {
            ReceiveOffer::Drag(offer) => {
                if !offer.is_active() || self.window_drawing(offer.target()) != fence.window {
                    return false;
                }
                self.display_handle.get_client(offer.target().id()).ok()
            }
            ReceiveOffer::Selection(offer) => {
                if !offer.is_alive() {
                    return false;
                }
                offer.client()
            }
            ReceiveOffer::X11(xwm) => self
                .xwayland
                .iter()
                .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(*xwm))
                .map(|instance| instance.client.clone()),
        };
        let Some(recipient) = recipient else {
            return false;
        };
        if recipient.id() != fence.recipient
            || self.transfer_principal(&recipient) != fence.recipient_principal
        {
            return false;
        }
        let current_source = match &fence.source {
            ReceiveSource::Drag(source) => {
                if !source.is_alive() {
                    return false;
                }
                source
                    .client()
                    .and_then(|client| self.transfer_principal(&client))
            }
            ReceiveSource::Selection(source) => {
                if !source.is_alive()
                    || self
                        .clipboard_client_source
                        .as_ref()
                        .map(SelectionSource::id)
                        != Some(source.id())
                {
                    return false;
                }
                source
                    .client()
                    .and_then(|client| self.transfer_principal(&client))
            }
            ReceiveSource::Owned(_, held) => {
                let current = current_data_device_selection_userdata(&self.seat);
                let same = match (held, current.as_deref()) {
                    (ClipboardSelection::Composed(a), Some(ClipboardSelection::Composed(b))) => {
                        Arc::ptr_eq(a, b)
                    }
                    (
                        ClipboardSelection::X11(a, ar, ae),
                        Some(ClipboardSelection::X11(b, br, be)),
                    ) => a == b && ar == br && ae == be,
                    (
                        ClipboardSelection::X11(owner, _, epoch),
                        Some(ClipboardSelection::Composed(_)),
                    ) => self.clipboard_transfer_x11_pin() == Some((*owner, *epoch)),
                    _ => false,
                };
                if !same {
                    return false;
                }
                self.clipboard_transfer_principal()
            }
            ReceiveSource::X11Paste(xwm) => {
                if self.controlled_xwm(*xwm) {
                    None
                } else {
                    self.clipboard_transfer_principal()
                }
            }
        };
        current_source == fence.source_principal
    }

    fn queue_transfer_receive(
        &mut self,
        source: ReceiveSource,
        offer: ReceiveOffer,
        mime: String,
        destination: OwnedFd,
    ) {
        if matches!(&offer, ReceiveOffer::Drag(_)) {
            if let Some(existing) = self
                .transfer_receives
                .pending
                .iter_mut()
                .find(|queued| queued.mime == mime && queued.fence.offer.same(&offer))
            {
                existing.destination = destination;
                existing.held_before_drop = false;
                return;
            }
        }
        if self.transfer_receives.pending.len() >= MAX_PENDING_RECEIVES {
            return;
        }
        let recipient = match &offer {
            ReceiveOffer::Drag(offer) => self.display_handle.get_client(offer.target().id()).ok(),
            ReceiveOffer::Selection(offer) => offer.client(),
            ReceiveOffer::X11(xwm) => self
                .xwayland
                .iter()
                .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(*xwm))
                .map(|instance| instance.client.clone()),
        };
        let Some(recipient) = recipient else {
            return;
        };
        let source_principal = match &source {
            ReceiveSource::Drag(source) => source
                .client()
                .and_then(|client| self.transfer_principal(&client)),
            ReceiveSource::Selection(source) => source
                .client()
                .and_then(|client| self.transfer_principal(&client)),
            ReceiveSource::Owned(..) => self.clipboard_transfer_principal(),
            ReceiveSource::X11Paste(xwm) => {
                if self.controlled_xwm(*xwm) {
                    None
                } else {
                    self.clipboard_transfer_principal()
                }
            }
        };
        let window = match &offer {
            ReceiveOffer::Drag(offer) => self.window_drawing(offer.target()),
            _ => None,
        };
        let revision =
            (!matches!(&source, ReceiveSource::Drag(_))).then_some(self.clipboard_revision);
        let clipboard_source = revision.and(self.clipboard_client_source.clone());
        let clipboard_proxy = revision.and(self.clipboard_transfer_proxy());
        let x11_source = match &source {
            ReceiveSource::Owned(_, ClipboardSelection::X11(xwm, _, epoch)) => Some((*xwm, *epoch)),
            _ => revision.and(self.clipboard_transfer_x11_pin()),
        };
        let fence = ReceiveFence {
            offer,
            source,
            clipboard_source,
            clipboard_proxy,
            x11_source,
            source_principal,
            recipient_principal: self.transfer_principal(&recipient),
            recipient: recipient.id(),
            revision,
            window,
        };
        self.transfer_receives.pending.push(PendingReceive {
            fence,
            mime,
            destination,
            held_before_drop: false,
        });
    }

    pub(super) fn queue_drag_receive(
        &mut self,
        source: WlDataSource,
        offer: DndReceiveOffer,
        mime: String,
        destination: OwnedFd,
    ) {
        self.queue_transfer_receive(
            ReceiveSource::Drag(source),
            ReceiveOffer::Drag(offer),
            mime,
            destination,
        );
    }
    pub(super) fn queue_selection_receive(
        &mut self,
        source: SelectionSource,
        offer: SelectionOffer,
        mime: String,
        destination: OwnedFd,
    ) {
        self.queue_transfer_receive(
            ReceiveSource::Selection(source),
            ReceiveOffer::Selection(offer),
            mime,
            destination,
        );
    }
    pub(super) fn queue_owned_selection_receive(
        &mut self,
        ty: SelectionTarget,
        source: ClipboardSelection,
        offer: SelectionOffer,
        mime: String,
        destination: OwnedFd,
    ) {
        self.queue_transfer_receive(
            ReceiveSource::Owned(ty, source),
            ReceiveOffer::Selection(offer),
            mime,
            destination,
        );
    }
    pub(super) fn queue_x11_selection_receive(
        &mut self,
        xwm: XwmId,
        mime: String,
        destination: OwnedFd,
    ) {
        self.queue_transfer_receive(
            ReceiveSource::X11Paste(xwm),
            ReceiveOffer::X11(xwm),
            mime,
            destination,
        );
    }
    fn send_transfer_source(&mut self, source: &ReceiveSource, mime: String, fd: OwnedFd) {
        match source {
            ReceiveSource::Drag(source) => source.send(mime, fd.as_fd()),
            ReceiveSource::Selection(source) => source.send(mime, fd),
            ReceiveSource::Owned(ty, held) => {
                SelectionHandler::send_selection(self, *ty, mime, fd, self.seat.clone(), held)
            }
            ReceiveSource::X11Paste(xwm) => self.send_unmediated_x11_selection(*xwm, mime, fd),
        }
    }
}

impl Runtime {
    fn transfer_receive_sender(&mut self) -> Option<channel::Sender<ReceiveFinished>> {
        if let Some(sender) = &self.wayland.transfer_receives.sender {
            return Some(sender.clone());
        }
        let (sender, receiver) = channel::channel();
        self.wayland
            .loop_handle
            .insert_source(receiver, |event, _, runtime| {
                if let channel::Event::Msg(finished) = event {
                    runtime.finish_transfer_receive(finished);
                }
            })
            .ok()?;
        self.wayland.transfer_receives.sender = Some(sender.clone());
        Some(sender)
    }

    fn has_transfer_mediation_rule(&self, mime: &str) -> bool {
        self.wayland
            .desktop
            .manifest
            .policy
            .transfer_mediations
            .iter()
            .any(|rule| rule.mime_type == mime)
    }

    pub(super) fn drain_pending_transfer_receives(&mut self) {
        let mut retained = Vec::new();
        for mut receive in std::mem::take(&mut self.wayland.transfer_receives.pending) {
            // Consumption outlives the generation which admitted it. Removing a
            // rule on reload must never turn a consumed offer into a raw retry.
            if self.wayland.transfer_receives.consumed.iter().any(|used| {
                used.mime == receive.mime
                    && (used.fence.offer.has_resource()
                        || used.fence.revision == receive.fence.revision)
                    && used.fence.offer.same(&receive.fence.offer)
            }) {
                continue;
            }
            // A program may read a drag offer while the pointer only hovers
            // over its window. Mediated drags wait until the physical drop so a
            // hovering program cannot raise a card or consume the source; if
            // the drag leaves or ends without a drop, this receive is dropped.
            if self.has_transfer_mediation_rule(&receive.mime) {
                if let ReceiveOffer::Drag(offer) = &receive.fence.offer {
                    if !offer.is_dropped() {
                        if self.wayland.receive_fence_is_current(&receive.fence) {
                            receive.held_before_drop = true;
                            if let Some(existing) =
                                retained.iter_mut().find(|held: &&mut PendingReceive| {
                                    held.mime == receive.mime
                                        && held.fence.offer.same(&receive.fence.offer)
                                })
                            {
                                *existing = receive;
                            } else {
                                retained.push(receive);
                            }
                        }
                        continue;
                    }
                    if receive.held_before_drop && destination_pipe_closed(&receive.destination) {
                        continue;
                    }
                }
            }
            match self.admit_transfer_mediation(
                &receive.mime,
                receive.fence.source_principal.clone(),
                receive.fence.recipient_principal.clone(),
            ) {
                TransferMediationAdmission::PassThrough => self.wayland.send_transfer_source(
                    &receive.fence.source,
                    receive.mime,
                    receive.destination,
                ),
                TransferMediationAdmission::Refused => {}
                TransferMediationAdmission::Admitted { request, rule } => {
                    if !self.wayland.receive_fence_is_current(&receive.fence)
                        || self.wayland.transfer_receives.consumed.len() >= MAX_PENDING_RECEIVES
                    {
                        self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
                        continue;
                    }
                    let setup = (|| -> Option<_> {
                        Some((
                            Arc::new(seeddesk_wait::Flag::new().ok()?),
                            ClipboardReadSlot::claim()?,
                            clipboard_pipe().ok()?,
                            self.transfer_receive_sender()?,
                        ))
                    })();
                    let Some((cancel, slot, (reader, writer), sender)) = setup else {
                        self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
                        continue;
                    };
                    let fence = receive.fence;
                    self.wayland.transfer_receives.active.insert(
                        request,
                        MediatedReceive {
                            fence: fence.clone(),
                            destination: Some(receive.destination),
                            cancel: cancel.clone(),
                            writing: false,
                        },
                    );
                    if !self.transfer_mediation_receive_is_current(request) {
                        self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
                        continue;
                    }
                    let worker_cancel = cancel.clone();
                    let started = seeddesk_wait::spawn(
                        thread::Builder::new().name("seeddesk-transfer-read".into()),
                        move || {
                            let _slot = slot;
                            let bytes = read_mediated_transfer(
                                reader,
                                rule.input_max_bytes,
                                &worker_cancel,
                            )
                            .ok();
                            let _ = sender.send(ReceiveFinished::Read { request, bytes });
                        },
                    );
                    match started {
                        Ok(worker) => {
                            self.wayland
                                .transfer_receives
                                .workers
                                .push((cancel, worker));
                            self.wayland.transfer_receives.consumed.push(ConsumedOffer {
                                fence: fence.clone(),
                                mime: receive.mime.clone(),
                            });
                            // Exactly one request to this retained source. No raw fallback follows it.
                            self.wayland
                                .send_transfer_source(&fence.source, receive.mime, writer);
                        }
                        Err(_) => {
                            self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged)
                        }
                    }
                }
            }
        }
        if !retained.is_empty() {
            retained.append(&mut self.wayland.transfer_receives.pending);
            self.wayland.transfer_receives.pending = retained;
        }
    }

    pub(super) fn transfer_receive_resources_are_current(&self, request: u64) -> bool {
        self.wayland
            .transfer_receives
            .active
            .get(&request)
            .is_some_and(|receive| {
                !receive.cancel.is_raised() && self.wayland.receive_fence_is_current(&receive.fence)
            })
    }

    pub(super) fn deliver_mediated_transfer(&mut self, write: TransferMediationWrite) {
        let request = write.request;
        if !self.transfer_mediation_receive_is_current(request) {
            self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
            return;
        }
        // A repeated completion must not retire a writer already delivering the
        // first completion, nor acquire a second descriptor.
        if self
            .wayland
            .transfer_receives
            .active
            .get(&request)
            .is_some_and(|receive| receive.writing)
        {
            return;
        }
        let setup = (|| -> Option<_> {
            Some((
                ClipboardWriterSlot::claim()?,
                self.transfer_receive_sender()?,
            ))
        })();
        let Some((slot, sender)) = setup else {
            self.transfer_mediation_delivery(request, None);
            self.end_transfer_mediation(request, TransferMediationEnd::DeliveryFailed);
            return;
        };
        let receive = self
            .wayland
            .transfer_receives
            .active
            .get_mut(&request)
            .expect("validated receive");
        let Some(fd) = receive.destination.take() else {
            return;
        };
        receive.writing = true;
        let cancel = receive.cancel.clone();
        let worker_cancel = cancel.clone();
        let started = seeddesk_wait::spawn(
            thread::Builder::new().name("seeddesk-transfer-write".into()),
            move || {
                let _slot = slot;
                let bytes = write_mediated_transfer(fd, &write.bytes, &worker_cancel).ok();
                let _ = sender.send(ReceiveFinished::Written { request, bytes });
            },
        );
        match started {
            Ok(worker) => self
                .wayland
                .transfer_receives
                .workers
                .push((cancel, worker)),
            Err(_) => {
                self.transfer_mediation_delivery(request, None);
                self.end_transfer_mediation(request, TransferMediationEnd::DeliveryFailed);
            }
        }
    }

    fn finish_transfer_receive(&mut self, finished: ReceiveFinished) {
        match finished {
            ReceiveFinished::Read { request, bytes } => {
                if !self.transfer_mediation_receive_is_current(request) {
                    self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
                } else if let Some(bytes) = bytes {
                    self.request_transfer_mediation(request, bytes);
                } else {
                    self.end_transfer_mediation(request, TransferMediationEnd::DeliveryFailed);
                }
            }
            ReceiveFinished::Written { request, bytes } => {
                let bytes = bytes.filter(|_| self.transfer_mediation_receive_is_current(request));
                self.transfer_mediation_delivery(request, bytes);
                if bytes.is_none() {
                    self.end_transfer_mediation(request, TransferMediationEnd::DeliveryFailed);
                }
                // Success retains exact pins until the recipient's terminal
                // release; EOF means FD delivery, never completion of its use.
            }
        }
    }

    pub(super) fn retire_mediated_transfer(&mut self, request: u64, _reason: TransferMediationEnd) {
        if let Some(receive) = self.wayland.transfer_receives.active.remove(&request) {
            receive.cancel.raise();
        }
        // The reducer owns terminal publication. Its end wrapper calls this
        // resource-only hook before releasing bus proofs and emitting Ended.
    }

    pub(super) fn maintain_transfer_receives(&mut self) {
        let stale = self
            .wayland
            .transfer_receives
            .active
            .keys()
            .copied()
            .filter(|request| !self.transfer_receive_resources_are_current(*request))
            .collect::<Vec<_>>();
        for request in stale {
            self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
        }
        let mut consumed = std::mem::take(&mut self.wayland.transfer_receives.consumed);
        // Retain consumption while the offer resource is alive so clipboard/window changes or
        // reloads cannot replay it.
        consumed.retain(|used| {
            if used.fence.offer.has_resource() {
                used.fence.offer.resource_is_alive()
            } else {
                used.fence.revision == Some(self.wayland.clipboard_revision)
                    && self
                        .wayland
                        .xwayland
                        .iter()
                        .any(|instance| instance.client.id() == used.fence.recipient)
            }
        });
        self.wayland.transfer_receives.consumed = consumed;
        let workers = std::mem::take(&mut self.wayland.transfer_receives.workers);
        for (cancel, worker) in workers {
            if worker.is_finished() {
                let _ = worker.join();
            } else {
                self.wayland
                    .transfer_receives
                    .workers
                    .push((cancel, worker));
            }
        }
    }
}

fn transfer_cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "transfer retired")
}

fn destination_pipe_closed(fd: &OwnedFd) -> bool {
    let mut pollfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: `pollfd` points to one valid `libc::pollfd` entry.
    let ready = unsafe { libc::poll(&mut pollfd, 1, 0) };
    ready > 0 && (pollfd.revents & (libc::POLLERR | libc::POLLHUP)) != 0
}

fn read_mediated_transfer(
    fd: OwnedFd,
    limit: usize,
    cancel: &seeddesk_wait::Flag,
) -> io::Result<TransferBytes> {
    let mut source = File::from(fd);
    prepare_clipboard_writer(&source)?;
    let mut bytes = seeddesk_core::authentication::PrivateBytes(Vec::new());
    bytes.try_reserve_exact(limit).map_err(io::Error::other)?;
    let mut chunk = seeddesk_core::authentication::PrivateBytes(vec![0; 8192]);
    let mut deadline = CLIPBOARD_READ.deadline(CLIPBOARD_READ_TIMEOUT);
    loop {
        if cancel.is_raised() {
            return Err(transfer_cancelled());
        }
        match source.read(&mut chunk) {
            Ok(0) => {
                return TransferBytes::new(std::mem::take(&mut bytes.0))
                    .map_err(|_| io::Error::other("transfer exceeds protocol bound"))
            }
            Ok(count) => {
                if count > limit.saturating_sub(bytes.len()) {
                    return Err(io::Error::other("transfer exceeds declared bound"));
                }
                bytes.extend_from_slice(&chunk[..count]);
                deadline = CLIPBOARD_READ.deadline(CLIPBOARD_READ_TIMEOUT);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if CLIPBOARD_READ.remaining(deadline).is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "transfer source stopped",
                    ));
                }
                let watched = [
                    (cancel.as_fd(), seeddesk_wait::Interest::Readable),
                    (source.as_fd(), seeddesk_wait::Interest::Readable),
                ];
                seeddesk_wait::first_readiness(&watched, &CLIPBOARD_READ.until(deadline))?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn write_mediated_transfer(
    fd: OwnedFd,
    bytes: &TransferBytes,
    cancel: &seeddesk_wait::Flag,
) -> io::Result<usize> {
    let mut destination = File::from(fd);
    prepare_clipboard_writer(&destination)?;
    let mut written = 0;
    let mut deadline = CLIPBOARD_WRITE.deadline(CLIPBOARD_WRITE_TIMEOUT);
    while written < bytes.len() {
        if cancel.is_raised() {
            return Err(transfer_cancelled());
        }
        match destination.write(&bytes.as_slice()[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "transfer recipient closed",
                ))
            }
            Ok(count) => {
                written += count;
                deadline = CLIPBOARD_WRITE.deadline(CLIPBOARD_WRITE_TIMEOUT);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if CLIPBOARD_WRITE.remaining(deadline).is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "transfer recipient stopped",
                    ));
                }
                let watched = [
                    (cancel.as_fd(), seeddesk_wait::Interest::Readable),
                    (destination.as_fd(), seeddesk_wait::Interest::Writable),
                ];
                if let Some((1, ready)) =
                    seeddesk_wait::first_readiness(&watched, &CLIPBOARD_WRITE.until(deadline))?
                {
                    if ready.ended() {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "transfer recipient closed",
                        ));
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    if cancel.is_raised() {
        return Err(transfer_cancelled());
    }
    Ok(written)
}

#[cfg(test)]
#[path = "receive_mediation_tests.rs"]
mod tests;
