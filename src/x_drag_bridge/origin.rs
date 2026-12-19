//! X11 sources use the same persistent bridge and selection pipes as recipients.
//! The proxy exists only while an X client owns XdndSelection. Payloads stream
//! through bounded property chunks; a slow Wayland reader applies backpressure.
use super::*;
use seeddesk_core::authentication::PrivateBytes;
use std::{fs::File, io::Write};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};

pub(super) struct Origin {
    manager: WlDataDeviceManager,
    device: WlDataDevice,
    surface: WlSurface,
    handle: QueueHandle<Bridge>,
    owner: Window,
    owner_time: u32,
    source: Option<WlDataSource>,
    types: Vec<(String, Atom)>,
    action: Option<Atom>,
    supported: DndAction,
    dropped: bool,
    terminal: Option<bool>,
    finished_sent: bool,
    transfers: Vec<Transfer>,
}

struct Transfer {
    window: Window,
    target: Atom,
    writer: File,
    chunk: PrivateBytes,
    offset: usize,
    property_offset: u32,
    remaining: bool,
    incremental: bool,
    end: bool,
    deadline: Instant,
}

impl Origin {
    pub(super) fn new(
        manager: WlDataDeviceManager,
        device: WlDataDevice,
        surface: WlSurface,
        handle: QueueHandle<Bridge>,
    ) -> Self {
        Self {
            manager,
            device,
            surface,
            handle,
            owner: NONE,
            owner_time: CURRENT_TIME,
            source: None,
            types: Vec::new(),
            action: None,
            supported: DndAction::None,
            dropped: false,
            terminal: None,
            finished_sent: false,
            transfers: Vec::new(),
        }
    }

    pub(super) fn is_source(&self) -> bool {
        self.owner != NONE
    }

    pub(super) fn writable_fds(&self) -> Vec<i32> {
        self.transfers
            .iter()
            .filter(|transfer| !transfer.chunk.is_empty())
            .map(|transfer| transfer.writer.as_raw_fd())
            .collect()
    }

    pub(super) fn busy(&self) -> bool {
        !self.transfers.is_empty()
    }

    pub(super) fn selection(&mut self, x: &XSide, owner: Window, time: u32) -> Result<()> {
        // Reset unconditionally: toolkits reuse their owner window across distinct drags.
        self.reset(x);
        if owner == NONE || owner == x.window {
            return Ok(());
        }
        self.owner = owner;
        self.owner_time = time;
        // Map origin_window as the XDND target found outside the grabbing source's windows.
        x.connection.map_window(x.origin_window)?;
        x.connection.configure_window(
            x.origin_window,
            &smithay::reexports::x11rb::protocol::xproto::ConfigureWindowAux::new()
                .stack_mode(smithay::reexports::x11rb::protocol::xproto::StackMode::BELOW),
        )?;
        Ok(())
    }

    pub(super) fn reset(&mut self, x: &XSide) {
        if let Some(source) = self.source.take() {
            source.destroy();
        }
        for transfer in self.transfers.drain(..) {
            let _ = x.connection.destroy_window(transfer.window);
        }
        if self.owner != NONE {
            let _ = x.connection.unmap_window(x.origin_window);
        }
        self.owner = NONE;
        self.types.clear();
        self.action = None;
        self.supported = DndAction::None;
        self.dropped = false;
        self.terminal = None;
        self.finished_sent = false;
    }

