//! `ext_foreign_toplevel_list_v1` and `zwlr_foreign_toplevel_manager_v1`: the
//! window lists third-party taskbars, docks, switchers and time trackers read.
//!
//! Both are fed from the broker's own canonical windows, so a list shows
//! exactly the windows the desktop has: every live window whose client has
//! drawn, with its title and the application ID its client gave. The
//! wlroots list also says which window holds the keyboard, which are
//! maximized or fullscreen, which display each stands on and which window
//! each belongs to. This list omits minimization. The broker reports it
//! separately to the window's own X11 client.
//!
//! A taskbar's requests take the routes the window's own client would: being
//! activated is an activation request, the state requests are the window
//! state requests the desktop already answers, and closing asks the window's
//! client to close, exactly as a title bar's close button does. What the
//! desktop does about each remains its policy.
//!
//! Lists are offered only to connections a launch accounts for, and send
//! nothing until that launch may use [`DesktopTool::WindowList`]; one
//! refused is finished at once. Titles and application IDs are compared on
//! every pass through the loop while any list is bound — a few short strings
//! per window — rather than tracked through each shell's change notices.
use super::*;
use crate::desktop_protocol::{DesktopTool, WindowStateRequest};
use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use smithay::reexports::wayland_server::backend::ObjectId;
use wayland_desktop_tools::{desktop_tool_owner, ToolAccess};

const EXT_LIST_VERSION: u32 = 1;
const WLR_MANAGER_VERSION: u32 = 3;

#[derive(Clone, Debug)]
enum ListResource {
    Ext(ExtForeignToplevelListV1),
    Wlr(ZwlrForeignToplevelManagerV1),
}

impl ListResource {
    fn id(&self) -> ObjectId {
        match self {
            Self::Ext(list) => list.id(),
            Self::Wlr(list) => list.id(),
        }
    }

    fn alive(&self) -> bool {
        match self {
            Self::Ext(list) => list.is_alive(),
            Self::Wlr(list) => list.is_alive(),
        }
    }

    fn finish(&self) {
        match self {
            Self::Ext(list) => list.finished(),
            Self::Wlr(list) => list.finished(),
        }
    }
}

#[derive(Clone, Debug)]
enum HandleResource {
    Ext(ExtForeignToplevelHandleV1),
    Wlr(ZwlrForeignToplevelHandleV1),
}

/// What one list was last told about one window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Listed {
    title: String,
    app_id: String,
    activated: bool,
    maximized: bool,
    fullscreen: bool,
    output: Option<usize>,
    parent: Option<u64>,
}

#[derive(Debug)]
struct ListedWindow {
    window: u64,
    resource: HandleResource,
    sent: Option<Listed>,
}

#[derive(Debug)]
struct WindowList {
    resource: ListResource,
    client: Client,
    /// The launch may use window lists; until then nothing is sent.
    allowed: bool,
    /// The client asked to hear no more, or may not: nothing more is sent.
    stopped: bool,
    /// Deferred to the next loop pass because wlroots finished destroys the object, which cannot
    /// happen inside its own dispatch.
    finish_owed: bool,
    windows: Vec<ListedWindow>,
}

#[derive(Debug, Default)]
pub(super) struct WindowLists {
    lists: Vec<WindowList>,
}

/// Data of one wlroots handle: the canonical window it names.
#[derive(Clone, Copy, Debug)]
pub(super) struct ListedWindowData(pub(super) u64);

/// The global of each list protocol, offered to launched connections only.
pub(super) fn create_window_list_globals(display_handle: &DisplayHandle) {
    display_handle.create_global::<WaylandState, ExtForeignToplevelListV1, _>(EXT_LIST_VERSION, ());
    display_handle
        .create_global::<WaylandState, ZwlrForeignToplevelManagerV1, _>(WLR_MANAGER_VERSION, ());
}

