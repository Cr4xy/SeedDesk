//! `ext_data_control_v1` and `zwlr_data_control_manager_v1`: the clipboard
//! for programs with no window.
//!
//! Command-line tools such as `wl-copy` and `wl-paste` — and the programs that
//! run them, such as a coding agent reading a pasted picture — never hold the
//! keyboard, so the data device, which offers the clipboard only to the
//! focused client, gives them nothing. A data-control device reads and
//! replaces the very same selection without focus. Everything behind it is
//! the clipboard every other program uses: a copy is preserved past its
//! source and offered declared conversions, X servers are told about it, and
//! a paste goes through the same recipient-aware mediation.
//!
//! Neither protocol needs focus, so any program could read every copy the
//! moment it is made, or quietly replace what the person copied. A program
//! with no window therefore reads and replaces the clipboard only while the
//! person works in its own launch: `wl-paste` run by a coding agent in the
//! terminal being typed in belongs to that terminal's launch, or, in a tab
//! moved to another terminal's window, to the launch whose content that
//! window shows ([`super::wayland_hosted_content`]), and a program running in
//! the background belongs to no launch being worked in. A
//! launch the desktop started with `clipboard_without_focus`, as it starts
//! the person's saved commands, keeps the clipboard without focus. Such a
//! program is told nothing of the clipboard: its device gets one empty
//! selection when it is made, and the current copy once the program may read
//! it.
//!
//! Both protocols are offered and behave identically. The wlroots one is what
//! distributions' clipboard tools still speak: a `wl-paste` that finds
//! neither falls back to opening a window of its own to win the keyboard,
//! which shows up as a stray window that flashes and vanishes.
//!
//! A program belonging to a launch whose window is under window control keeps
//! the private clipboard that control gives it: its data-control device is
//! inert, and a device made before control began reads and sets nothing.
//! Primary selection remains a non-goal and is not offered here either.

use super::*;
use smithay::reexports::wayland_protocols::ext::data_control::v1::server::{
    ext_data_control_manager_v1, ext_data_control_source_v1,
};
use smithay::reexports::wayland_protocols_wlr::data_control::v1::server::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::{self, ZwlrDataControlManagerV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};
use smithay::wayland::selection::{
    ext_data_control, refresh_data_control_clipboard, wlr_data_control, SelectionOffer,
};

/// A data-control device made by a program whose launch is under window
/// control. It is never registered with the seat, so it is offered nothing,
/// and a source it tries to install is cancelled at once.
pub(super) struct InertDataControlDevice;

/// The broker's side of one data-control protocol. Smithay owns each
/// protocol's mechanics; the broker adds the same three things to both.
macro_rules! data_control_protocol {
    (
        $smithay:ident, $field:ident,
        manager: $manager:ty, $manager_requests:ident, $global_data:ident, $manager_data:ident,
        device: $device:ty, $device_requests:ident, $device_data:ident,
        source: $source:ty, $source_requests:ident, $source_data:ident $(,)?
    ) => {
        impl $smithay::DataControlHandler for WaylandState {
            fn data_control_state(&self) -> &$smithay::DataControlState {
                &self.$field
            }

            fn data_control_may_observe(&self, client: &Client) -> bool {
                self.data_control_permitted(client)
            }
        }

        delegate_global_dispatch!(WaylandState: [$manager: $smithay::$global_data] => $smithay::DataControlState);

        impl Dispatch<$manager, $smithay::$manager_data> for WaylandState {
            fn request(
                state: &mut Self,
                client: &Client,
                resource: &$manager,
                request: $manager_requests::Request,
                data: &$smithay::$manager_data,
                handle: &DisplayHandle,
                data_init: &mut DataInit<'_, Self>,
            ) {
                match request {
                    $manager_requests::Request::GetDataDevice { id, .. }
                        if state.launch_under_window_control(client) =>
                    {
                        data_init.init(id, InertDataControlDevice);
                    }
                    request => <$smithay::DataControlState as Dispatch<
                        $manager,
                        $smithay::$manager_data,
                        Self,
                    >>::request(
                        state, client, resource, request, data, handle, data_init
                    ),
                }
            }
        }

        impl Dispatch<$device, InertDataControlDevice> for WaylandState {
            fn request(
                _state: &mut Self,
                _client: &Client,
                _resource: &$device,
                request: $device_requests::Request,
                _data: &InertDataControlDevice,
                _handle: &DisplayHandle,
                _data_init: &mut DataInit<'_, Self>,
            ) {
                match request {
                    $device_requests::Request::SetSelection {
                        source: Some(source),
                    }
                    | $device_requests::Request::SetPrimarySelection {
                        source: Some(source),
                    } => source.cancelled(),
                    _ => {}
                }
            }
        }

        /// As with the core data device, a new client selection is preserved
        /// right after Smithay installs it, while its source is definitely
        /// current and before its program exits.
        impl Dispatch<$device, $smithay::$device_data> for WaylandState {
            fn request(
                state: &mut Self,
                client: &Client,
                resource: &$device,
                request: $device_requests::Request,
                data: &$smithay::$device_data,
                handle: &DisplayHandle,
                data_init: &mut DataInit<'_, Self>,
            ) {
                let mut installed = None;
                match &request {
                    $device_requests::Request::SetSelection { source }
                    | $device_requests::Request::SetPrimarySelection { source }
                        if !state.data_control_permitted(client) =>
                    {
                        if let Some(source) = source {
                            source.cancelled();
                        }
                        return;
                    }
                    $device_requests::Request::SetSelection {
                        source: Some(source),
                    } => {
                        state.keep_clipboard_source_on_reset(&source.id());
                        installed = Some(source.id());
                    }
                    _ => {}
                }
                <$smithay::DataControlState as Dispatch<
                    $device,
                    $smithay::$device_data,
                    Self,
                >>::request(state, client, resource, request, data, handle, data_init);
                if let Some(source) = installed {
                    state.preserve_installed_clipboard_source(&source);
                }
            }

            fn destroyed(
                state: &mut Self,
                client: ClientId,
                resource: &$device,
                data: &$smithay::$device_data,
            ) {
                <$smithay::DataControlState as Dispatch<
                    $device,
                    $smithay::$device_data,
                    Self,
                >>::destroyed(state, client, resource, data);
            }
        }

        /// A source's offer is held to the same limits as a core data
        /// source's. The source of the current copy going away is what a data
        /// source's destruction is: the preserved copy, if any, takes its place.
        impl Dispatch<$source, $smithay::$source_data> for WaylandState {
            fn request(
                state: &mut Self,
                client: &Client,
                resource: &$source,
                request: $source_requests::Request,
                data: &$smithay::$source_data,
                handle: &DisplayHandle,
                data_init: &mut DataInit<'_, Self>,
            ) {
                if let $source_requests::Request::Offer { mime_type } = &request {
                    if !state.admit_offered_mime_type(&resource.id(), mime_type) {
                        return;
                    }
                }
                <$smithay::DataControlState as Dispatch<
                    $source,
                    $smithay::$source_data,
                    Self,
                >>::request(state, client, resource, request, data, handle, data_init);
            }

            fn destroyed(
                state: &mut Self,
                client: ClientId,
                resource: &$source,
                data: &$smithay::$source_data,
            ) {
                state.forget_offered_mime_names(&resource.id());
                <$smithay::DataControlState as Dispatch<
                    $source,
                    $smithay::$source_data,
                    Self,
                >>::destroyed(state, client, resource, data);
                if state
                    .clipboard_capture_workers
                    .backup_source()
                    .is_some_and(|held| held.id() == resource.id())
                {
                    state.clipboard_source_disappeared();
                }
            }
        }
    };
}