    pub(super) fn message(&mut self, x: &XSide, message: &ClientMessageEvent) -> Result<bool> {
        if message.format != 32 || message.window != x.origin_window || self.owner == NONE {
            return Ok(false);
        }
        let data = message.data.as_data32();
        if data[0] != self.owner {
            return Ok(false);
        }
        if message.type_ == x.atoms.XdndEnter {
            if self.source.is_some() || self.terminal.is_some() {
                return Ok(true);
            }
            let version = data[1] >> 24;
            if !(3..=XDND_VERSION).contains(&version) {
                return Ok(true);
            }
            let atoms = if data[1] & 1 != 0 {
                x.connection
                    .get_property(
                        false,
                        self.owner,
                        x.atoms.XdndTypeList,
                        AtomEnum::ATOM,
                        0,
                        1024,
                    )?
                    .reply()?
                    .value32()
                    .map(|values| values.collect::<Vec<_>>())
                    .unwrap_or_default()
            } else {
                data[2..]
                    .iter()
                    .copied()
                    .filter(|atom| *atom != NONE)
                    .collect()
            };
            self.types.clear();
            for atom in atoms {
                let name = x.connection.get_atom_name(atom)?.reply()?.name;
                if let Ok(name) = String::from_utf8(name) {
                    // XDND MIME names, plus the conventional X text target.
                    let mime = if name == "UTF8_STRING" {
                        "text/plain;charset=utf-8".to_owned()
                    } else {
                        name
                    };
                    if mime.contains('/') && !self.types.iter().any(|(old, _)| old == &mime) {
                        self.types.push((mime, atom));
                    }
                }
            }
            if self.types.is_empty() {
                return Ok(true);
            }
            let actions = x
                .connection
                .get_property(
                    false,
                    self.owner,
                    x.atoms.XdndActionList,
                    AtomEnum::ATOM,
                    0,
                    32,
                )?
                .reply()?;
            let mut supported = DndAction::None;
            if let Some(actions) = actions.value32() {
                for action in actions {
                    supported |= x.wayland_action(action).unwrap_or(DndAction::None);
                }
            }
            // Defer Wayland source creation until XdndPosition supplies the requested action.
            self.action = None;
            self.supported = supported;
            return Ok(true);
        }
        if message.type_ == x.atoms.XdndPosition {
            if self.source.is_none() && self.terminal.is_none() && !self.types.is_empty() {
                let actions = if self.supported.is_empty() {
                    x.wayland_action(data[4]).unwrap_or(DndAction::None)
                } else {
                    self.supported
                };
                if !actions.is_empty() {
                    let source = self.manager.create_data_source(&self.handle, ());
                    for (mime, _) in &self.types {
                        source.offer(mime.clone());
                    }
                    source.set_actions(actions);
                    // Admission is scoped by the broker to this trusted
                    // bridge's own X server and its actual held implicit grab.
                    self.device
                        .start_drag(Some(&source), &self.surface, None, 0);
                    self.source = Some(source);
                }
            }
            self.status(x)?;
            return Ok(true);
        }
        if message.type_ == x.atoms.XdndDrop {
            self.dropped = true;
            self.finish_if_ready(x)?;
            return Ok(true);
        }
        if message.type_ == x.atoms.XdndLeave {
            // Do not reset on XdndLeave (pointer may only enter a local X window); selection-owner
            // loss ends the drag.
            return Ok(true);
        }
        Ok(false)
    }

    fn status(&self, x: &XSide) -> Result<()> {
        let accepted = self.terminal != Some(false) && self.action.is_some();
        self.send(
            x,
            x.atoms.XdndStatus,
            [
                x.origin_window,
                u32::from(accepted) | 2,
                0,
                0,
                if accepted {
                    self.action.unwrap_or(NONE)
                } else {
                    NONE
                },
            ],
        )
    }