impl WaylandState {
    fn bind_window_list(&mut self, client: &Client, resource: ListResource) {
        let access = self.desktop_tool_access(client, DesktopTool::WindowList);
        let allowed = access == ToolAccess::Allowed;
        let refused = access == ToolAccess::Refused;
        self.window_lists.lists.push(WindowList {
            resource,
            client: client.clone(),
            allowed,
            stopped: refused,
            finish_owed: refused,
            windows: Vec::new(),
        });
        if allowed {
            self.refresh_window_lists();
        }
    }

    /// The person answered for one launch: its waiting lists are filled, or
    /// finished.
    pub(super) fn window_lists_decided(&mut self, instance: DesktopApplicationInstance) {
        let waiting = self
            .window_lists
            .lists
            .iter()
            .filter(|list| !list.allowed)
            .filter(|list| {
                desktop_tool_owner(&list.client)
                    .is_some_and(|(owner, _)| owner.instance == instance)
            })
            .map(|list| (list.resource.id(), list.client.clone()))
            .collect::<Vec<_>>();
        for (id, client) in waiting {
            let access = self.desktop_tool_access(&client, DesktopTool::WindowList);
            let lists = &mut self.window_lists.lists;
            let Some(index) = lists.iter().position(|list| list.resource.id() == id) else {
                continue;
            };
            match access {
                ToolAccess::Allowed => lists[index].allowed = true,
                ToolAccess::Waiting => {}
                ToolAccess::Refused => {
                    lists[index].stopped = true;
                    lists[index].finish_owed = true;
                }
            }
        }
        self.refresh_window_lists();
    }

    /// What a list says about each window now, in stacking order.
    fn listed_windows(&self) -> Vec<(u64, Listed)> {
        let outputs = &self.desktop_outputs;
        self.windows
            .iter()
            .filter(|window| window.shell.alive() && window.mapped)
            .map(|window| {
                let app_id = window.shell.client_app_id();
                let app_id = if app_id.is_empty() {
                    window.application.clone().unwrap_or_default()
                } else {
                    app_id
                };
                (
                    window.id,
                    Listed {
                        title: window.shell.title(),
                        app_id,
                        activated: self.focused_window == Some(window.id),
                        maximized: window.presentation.maximized,
                        fullscreen: window.presentation.fullscreen,
                        output: output_for_window_index(window.rectangle, outputs),
                        parent: self.declared_parent(window),
                    },
                )
            })
            .collect()
    }

