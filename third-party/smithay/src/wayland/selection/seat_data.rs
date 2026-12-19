use std::collections::{HashMap, HashSet};

use wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::EVT_PRIMARY_SELECTION_SINCE;
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::protocol::wl_data_device::WlDataDevice;
use wayland_server::{Client, DisplayHandle, Resource};

use crate::utils::object_map::ObjectMap;
use crate::utils::IsAlive;

use super::device::SelectionDevice;
use super::offer::{OfferReplySource, SelectionOffer};
use super::source::SelectionSourceProvider;
use super::{SelectionHandler, SelectionTarget};

// SeedDesk patch: per-client clipboard observation record for data-control devices.
struct DataControlClient {
    client: Client,
    devices: HashSet<ObjectId>,
    shown: Option<u64>,
}

/// Seat data used to handle regular selection operations.
///
/// The data is shared across primary, data device, and data control selections.
pub(crate) struct SeatData<U: Clone + Sync + Send + 'static> {
    known_devices: ObjectMap<SelectionDevice>,
    clipboard_selection: Option<OfferReplySource<U>>,
    clipboard_selection_focus: Option<Client>,
    primary_selection: Option<OfferReplySource<U>>,
    primary_selection_focus: Option<Client>,
    // SeedDesk patch: raised whenever the clipboard selection changes so
    // data-control devices are told only while their client may observe it and
    // never sent the same selection twice.
    clipboard_change: u64,
    data_control_clients: HashMap<ClientId, DataControlClient>,
}