data_control_protocol!(
    ext_data_control, data_control,
    manager: ExtDataControlManagerV1, ext_data_control_manager_v1,
        ExtDataControlManagerGlobalData, ExtDataControlManagerUserData,
    device: ExtDataControlDeviceV1, ext_data_control_device_v1, ExtDataControlDeviceUserData,
    source: ExtDataControlSourceV1, ext_data_control_source_v1, ExtDataControlSourceUserData,
);

data_control_protocol!(
    wlr_data_control, wlr_data_control,
    manager: ZwlrDataControlManagerV1, zwlr_data_control_manager_v1,
        DataControlManagerGlobalData, DataControlManagerUserData,
    device: ZwlrDataControlDeviceV1, zwlr_data_control_device_v1, DataControlDeviceUserData,
    source: ZwlrDataControlSourceV1, zwlr_data_control_source_v1, DataControlSourceUserData,
);

impl WaylandState {
    pub(super) fn data_control_read_withheld(&self, offer: &SelectionOffer) -> bool {
        matches!(
            offer,
            SelectionOffer::ExtDataControl(_) | SelectionOffer::WlrDataControl(_)
        ) && offer
            .client()
            .is_none_or(|client| !self.data_control_permitted(&client))
    }

    /// Whether `client` may read or replace the clipboard through data
    /// control at this moment.
    ///
    /// A launch under window control keeps the private clipboard control
    /// gives it. Otherwise the program must belong to a launch: to one the
    /// desktop started with `clipboard_without_focus`, or to the launch the
    /// person is working in ([`Self::worked_in_launch`]): the one whose
    /// window holds the keyboard now, or whose content that window shows. A
    /// connection no launch of the desktop accounts for, such as a service
    /// started outside the session's programs, never qualifies.
    ///
    /// Never call this while the keyboard's focus is being changed
    /// (`focus_changed`, a keyboard grab): it reads the keyboard's focus,
    /// whose lock is held then.
    pub(super) fn data_control_permitted(&self, client: &Client) -> bool {
        if self.launch_under_window_control(client) {
            return false;
        }
        let Some(identity) = client
            .get_data::<ClientState>()
            .and_then(|state| state.application.as_ref())
        else {
            return false;
        };
        if identity.clipboard_without_focus {
            return true;
        }
        self.worked_in_launch(&identity.application_id, identity.instance)
    }

    /// Delivers the current clipboard to the X server of the launch being
    /// worked in (if stale) and to every permitted data-control client that
    /// has not yet been shown the latest copy.
    pub(super) fn deliver_clipboard(&mut self) {
        self.tell_worked_in_x_server();
        refresh_data_control_clipboard(&self.display_handle, &self.seat, |client| {
            self.data_control_permitted(client)
        });
    }
}
