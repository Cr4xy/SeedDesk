//! Admission is synchronous; native work and human answers never hold the model lock.
use super::*;
use std::os::fd::OwnedFd;
/// The answer to one page request of a listing.
pub enum Page {
    Read(Box<Enumeration>),
    Awaited(mpsc::Receiver<Enumeration>),
}
impl Service {
    fn start_mount(
        &mut self,
        device: Option<DeviceHandle>,
        transport: Transport,
        uri: String,
        title: String,
        interactive: bool,
    ) -> Result<Handle, Failure> {
        if !matches!(self.readiness, Readiness::Ready) {
            return Err(Failure::new(
                FailureKind::Disconnected,
                "The shared connection service is not ready.",
            ));
        }
        if let Some(d) = &device {
            let existing = self
                .mounts
                .iter()
                .find(|(_, m)| !m.revoked && m.view.device.as_ref() == Some(d))
                .map(|(h, m)| {
                    (
                        h.clone(),
                        matches!(m.view.readiness, Readiness::Failed { .. }) && !m.native_exported,
                    )
                });
            if let Some((handle, retryable)) = existing {
                if !retryable {
                    return Ok(handle);
                }
                self.release_failure(&handle);
            }
        }
        if self.mounts.len() >= MAX_MOUNTS {
            return Err(Failure::new(
                FailureKind::Limit,
                "Too many sources are connected.",
            ));
        }
        if !self.metadata_fits(16 * 1024 + self.preparing.len() * 76 * 1024) {
            return Err(Failure::new(
                FailureKind::Limit,
                "The session connection metadata reached its size limit.",
            ));
        }
        let title = title.chars().take(256).collect();
        let device_key = device.as_ref().and_then(|h| {
            self.devices
                .iter()
                .find(|(_, d)| &d.view.handle == h)
                .map(|(k, _)| k.clone())
        });
        let capabilities = device
            .as_ref()
            .and_then(|h| {
                self.devices
                    .values()
                    .find(|d| &d.view.handle == h)
                    .map(|d| d.view.capabilities.clone())
            })
            .unwrap_or(Capabilities {
                native_list: true,
                native_pull: true,
                stream_read: Some(true),
                read_only_projection: true,
            });
        let handle = self.identity();
        self.host.send(Command::Mount {
            handle: handle.clone(),
            device_key,
            transport,
            uri: uri.clone(),
            interactive,
        })?;
        self.mounts.insert(
            handle.clone(),
            MountRecord {
                view: Mount {
                    handle: handle.clone(),
                    device,
                    title,
                    transport,
                    readiness: Readiness::Starting,
                    actual_root: None,
                    challenge: None,
                    capabilities,
                },
                native_exported: false,
                unmounting: false,
                revoked: false,
            },
        );
        self.changed();
        Ok(handle)
    }
    fn release_failure(&mut self, handle: &Handle) {
        self.mounts.remove(handle);
        self.retire_mount_attempts(handle);
        if self.released_failures.len() >= 256 {
            let oldest = self
                .released_failures
                .iter()
                .min_by_key(|h| h.epoch)
                .cloned()
                .unwrap();
            self.released_failures.remove(&oldest);
        }
        self.released_failures.insert(handle.clone());
        self.changed();
    }
    /// The next page of a listing, or nothing while its backend has read no
    /// further than the caller.
    fn list_page(
        &mut self,
        object: &ObjectRef,
        cursor: &ListingCursor,
    ) -> Result<Option<Enumeration>, Failure> {
        let listing = self.listings.get(&cursor.handle).ok_or_else(stale)?;
        let start = cursor.offset as usize;
        if listing.object != *object
            || start > listing.entries.len()
            || !self.mounts.contains_key(&object.mount)
        {
            return Err(stale());
        }
        if start == listing.entries.len() && listing.ended.is_none() {
            return Ok(None);
        }
        let mut bytes = 0;
        let entries = listing.entries[start..]
            .iter()
            .take(PAGE_SIZE)
            .take_while(|entry| {
                let first = bytes == 0;
                bytes += native_info::entry_bytes(entry);
                first || bytes <= native_info::PART_BYTES
            })
            .cloned()
            .collect::<Vec<_>>();
        let end = start + entries.len();
        let more = end < listing.entries.len() || listing.ended.is_none();
        let completeness = match &listing.ended {
            None => Completeness::Partial { failure: None },
            Some(Completeness::Complete) if more => Completeness::Partial { failure: None },
            Some(ended) => ended.clone(),
        };
        let next = if more {
            Some(ListingCursor {
                handle: cursor.handle.clone(),
                offset: u32::try_from(end).map_err(|_| stale())?,
            })
        } else {
            self.end_listing(&cursor.handle);
            None
        };
        Ok(Some(Enumeration {
            object: object.clone(),
            entries,
            cursor: next,
            completeness,
        }))
    }
    /// The page `cursor` asks for, now or as soon as its backend read on.
    pub fn next_page(
        &mut self,
        object: &ObjectRef,
        cursor: ListingCursor,
    ) -> Result<Page, Failure> {
        if let Some(page) = self.list_page(object, &cursor)? {
            return Ok(Page::Read(Box::new(page)));
        }
        let (tx, rx) = mpsc::sync_channel(1).expect("create GVfs response channel");
        let listing = self.listings.get_mut(&cursor.handle).ok_or_else(stale)?;
        listing.waiting = Some((cursor, tx));
        Ok(Page::Awaited(rx))
    }
    fn end_listing(&mut self, handle: &Handle) {
        self.listings.remove(handle);
        self.listing_leases.remove(handle);
        self.lease_signal.notify();
    }
    /// Gives a caller waiting at the end of what was read its next page.
    pub fn answer_waiting(&mut self, handle: &Handle) {
        let Some((cursor, reply)) = self
            .listings
            .get_mut(handle)
            .and_then(|listing| listing.waiting.take())
        else {
            return;
        };
        let object = self.listings[handle].object.clone();
        match self.list_page(&object, &cursor) {
            Ok(Some(page)) => {
                if reply.try_send(page).is_err() {
                    // The caller gave up waiting and asks for no more pages.
                    self.end_listing(handle);
                }
            }
            Ok(None) => {
                if let Some(listing) = self.listings.get_mut(handle) {
                    listing.waiting = Some((cursor, reply));
                }
            }
            Err(_) => {}
        }
    }
    /// Entries of a listing still being read. The first of them answer its
    /// request; later ones wait for the page that asks for them.
    pub fn listing_part(&mut self, ticket: u64, entries: Vec<Entry>) {
        let Some(Pending::Enumeration {
            object,
            lease,
            abandoned,
            listing,
            ..
        }) = self.pending.get(&ticket)
        else {
            return;
        };
        if let Some(handle) = listing.clone() {
            if let Some(listing) = self.listings.get_mut(&handle) {
                listing.entries.extend(entries);
                self.answer_waiting(&handle);
            }
            return;
        }
        if *abandoned
            || lease
                .as_ref()
                .is_some_and(|lease| runtime::lease_ended(lease))
            || !self.mounts.contains_key(&object.mount)
        {
            return;
        }
        let object = object.clone();
        let handle = self.identity();
        let Some(Pending::Enumeration {
            reply,
            lease,
            listing,
            ..
        }) = self.pending.get_mut(&ticket)
        else {
            return;
        };
        *listing = Some(handle.clone());
        let reply = reply.clone();
        if let Some(lease) = lease.take() {
            self.listing_leases.insert(handle.clone(), lease);
        }
        self.listings.insert(
            handle.clone(),
            Listing {
                object,
                entries,
                ended: None,
                waiting: Some((
                    ListingCursor {
                        handle: handle.clone(),
                        offset: 0,
                    },
                    reply,
                )),
            },
        );
        self.lease_signal.notify();
        self.answer_waiting(&handle);
    }
    #[cfg(test)]
    pub fn retain_listing(&mut self, listing: Enumeration) -> Enumeration {
        self.retain_leased_listing(listing, None)
    }
    pub fn retain_leased_listing(
        &mut self,
        listing: Enumeration,
        lease: Option<Arc<LeaseEndpoint>>,
    ) -> Enumeration {
        if listing.entries.len() <= PAGE_SIZE {
            return listing;
        }
        let handle = self.identity();
        let object = listing.object.clone();
        self.listings.insert(
            handle.clone(),
            Listing {
                object: listing.object,
                entries: listing.entries,
                ended: Some(listing.completeness),
                waiting: None,
            },
        );
        if let Some(lease) = lease {
            self.listing_leases.insert(handle.clone(), lease);
            self.lease_signal.notify();
        }
        self.list_page(&object, &ListingCursor { handle, offset: 0 })
            .ok()
            .flatten()
            .expect("a listing just retained has a first page")
    }
    /// Scans and retained listings, each counted once.
    fn open_listings(&self) -> usize {
        self.pending.len()
            + self
                .listings
                .values()
                .filter(|listing| listing.ended.is_some())
                .count()
    }
    pub fn begin_enumeration(
        &mut self,
        object: ObjectRef,
        lease: Option<Arc<LeaseEndpoint>>,
    ) -> Result<mpsc::Receiver<Enumeration>, Failure> {
        if self.open_listings() >= 8 {
            return Err(Failure::new(
                FailureKind::Limit,
                "Finish an open folder listing before opening another.",
            ));
        }
        let ticket = self.ticket();
        let (tx, rx) = mpsc::sync_channel(1).expect("create GVfs response channel");
        self.host.send(Command::Enumerate {
            ticket,
            object: object.clone(),
        })?;
        self.pending.insert(
            ticket,
            Pending::Enumeration {
                object,
                reply: tx,
                lease,
                abandoned: false,
                listing: None,
            },
        );
        self.lease_signal.notify();
        Ok(rx)
    }
}