impl<U: Clone + Send + Sync + 'static> SeatData<U> {
    /// Create a new [`SeatData`] with empty selections and without focusing any client.
    pub fn new() -> Self {
        Default::default()
    }

    #[cfg(test)]
    pub fn device_count(&self) -> usize {
        self.known_devices.len()
    }

    pub fn remove_device(&mut self, id: &ObjectId) {
        self.known_devices.remove(id);
    }

    /// Register a new [SelectionDevice] into [SeatData].
    pub fn add_device(&mut self, device: SelectionDevice) {
        self.known_devices.insert(device.id(), device);
    }

    // SeedDesk patch: keyed per-client tracking for data-control devices.
    fn clipboard_source_is_dead(&self) -> bool {
        matches!(
            self.clipboard_selection.as_ref(),
            Some(OfferReplySource::Client(source)) if !source.alive()
        )
    }

    // SeedDesk patch: show the current clipboard selection to every
    // data-control device of `client`, clearing a dead client source first.
    pub(crate) fn show_clipboard<D>(&mut self, dh: &DisplayHandle, client: &ClientId)
    where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        if self.clipboard_source_is_dead() {
            self.send_selection::<D>(dh, SelectionTarget::Clipboard, None, false);
        }
        let Some(entry) = self.data_control_clients.get_mut(client) else {
            return;
        };
        entry.shown = Some(self.clipboard_change);
        let devices: Vec<SelectionDevice> = entry
            .devices
            .iter()
            .filter_map(|id| self.known_devices.get(id).cloned())
            .collect();
        for device in &devices {
            self.send_selection::<D>(dh, SelectionTarget::Clipboard, Some(device), true);
        }
    }

    // SeedDesk patch: register a data-control device and send either the
    // current clipboard (when its client may observe it) or one empty initial
    // selection (when it may not).
    pub(crate) fn add_data_control_device<D>(
        &mut self,
        dh: &DisplayHandle,
        device: SelectionDevice,
        client: &Client,
        may_observe: bool,
    ) where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        let device_id = device.id();
        let client_id = client.id();
        self.known_devices.insert(device_id.clone(), device.clone());
        let entry = self
            .data_control_clients
            .entry(client_id.clone())
            .or_insert_with(|| DataControlClient {
                client: client.clone(),
                devices: HashSet::new(),
                shown: None,
            });
        entry.devices.insert(device_id);
        if !may_observe {
            entry.shown = None;
            device.unset_selection();
            return;
        }
        if entry.shown == Some(self.clipboard_change) && !self.clipboard_source_is_dead() {
            self.send_selection::<D>(dh, SelectionTarget::Clipboard, Some(&device), true);
        } else {
            self.show_clipboard::<D>(dh, &client_id);
        }
    }

    // SeedDesk patch: remove a data-control device from both the seat map and
    // its client's observation record.
    pub(crate) fn remove_data_control_device(&mut self, id: &ObjectId, client: &ClientId) {
        self.known_devices.remove(id);
        if let Some(entry) = self.data_control_clients.get_mut(client) {
            entry.devices.remove(id);
            if entry.devices.is_empty() {
                self.data_control_clients.remove(client);
            }
        }
    }

    // SeedDesk patch: clients holding data-control devices that have not yet
    // been shown the latest clipboard change.
    pub(crate) fn stale_data_control_clients(&self) -> Vec<Client> {
        self.data_control_clients
            .values()
            .filter(|entry| entry.shown != Some(self.clipboard_change))
            .map(|entry| entry.client.clone())
            .collect()
    }

    /// Get the iterator over [`WlDataDevice`]. Mostly used for the drag and drop handling.
    pub fn known_data_devices(&self) -> impl Iterator<Item = &WlDataDevice> {
        self.known_devices.values().filter_map(|device| match device {
            SelectionDevice::DataDevice(device) => Some(device),
            _ => None,
        })
    }

    /// Change focus for the clipboard selection to `new_focus` client. Providing `None` will
    /// remove the focus.
    ///
    /// If the focus is different from the existing focus, the current selection will be offered to the client.
    pub fn set_clipboard_focus<D>(&mut self, dh: &DisplayHandle, new_focus: Option<Client>)
    where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        if self.clipboard_selection_focus != new_focus {
            self.clipboard_selection_focus = new_focus;
            self.send_selection::<D>(dh, SelectionTarget::Clipboard, None, false)
        }
    }

    /// Set the clipboard selection to the `new_selection`, providing `None` will clear the
    /// selection.
    pub fn set_clipboard_selection<D>(
        &mut self,
        dh: &DisplayHandle,
        new_selection: Option<OfferReplySource<U>>,
    ) where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        if let Some(OfferReplySource::Client(source)) = self.clipboard_selection.as_ref() {
            match new_selection.as_ref() {
                Some(OfferReplySource::Client(new_source)) if new_source == source => (),
                _ => source.cancel(),
            }
        }
        self.clipboard_selection = new_selection;
        // SeedDesk patch: clipboard updates reach data-control devices only
        // through `refresh_data_control_clipboard`, never by unconditional broadcast.
        self.clipboard_change = self.clipboard_change.wrapping_add(1);
        self.send_selection::<D>(dh, SelectionTarget::Clipboard, None, false)
    }

    /// Route a current client's offer through the compositor without revoking
    /// its source. The caller retains the original source and must forward its
    /// natural types, honor clear/replacement, and retire the proxy on death.
    /// Checking exact source identity makes a stale capture unable to proxy a
    /// newer copy. This generic source-preserving operation merits an upstream report.
    pub fn proxy_clipboard_selection<D>(
        &mut self,
        dh: &DisplayHandle,
        expected: &SelectionSourceProvider,
        selection: OfferReplySource<U>,
    ) -> bool
    where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        if !matches!(self.clipboard_selection.as_ref(), Some(OfferReplySource::Client(source)) if source == expected && source.alive())
        {
            return false;
        }
        self.clipboard_selection = Some(selection);
        // SeedDesk patch: clipboard updates reach data-control devices only
        // through `refresh_data_control_clipboard`, never by unconditional broadcast.
        self.clipboard_change = self.clipboard_change.wrapping_add(1);
        self.send_selection::<D>(dh, SelectionTarget::Clipboard, None, false);
        true
    }

    /// Change focus for the primary selection to `new_focus` client. Providing `None` will
    /// remove the focus.
    ///
    /// If the focus is different from the existing focus, the current selection will be offered to the client.
    pub fn set_primary_focus<D>(&mut self, dh: &DisplayHandle, new_focus: Option<Client>)
    where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        if self.primary_selection_focus != new_focus {
            self.primary_selection_focus = new_focus;
            self.send_selection::<D>(dh, SelectionTarget::Primary, None, false)
        }
    }

    /// Set the primary selection to the `new_selection`, providing `None` will clear the
    /// selection.
    pub fn set_primary_selection<D>(&mut self, dh: &DisplayHandle, new_selection: Option<OfferReplySource<U>>)
    where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        if let Some(OfferReplySource::Client(source)) = self.primary_selection.as_ref() {
            match new_selection.as_ref() {
                Some(OfferReplySource::Client(new_source)) if new_source == source => (),
                _ => source.cancel(),
            }
        }
        self.primary_selection = new_selection;
        self.send_selection::<D>(dh, SelectionTarget::Primary, None, true)
    }

    /// Get the current selection which will be used as a clipboard selection.
    pub fn get_clipboard_selection(&self) -> Option<&OfferReplySource<U>> {
        self.clipboard_selection.as_ref()
    }

    /// Get the current selection which will be used as a primary selection.
    pub fn get_primary_selection(&self) -> Option<&OfferReplySource<U>> {
        self.primary_selection.as_ref()
    }

    /// Send selection for the given [`SelectionTarget`]. Primary selection
    /// updates reach data-control devices when set or when their source dies;
    /// clipboard updates reach data-control devices only when explicitly
    /// delivered to permitted clients via [`super::refresh_data_control_clipboard`]
    /// or [`Self::add_data_control_device`].
    ///
    /// The `restrict_to` option ensures that the selection is only sent to the specified device,
    /// however, when the previous selection source provider dies, it re-broadcasts the state
    /// (updating data-control devices only for the primary selection).
    ///
    /// `update_data_control` checks whether data-control devices should be updated.
    pub fn send_selection<D>(
        &mut self,
        dh: &DisplayHandle,
        ty: SelectionTarget,
        mut restrict_to: Option<&SelectionDevice>,
        mut update_data_control: bool,
    ) where
        D: SelectionHandler<SelectionUserData = U> + 'static,
    {
        let (client, selection) = match ty {
            SelectionTarget::Primary => (self.primary_selection_focus.as_ref(), &mut self.primary_selection),
            SelectionTarget::Clipboard => (
                self.clipboard_selection_focus.as_ref(),
                &mut self.clipboard_selection,
            ),
        };

        // Clear selection if it's no longer alive.
        if selection.as_ref().is_some_and(|selection| {
            if let OfferReplySource::Client(source) = selection {
                !source.alive()
            } else {
                false
            }
        }) {
            // SeedDesk patch: trigger data-control reload directly only for
            // primary selection; clipboard clears raise `clipboard_change` for
            // `refresh_data_control_clipboard`.
            update_data_control = ty == SelectionTarget::Primary;
            *selection = None;
            if ty == SelectionTarget::Clipboard {
                self.clipboard_change = self.clipboard_change.wrapping_add(1);
            }

            // NOTE when selection provider dies, we need to refresh the state in each data device.
            restrict_to = None;
        }

        // SeedDesk patch: a device created by a client receives the current
        // selection alone. Looking it up by id, rather than filtering every
        // device of the seat, keeps creating N devices linear.
        let devices: Box<dyn Iterator<Item = &SelectionDevice>> = match restrict_to {
            Some(device) => Box::new(
                self.known_devices
                    .get(&device.id())
                    .filter(|&known| known == device)
                    .into_iter(),
            ),
            None => Box::new(self.known_devices.values()),
        };
        for device in devices.filter(|&device| match device {
                // NOTE: filter by actual type here to not get a missmpatches when using selections
                // later on.
                SelectionDevice::DataDevice(_) => ty == SelectionTarget::Clipboard,
                SelectionDevice::Primary(_) => ty == SelectionTarget::Primary,
                SelectionDevice::WlrDataControl(data_control) => {
                    // Primary selection is available for data control only since v2.
                    update_data_control
                        && (data_control.version() >= EVT_PRIMARY_SELECTION_SINCE
                            || ty != SelectionTarget::Primary)
                }
                SelectionDevice::ExtDataControl(_) => update_data_control,
            })
        {
            // Data control doesn't require focus and should always get selection updates, unless
            // it was requested not to update them.
            if !matches!(
                device,
                SelectionDevice::WlrDataControl(_) | SelectionDevice::ExtDataControl(_)
            ) && dh
                .get_client(device.id())
                .map(|c| Some(&c) != client)
                .unwrap_or(true)
            {
                continue;
            }

            match (&*selection, ty) {
                (None, SelectionTarget::Primary) => {
                    device.unset_primary_selection();
                    continue;
                }
                (None, SelectionTarget::Clipboard) => {
                    device.unset_selection();
                    continue;
                }
                (Some(ref selection), _) => {
                    // DataControl devices is the client itself, however other devices use
                    // the currently focused one as a client.
                    let client_id = match device {
                        SelectionDevice::WlrDataControl(device) => {
                            dh.get_client(device.id()).ok().map(|c| c.id())
                        }
                        SelectionDevice::ExtDataControl(device) => {
                            dh.get_client(device.id()).ok().map(|c| c.id())
                        }
                        _ => client.map(|c| c.id()),
                    };

                    let client_id = match client_id {
                        Some(client_id) => client_id,
                        None => continue,
                    };

                    let offer = SelectionOffer::new::<D>(dh, device, client_id, selection.clone(), ty);

                    device.offer(&offer);

                    for mime_type in selection.mime_types() {
                        offer.offer(mime_type);
                    }

                    match ty {
                        SelectionTarget::Primary => device.primary_selection(&offer),
                        SelectionTarget::Clipboard => device.selection(&offer),
                    }
                }
            };
        }
    }
}

impl<U: Clone + Send + Sync + 'static> Default for SeatData<U> {
    fn default() -> Self {
        Self {
            known_devices: ObjectMap::default(),
            clipboard_selection: None,
            clipboard_selection_focus: None,
            primary_selection: None,
            primary_selection_focus: None,
            clipboard_change: 0,
            data_control_clients: HashMap::new(),
        }
    }
}