    pub(super) fn refresh_window_lists(&mut self) {
        if self.window_lists.lists.is_empty() {
            return;
        }
        self.window_lists.lists.retain(|list| list.resource.alive());
        for list in &mut self.window_lists.lists {
            if std::mem::take(&mut list.finish_owed) {
                list.resource.finish();
            }
        }
        self.window_lists.lists.retain(|list| list.resource.alive());
        let current = self.listed_windows();
        let outputs = self.desktop_output_globals.clone();
        let display = self.display_handle.clone();
        for list in &mut self.window_lists.lists {
            if !list.allowed || list.stopped {
                continue;
            }
            list.windows.retain(|listed| {
                let live = current.iter().any(|(id, _)| *id == listed.window);
                if !live {
                    match &listed.resource {
                        HandleResource::Ext(handle) => handle.closed(),
                        HandleResource::Wlr(handle) => handle.closed(),
                    }
                }
                live
            });
            for (window, _) in &current {
                if list.windows.iter().any(|listed| listed.window == *window) {
                    continue;
                }
                let Some(resource) = create_handle(&display, &list.client, &list.resource, *window)
                else {
                    continue;
                };
                list.windows.push(ListedWindow {
                    window: *window,
                    resource,
                    sent: None,
                });
            }
            let parents = list
                .windows
                .iter()
                .map(|listed| (listed.window, listed.resource.clone()))
                .collect::<Vec<_>>();
            for listed in &mut list.windows {
                let Some((_, now)) = current.iter().find(|(id, _)| *id == listed.window) else {
                    continue;
                };
                if listed.sent.as_ref() == Some(now) {
                    continue;
                }
                let before = listed.sent.clone().unwrap_or_default();
                let first = listed.sent.is_none();
                match &listed.resource {
                    HandleResource::Ext(handle) => {
                        if first {
                            handle.identifier(format!("seeddesk-window-{:016x}", listed.window));
                        }
                        if first || before.title != now.title {
                            handle.title(now.title.clone());
                        }
                        if first || before.app_id != now.app_id {
                            handle.app_id(now.app_id.clone());
                        }
                        handle.done();
                    }
                    HandleResource::Wlr(handle) => {
                        if first || before.title != now.title {
                            handle.title(now.title.clone());
                        }
                        if first || before.app_id != now.app_id {
                            handle.app_id(now.app_id.clone());
                        }
                        if first || before.output != now.output {
                            for (index, output) in outputs.iter().enumerate() {
                                let was = !first && before.output == Some(index);
                                let is = now.output == Some(index);
                                if was == is {
                                    continue;
                                }
                                for bound in output.client_outputs(&list.client) {
                                    if is {
                                        handle.output_enter(&bound);
                                    } else {
                                        handle.output_leave(&bound);
                                    }
                                }
                            }
                        }
                        if first
                            || before.activated != now.activated
                            || before.maximized != now.maximized
                            || before.fullscreen != now.fullscreen
                        {
                            handle.state(wlr_states(now));
                        }
                        if (first || before.parent != now.parent) && handle.version() >= 3 {
                            let parent = now.parent.and_then(|parent| {
                                parents
                                    .iter()
                                    .find_map(|(window, resource)| match resource {
                                        HandleResource::Wlr(handle) if *window == parent => {
                                            Some(handle.clone())
                                        }
                                        _ => None,
                                    })
                            });
                            if !first || parent.is_some() {
                                handle.parent(parent.as_ref());
                            }
                        }
                        handle.done();
                    }
                }
                listed.sent = Some(now.clone());
            }
        }
    }

    fn stop_window_list(&mut self, id: &ObjectId) {
        if let Some(list) = self
            .window_lists
            .lists
            .iter_mut()
            .find(|list| list.resource.id() == *id)
        {
            if !list.stopped {
                list.stopped = true;
                list.finish_owed = true;
            }
        }
    }

    fn forget_window_list(&mut self, id: &ObjectId) {
        self.window_lists
            .lists
            .retain(|list| list.resource.id() != *id);
    }

    fn forget_listed_window(&mut self, handle: &ObjectId) {
        for list in &mut self.window_lists.lists {
            list.windows.retain(|listed| match &listed.resource {
                HandleResource::Ext(resource) => resource.id() != *handle,
                HandleResource::Wlr(resource) => resource.id() != *handle,
            });
        }
    }