pub fn reserve(
    shared: &Shared,
    expected: String,
    descriptor: Option<OwnedFd>,
) -> Result<ReservationReply, Failure> {
    let lease = runtime::lease_endpoint(descriptor.ok_or_else(stale)?)?;
    let mut service = shared.lock().unwrap();
    if expected != service.service
        || !matches!(service.readiness, Readiness::Ready)
        || runtime::lease_ended(&lease)
    {
        return Err(stale());
    }
    if service.reserved_attempts.len() >= 256 {
        return Err(Failure::new(FailureKind::Limit, "The connection service has reached its limit. Disconnect another source and try again."));
    }
    let attempt = service.identity();
    service
        .reserved_attempts
        .insert(attempt.clone(), ReservedAttempt::Reserved(lease));
    service.lease_signal.notify();
    Ok(ReservationReply {
        snapshot: service.snapshot(),
        attempt,
    })
}

pub fn dispatch(shared: &Shared, request: Request, mut directory: Option<OwnedFd>) -> Reply {
    let mut service = shared.lock().unwrap();
    let mut reply = service.reply();
    if let Err(error) = request.validate() {
        reply.failure = Some(Failure::new(FailureKind::Unsupported, error));
        return reply;
    }
    let leased_initial = matches!(&request, Request::EnumerateLeased { cursor: None, .. });
    if directory.is_some() && !matches!(request, Request::Import { .. }) && !leased_initial {
        reply.failure = Some(Failure::new(
            FailureKind::Unsupported,
            "That descriptor does not belong to this connection request.",
        ));
        return reply;
    }
    if let Request::Import {
        object,
        destination,
    } = request
    {
        drop(service);
        return super::imports::start(shared, object, destination, directory);
    }
    let lease = if leased_initial {
        match directory
            .take()
            .ok_or_else(stale)
            .and_then(runtime::lease_endpoint)
        {
            Ok(lease) if !runtime::lease_ended(&lease) => Some(lease),
            Ok(_) => {
                reply.failure = Some(stale());
                return reply;
            }
            Err(failure) => {
                reply.failure = Some(failure);
                return reply;
            }
        }
    } else {
        None
    };
    enum Wait {
        Unmount(mpsc::Receiver<Option<Failure>>),
        Enumeration(mpsc::Receiver<Enumeration>),
    }
    let mut wait = None;
    let outcome = (|| -> Result<(), Failure> {
        match request {
            Request::Snapshot => {}
            Request::Capabilities | Request::Subscribe | Request::ReserveMountAttempt { .. } => {
                return Err(Failure::new(
                    FailureKind::Unsupported,
                    "That request needs its dedicated connection reply.",
                ));
            }
            Request::Discover => {
                // Failed readiness restarts via runtime after publication; skip Discover here.
                if !matches!(service.readiness, Readiness::Failed { .. }) {
                    service.host.send(Command::Discover)?;
                }
            }
            Request::Mount { device } => {
                let d = service
                    .devices
                    .values()
                    .find(|d| d.view.handle == device)
                    .ok_or_else(stale)?;
                if !d.view.can_mount {
                    return Err(Failure::new(
                        FailureKind::LockedOrNotOffering,
                        "Unlock the device and choose its file-transfer or camera mode.",
                    ));
                }
                let (transport, uri, title) = (
                    d.facts.transport,
                    d.facts.uri.clone(),
                    d.facts.title.clone(),
                );
                reply.mount =
                    Some(service.start_mount(Some(device), transport, uri, title, true)?);
            }
            Request::MountUri {
                service: expected,
                attempt,
                transport,
                uri,
                title,
                interactive,
            } => {
                if expected != service.service {
                    return Err(stale());
                }
                if matches!(transport, Transport::Mtp | Transport::Gphoto) {
                    return Err(Failure::new(
                        FailureKind::Unsupported,
                        "Choose a currently discovered phone or camera.",
                    ));
                }
                if let Some((t, u, name, i, handle)) = service.attempts.get(&attempt) {
                    if (*t, u, name, *i) != (transport, &uri, &title, interactive) {
                        return Err(Failure::new(
                            FailureKind::Stale,
                            "That connection attempt was reused for another address.",
                        ));
                    }
                    if service.mount(handle).is_err() {
                        return Err(stale());
                    }
                    reply.mount = Some(handle.clone());
                } else {
                    if service.attempts.len() >= 256 {
                        return Err(Failure::new(
                            FailureKind::Limit,
                            "Too many connection attempts are retained in this session.",
                        ));
                    }
                    let h = service.start_mount(
                        None,
                        transport,
                        uri.clone(),
                        title.clone(),
                        interactive,
                    )?;
                    service
                        .attempts
                        .insert(attempt, (transport, uri, title, interactive, h.clone()));
                    reply.mount = Some(h);
                }
            }
            Request::MountReserved {
                attempt,
                transport,
                uri,
                title,
                interactive,
            } => {
                if attempt.service != service.service
                    || matches!(transport, Transport::Mtp | Transport::Gphoto)
                {
                    return Err(stale());
                }
                match service.reserved_attempts.get(&attempt).ok_or_else(stale)? {
                    ReservedAttempt::Active {
                        transport: t,
                        uri: u,
                        title: name,
                        interactive: i,
                        mount,
                    } => {
                        if (*t, u, name, *i) != (transport, &uri, &title, interactive)
                            || service.mount(mount).is_err()
                        {
                            return Err(stale());
                        }
                        reply.mount = Some(mount.clone());
                    }
                    ReservedAttempt::Reserved(lease) => {
                        if runtime::lease_ended(lease) {
                            service.end_lease(&LeaseKey::Reservation(attempt));
                            return Err(stale());
                        }
                        let mount = service.start_mount(
                            None,
                            transport,
                            uri.clone(),
                            title.clone(),
                            interactive,
                        )?;
                        service.reserved_attempts.insert(
                            attempt,
                            ReservedAttempt::Active {
                                transport,
                                uri,
                                title,
                                interactive,
                                mount: mount.clone(),
                            },
                        );
                        service.lease_signal.notify();
                        reply.mount = Some(mount);
                    }
                }
            }
            Request::Unmount { mount } => {
                if service.released_failures.contains(&mount) {
                    return Ok(());
                }
                let record = service.mounts.get(&mount).ok_or_else(stale)?;
                if record.revoked {
                    if record.native_exported && !record.unmounting {
                        service.cleanup_revoked(&mount);
                    }
                    return Ok(());
                }
                if matches!(record.view.readiness, Readiness::Starting) {
                    let _ = service.host.send(Command::Cancel {
                        handle: mount.clone(),
                    });
                    let record = service.mounts.get_mut(&mount).unwrap();
                    record.revoked = true;
                    record.view.actual_root = None;
                    record.view.challenge = None;
                    if record.native_exported {
                        service.cleanup_revoked(&mount);
                    }
                    service.changed();
                    return Ok(());
                }
                if record.unmounting
                    || service.changes.values().any(|(m, _)| *m == mount)
                    || service.preparing.values().any(|o| o.mount == mount)
                    || service.imports.values().any(|i| {
                        i.source.mount == mount
                            && matches!(
                                i.state,
                                ImportState::Running
                                    | ImportState::Cancelling
                                    | ImportState::Finishing
                            )
                    })
                {
                    return Err(busy());
                }
                if !record.native_exported
                    && matches!(record.view.readiness, Readiness::Failed { .. })
                {
                    service.release_failure(&mount);
                    return Ok(());
                }
                if service.pending.len() >= 8 {
                    return Err(busy());
                }
                let ticket = service.ticket();
                let (tx, rx) = mpsc::sync_channel(1).expect("create GVfs response channel");
                service.host.send(Command::Unmount {
                    ticket,
                    handle: mount.clone(),
                })?;
                service.mounts.get_mut(&mount).unwrap().unmounting = true;
                service.pending.insert(
                    ticket,
                    Pending::Unmount {
                        handle: mount,
                        reply: Some(tx),
                    },
                );
                wait = Some(Wait::Unmount(rx));
                service.changed();
            }
            Request::Enumerate { object, cursor } | Request::EnumerateLeased { object, cursor } => {
                let record = service.mount(&object.mount)?;
                if record.unmounting
                    || !record.view.capabilities.native_list
                    || !matches!(record.view.readiness, Readiness::Ready)
                {
                    return Err(busy());
                }
                if let Some(cursor) = cursor {
                    if service
                        .listing_leases
                        .get(&cursor.handle)
                        .is_some_and(|lease| runtime::lease_ended(lease))
                    {
                        service.end_lease(&LeaseKey::Listing(cursor.handle));
                        return Err(stale());
                    }
                    match service.next_page(&object, cursor)? {
                        Page::Read(page) => reply.enumeration = Some(*page),
                        Page::Awaited(rx) => wait = Some(Wait::Enumeration(rx)),
                    }
                } else {
                    let rx = service.begin_enumeration(object, lease)?;
                    wait = Some(Wait::Enumeration(rx));
                }
            }
            Request::Import { .. } => unreachable!("imports are admitted outside the model lock"),
            Request::Change { .. } | Request::Write { .. } => {
                return Err(Failure::new(
                    FailureKind::Unsupported,
                    "That request needs its dedicated connection reply.",
                ));
            }
            Request::ImportStatus { import } => {
                reply.import = Some(service.imports.get(&import).ok_or_else(stale)?.clone())
            }
            Request::CancelImport { import } => {
                let record = service.imports.get(&import).ok_or_else(stale)?;
                if matches!(record.state, ImportState::Finishing) {
                    return Err(busy());
                }
                if matches!(
                    record.state,
                    ImportState::Running | ImportState::Cancelling | ImportState::Finishing
                ) {
                    service.host.send(Command::Cancel {
                        handle: import.clone(),
                    })?;
                    service.imports.get_mut(&import).unwrap().state = ImportState::Cancelling;
                    service.changed();
                }
                reply.import = service.imports.get(&import).cloned();
            }
            Request::ForgetImport { import } => {
                if service.imports.get(&import).is_some_and(|i| {
                    matches!(
                        i.state,
                        ImportState::Running | ImportState::Cancelling | ImportState::Finishing
                    )
                }) {
                    return Err(busy());
                }
                service.imports.remove(&import).ok_or_else(stale)?;
                service.sinks.remove(&import);
                service.changed();
            }
            Request::Answer {
                mount,
                serial,
                answer,
            } => {
                let m = service.mount(&mount)?;
                if m.view.challenge.as_ref().is_none_or(|c| c.serial != serial) {
                    return Err(stale());
                }
                service.host.send(Command::Answer {
                    handle: mount.clone(),
                    serial,
                    answer,
                })?;
                service.mounts.get_mut(&mount).unwrap().view.challenge = None;
                service.changed();
            }
        }
        Ok(())
    })();
    if let Err(f) = outcome {
        reply.failure = Some(f);
    }
    reply.snapshot = service.snapshot();
    drop(service);
    if let Some(wait) = wait {
        // This is a transport watchdog, never a correctness deadline for native work.
        match wait {
            Wait::Unmount(rx) => match rx.recv_within(
                &seeddesk_core::clock::Watchdog::named("gvfs.native_reply")
                    .within(std::time::Duration::from_secs(30)),
            ) {
                Ok(Ok(Some(f))) => reply.failure = f,
                _ => reply.failure = Some(Failure::new(
                    FailureKind::Busy,
                    "The disconnect is still pending. Check its connection state before retrying.",
                )),
            },
            Wait::Enumeration(rx) => {
                match rx.recv_within(
                    &seeddesk_core::clock::Watchdog::named("gvfs.native_reply")
                        .within(std::time::Duration::from_secs(30)),
                ) {
                    Ok(Ok(Some(e))) => reply.enumeration = Some(e),
                    // The source or the caller's hold on the listing is gone.
                    Ok(Err(_)) => reply.failure = Some(stale()),
                    _ => reply.failure = Some(Failure::new(
                        FailureKind::Busy,
                        "The folder has not finished listing. Wait for the device and try again.",
                    )),
                }
            }
        }
        reply.snapshot = shared.lock().unwrap().snapshot();
    }
    reply
}