    fn send(&self, x: &XSide, type_: Atom, data: [u32; 5]) -> Result<()> {
        if self.owner != NONE {
            x.connection.send_event(
                false,
                self.owner,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, self.owner, type_, data),
            )?;
        }
        Ok(())
    }

    fn finish_if_ready(&mut self, x: &XSide) -> Result<()> {
        if self.dropped && !self.finished_sent {
            if let Some(success) = self.terminal {
                self.send(
                    x,
                    x.atoms.XdndFinished,
                    [
                        x.origin_window,
                        u32::from(success),
                        if success {
                            self.action.unwrap_or(NONE)
                        } else {
                            NONE
                        },
                        0,
                        0,
                    ],
                )?;
                self.finished_sent = true;
            }
        }
        Ok(())
    }

    pub(super) fn source_event(
        &mut self,
        x: &XSide,
        source: &WlDataSource,
        event: wl_data_source::Event,
    ) -> Result<()> {
        if self.source.as_ref() != Some(source) {
            return Ok(());
        }
        match event {
            wl_data_source::Event::Action { dnd_action } => {
                self.action = dnd_action
                    .into_result()
                    .ok()
                    .filter(|a| !a.is_empty())
                    .map(|a| x.x_action(a));
                self.status(x)?;
            }
            wl_data_source::Event::Send { mime_type, fd } => self.receive(x, &mime_type, fd)?,
            wl_data_source::Event::Cancelled => {
                self.terminal = Some(false);
                for transfer in self.transfers.drain(..) {
                    let _ = x.connection.destroy_window(transfer.window);
                }
                self.action = None;
                // The source may currently be over a local X destination.
                // Retire its cached acceptance too, then keep the drag-only
                // refusing proxy above local windows until the real release.
                let pointer = x.connection.query_pointer(x.root)?.reply()?;
                if let Some(target) =
                    x.target_at(i32::from(pointer.root_x), i32::from(pointer.root_y))?
                {
                    self.send(x, x.atoms.XdndStatus, [target.logical, 2, 0, 0, NONE])?;
                }
                x.connection.configure_window(
                    x.origin_window,
                    &smithay::reexports::x11rb::protocol::xproto::ConfigureWindowAux::new()
                        .stack_mode(smithay::reexports::x11rb::protocol::xproto::StackMode::ABOVE),
                )?;
                self.status(x)?;
                self.finish_if_ready(x)?;
                if let Some(source) = self.source.take() {
                    source.destroy();
                }
            }
            wl_data_source::Event::DndFinished => {
                self.terminal = Some(true);
                self.finish_if_ready(x)?;
                if let Some(source) = self.source.take() {
                    source.destroy();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn receive(&mut self, x: &XSide, mime: &str, fd: OwnedFd) -> Result<()> {
        if self.terminal == Some(false) {
            return Ok(());
        }
        let Some((_, target)) = self.types.iter().find(|(name, _)| name == mime) else {
            return Ok(());
        };
        if x.connection
            .get_selection_owner(x.atoms.XdndSelection)?
            .reply()?
            .owner
            != self.owner
        {
            return Ok(());
        }
        let window = x.connection.generate_id()?;
        x.connection.create_window(
            0,
            window,
            x.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        if flags < 0
            || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
        {
            let _ = x.connection.destroy_window(window);
            return Err(std::io::Error::last_os_error())
                .context("make the drag recipient pipe nonblocking");
        }
        x.connection.convert_selection(
            window,
            x.atoms.XdndSelection,
            *target,
            x.atoms._SEEDDESK_DRAG_DATA,
            self.owner_time,
        )?;
        self.transfers.push(Transfer {
            window,
            target: *target,
            writer: File::from(fd),
            chunk: PrivateBytes(Vec::new()),
            offset: 0,
            property_offset: 0,
            remaining: false,
            incremental: false,
            end: false,
            deadline: SOURCE_READ.deadline(TRANSFER_TIMEOUT),
        });
        Ok(())
    }

    pub(super) fn event(&mut self, x: &XSide, event: &Event) -> Result<()> {
        match event {
            Event::SelectionNotify(notify) if notify.selection == x.atoms.XdndSelection => {
                if let Some(index) = self
                    .transfers
                    .iter()
                    .position(|t| t.window == notify.requestor && t.target == notify.target)
                {
                    if notify.property == NONE {
                        self.transfers[index].end = true;
                    } else {
                        self.read_property(x, index, true)?;
                    }
                }
            }
            Event::PropertyNotify(notify)
                if notify.atom == x.atoms._SEEDDESK_DRAG_DATA
                    && notify.state == Property::NEW_VALUE =>
            {
                if let Some(index) = self
                    .transfers
                    .iter()
                    .position(|t| t.window == notify.window && t.incremental)
                {
                    self.read_property(x, index, false)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn read_property(&mut self, x: &XSide, index: usize, initial: bool) -> Result<()> {
        let transfer = &mut self.transfers[index];
        if !transfer.chunk.is_empty() {
            return Ok(());
        }
        let reply = x
            .connection
            .get_property(
                false,
                transfer.window,
                x.atoms._SEEDDESK_DRAG_DATA,
                AtomEnum::ANY,
                transfer.property_offset,
                16 * 1024,
            )?
            .reply()?;
        let bytes = PrivateBytes(reply.value);
        if initial && reply.type_ == x.atoms.INCR {
            transfer.incremental = true;
            x.connection
                .delete_property(transfer.window, x.atoms._SEEDDESK_DRAG_DATA)?;
            return Ok(());
        }
        if reply.format != 8 {
            transfer.end = true;
            return Ok(());
        }
        transfer.remaining = reply.bytes_after != 0;
        transfer.property_offset += (bytes.len() as u32).div_ceil(4);
        transfer.chunk = bytes;
        transfer.offset = 0;
        if transfer.chunk.is_empty() {
            transfer.end = true;
        }
        Ok(())
    }

    pub(super) fn pump(&mut self, x: &XSide) -> Result<()> {
        for index in (0..self.transfers.len()).rev() {
            let transfer = &mut self.transfers[index];
            if !transfer.chunk.is_empty() {
                match transfer.writer.write(&transfer.chunk[transfer.offset..]) {
                    Ok(0) => transfer.end = true,
                    Ok(written) => {
                        transfer.offset += written;
                        transfer.deadline = SOURCE_READ.deadline(TRANSFER_TIMEOUT);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => transfer.end = true,
                }
                if transfer.offset == transfer.chunk.len() {
                    transfer.chunk = PrivateBytes(Vec::new());
                    transfer.offset = 0;
                    if transfer.remaining {
                        self.read_property(x, index, false)?;
                    } else if transfer.incremental {
                        let transfer = &mut self.transfers[index];
                        transfer.property_offset = 0;
                        x.connection
                            .delete_property(transfer.window, x.atoms._SEEDDESK_DRAG_DATA)?;
                    } else {
                        self.transfers[index].end = true;
                    }
                }
            }
            let transfer = &self.transfers[index];
            if transfer.end || SOURCE_READ.expired(transfer.deadline) {
                let transfer = self.transfers.swap_remove(index);
                x.connection.destroy_window(transfer.window)?;
            }
        }
        Ok(())
    }
}