    /// A taskbar's request about one window, taking the route the window's
    /// own client would have. A state request is charged to the taskbar that
    /// made it, not to the window's program.
    fn window_list_request(&mut self, taskbar: ClientId, window: u64, request: WindowListRequest) {
        let Some(record) = self
            .windows
            .iter()
            .find(|record| record.id == window && record.shell.alive() && record.mapped)
        else {
            return;
        };
        info!(event = "window_list_request", window, request = ?request);
        match request {
            WindowListRequest::Activate => self.pending_client_events.push_from(
                Some(taskbar.clone()),
                DesktopEvent::WindowActivationRequested { window },
            ),
            WindowListRequest::Close => record.shell.request_close(),
            WindowListRequest::State(request) => {
                self.record_window_state_request_for(taskbar, window, request);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum WindowListRequest {
    Activate,
    Close,
    State(WindowStateRequest),
}

fn wlr_states(listed: &Listed) -> Vec<u8> {
    let mut states = Vec::new();
    let mut push = |state: zwlr_foreign_toplevel_handle_v1::State| {
        states.extend_from_slice(&(state as u32).to_ne_bytes());
    };
    if listed.maximized {
        push(zwlr_foreign_toplevel_handle_v1::State::Maximized);
    }
    if listed.activated {
        push(zwlr_foreign_toplevel_handle_v1::State::Activated);
    }
    if listed.fullscreen {
        push(zwlr_foreign_toplevel_handle_v1::State::Fullscreen);
    }
    states
}

fn create_handle(
    display: &DisplayHandle,
    client: &Client,
    list: &ListResource,
    window: u64,
) -> Option<HandleResource> {
    match list {
        ListResource::Ext(list) => {
            let handle = client
                .create_resource::<ExtForeignToplevelHandleV1, _, WaylandState>(
                    display,
                    list.version(),
                    ListedWindowData(window),
                )
                .ok()?;
            list.toplevel(&handle);
            Some(HandleResource::Ext(handle))
        }
        ListResource::Wlr(list) => {
            let handle = client
                .create_resource::<ZwlrForeignToplevelHandleV1, _, WaylandState>(
                    display,
                    list.version(),
                    ListedWindowData(window),
                )
                .ok()?;
            list.toplevel(&handle);
            Some(HandleResource::Wlr(handle))
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelListV1, ()> for WaylandState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<ExtForeignToplevelListV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let list = data_init.init(resource, ());
        state.bind_window_list(client, ListResource::Ext(list));
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        desktop_tool_owner(&client).is_some()
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtForeignToplevelListV1,
        request: ext_foreign_toplevel_list_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_foreign_toplevel_list_v1::Request::Stop => state.stop_window_list(&resource.id()),
            ext_foreign_toplevel_list_v1::Request::Destroy => {
                state.forget_window_list(&resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtForeignToplevelListV1,
        _data: &(),
    ) {
        state.forget_window_list(&resource.id());
    }
}

impl Dispatch<ExtForeignToplevelHandleV1, ListedWindowData> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtForeignToplevelHandleV1,
        request: ext_foreign_toplevel_handle_v1::Request,
        _data: &ListedWindowData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_handle_v1::Request::Destroy = request {
            state.forget_listed_window(&resource.id());
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtForeignToplevelHandleV1,
        _data: &ListedWindowData,
    ) {
        state.forget_listed_window(&resource.id());
    }
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for WaylandState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let list = data_init.init(resource, ());
        state.bind_window_list(client, ListResource::Wlr(list));
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        desktop_tool_owner(&client).is_some()
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state.stop_window_list(&resource.id());
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state.forget_window_list(&resource.id());
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ListedWindowData> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        data: &ListedWindowData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request;
        let request = match request {
            Request::Destroy => {
                state.forget_listed_window(&resource.id());
                return;
            }
            Request::Activate { .. } | Request::UnsetMinimized => WindowListRequest::Activate,
            Request::Close => WindowListRequest::Close,
            Request::SetMinimized => WindowListRequest::State(WindowStateRequest::Minimize),
            Request::SetMaximized => WindowListRequest::State(WindowStateRequest::Maximize),
            Request::UnsetMaximized => WindowListRequest::State(WindowStateRequest::Unmaximize),
            Request::SetFullscreen { .. } => {
                WindowListRequest::State(WindowStateRequest::Fullscreen)
            }
            Request::UnsetFullscreen => WindowListRequest::State(WindowStateRequest::Unfullscreen),
            // Where a taskbar drew its button is a hint for minimize
            // animations, which the desktop draws its own way.
            _ => return,
        };
        // A handle the client still holds after its list stopped names a
        // window it was allowed to see; asking about it is still a request
        // the person's chosen taskbar makes.
        state.window_list_request(client.id(), data.0, request);
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrForeignToplevelHandleV1,
        _data: &ListedWindowData,
    ) {
        state.forget_listed_window(&resource.id());
    }
}
