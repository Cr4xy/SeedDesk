//! Who may use the third-party desktop tools: window lists, panels and
//! overlays, and screen copy.
//!
//! Each of them hands a program something no ordinary window has — the titles
//! of every other window, a surface over the windows, the pixels of the
//! screen — so none is given to a connection the broker cannot attribute to a
//! launch. A launch the desktop started with `desktop_tools` (the person's
//! saved commands and Startup Applications) uses them at once. Any other
//! launch asks: the first time one of its programs reaches for a tool, a
//! [`DesktopToolRequest`] is published for the generation to put to the
//! person, and the program waits — its panel unconfigured, its window list
//! empty, its copy unfinished — until the answer arrives through
//! [`DesktopAction::AnswerDesktopTool`]. The answer holds for that tool until
//! the launch ends; a refused launch is not asked again.
//!
//! Screen copy is also reported while it happens: a connection that has
//! copied the screen and is still connected is a [`ScreenCopier`], which the
//! generation shows with its other sharing indicators and may stop. Stopping
//! one stops the program behind it, not just that connection: every copier
//! of its launch ends, and the launch copies nothing more until the person
//! allows it again — it asks afresh, even when it was started with
//! `desktop_tools`. Locking stops every copier's connection, and nothing is
//! copied while an exclusive scene stands.
use super::*;
use crate::desktop_protocol::{
    DesktopTool, DesktopToolOwner, DesktopToolRequest, DesktopToolState, ScreenCopier,
    MAX_DESKTOP_TOOL_REQUESTS, MAX_SCREEN_COPIERS,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToolAccess {
    Allowed,
    /// The person has been asked and has not answered.
    Waiting,
    Refused,
}

#[derive(Debug, Default)]
pub(super) struct DesktopTools {
    next_request: u64,
    requests: Vec<DesktopToolRequest>,
    allowed: BTreeSet<(DesktopApplicationInstance, DesktopTool)>,
    refused: BTreeSet<(DesktopApplicationInstance, DesktopTool)>,
    copiers: Vec<(ClientId, ScreenCopier)>,
    /// Connections whose copying was stopped. They copy nothing more.
    stopped: BTreeSet<u64>,
    /// Launches whose copying the person stopped. Screen copy is no longer
    /// theirs by `desktop_tools` or an earlier answer: they ask again.
    withdrawn: BTreeSet<DesktopApplicationInstance>,
    /// Whether the generation has something new to read here.
    pub(super) changed: bool,
}

impl DesktopTools {
    pub(super) fn state(&self) -> DesktopToolState {
        DesktopToolState {
            requests: self.requests.clone(),
            copiers: self
                .copiers
                .iter()
                .map(|(_, copier)| copier.clone())
                .collect(),
        }
    }
}

/// The launch a connection belongs to and whether it was started with
/// `desktop_tools`, or `None` for a connection no launch accounts for.
pub(super) fn desktop_tool_owner(client: &Client) -> Option<(DesktopToolOwner, bool)> {
    let identity = client
        .get_data::<ClientState>()
        .and_then(|state| state.application.as_ref())?;
    Some((
        DesktopToolOwner {
            application_id: identity.application_id.clone(),
            instance: identity.instance,
            launch_context: identity.launch_context,
        },
        identity.desktop_tools,
    ))
}

impl WaylandState {
    /// Whether `client` may use `tool` now. A launch that has not been asked
    /// is asked here, and waits.
    pub(super) fn desktop_tool_access(&mut self, client: &Client, tool: DesktopTool) -> ToolAccess {
        if self.launch_under_window_control(client) {
            return ToolAccess::Refused;
        }
        let Some((owner, preapproved)) = desktop_tool_owner(client) else {
            return ToolAccess::Refused;
        };
        if tool == DesktopTool::ScreenCopy {
            let connection = self.connection_identity(client.id());
            if self.desktop_tools.stopped.contains(&connection) {
                return ToolAccess::Refused;
            }
        }
        let tools = &mut self.desktop_tools;
        let withdrawn =
            tool == DesktopTool::ScreenCopy && tools.withdrawn.contains(&owner.instance);
        if preapproved && !withdrawn {
            return ToolAccess::Allowed;
        }
        let key = (owner.instance, tool);
        if tools.allowed.contains(&key) {
            return ToolAccess::Allowed;
        }
        if tools.refused.contains(&key) {
            return ToolAccess::Refused;
        }
        if tools
            .requests
            .iter()
            .any(|request| request.owner.instance == owner.instance && request.tool == tool)
        {
            return ToolAccess::Waiting;
        }
        // A swarm of launches asking at once is refused rather than queued
        // without bound; an ordinary desktop never comes close.
        if tools.requests.len() >= MAX_DESKTOP_TOOL_REQUESTS {
            return ToolAccess::Refused;
        }
        tools.next_request = tools.next_request.saturating_add(1).max(1);
        let id = tools.next_request;
        info!(
            event = "desktop_tool_requested",
            request = id,
            tool = ?tool,
            application_id = %owner.application_id
        );
        tools.requests.push(DesktopToolRequest { id, tool, owner });
        tools.changed = true;
        ToolAccess::Waiting
    }

    /// The generation's answer to one question. Every program of that launch
    /// waiting on the tool is told at once.
    pub(super) fn answer_desktop_tool(&mut self, request: u64, allow: bool) {
        let tools = &mut self.desktop_tools;
        let Some(index) = tools.requests.iter().position(|asked| asked.id == request) else {
            return;
        };
        let asked = tools.requests.remove(index);
        let key = (asked.owner.instance, asked.tool);
        if allow {
            tools.allowed.insert(key);
        } else {
            tools.refused.insert(key);
        }
        tools.changed = true;
        info!(
            event = "desktop_tool_answered",
            request,
            tool = ?asked.tool,
            allow
        );
        self.desktop_tool_decided(asked.owner.instance, asked.tool);
    }

    fn desktop_tool_decided(&mut self, instance: DesktopApplicationInstance, tool: DesktopTool) {
        match tool {
            DesktopTool::WindowList => self.window_lists_decided(instance),
            DesktopTool::Overlay => self.layer_surfaces_decided(instance),
            DesktopTool::ScreenCopy => self.screen_copies_decided(instance),
        }
    }

    /// A launch ended: its questions are withdrawn and its answers forgotten,
    /// so a later launch of the same program is asked afresh.
    pub(super) fn desktop_tool_launch_ended(&mut self, instance: DesktopApplicationInstance) {
        let tools = &mut self.desktop_tools;
        let before = tools.requests.len();
        tools
            .requests
            .retain(|request| request.owner.instance != instance);
        tools.allowed.retain(|(owner, _)| *owner != instance);
        tools.refused.retain(|(owner, _)| *owner != instance);
        tools.withdrawn.remove(&instance);
        if tools.requests.len() != before {
            tools.changed = true;
        }
    }

    /// Records that `client` copied the screen, so it is shown as copying
    /// until it disconnects or is stopped.
    pub(super) fn note_screen_copier(&mut self, client: &Client) {
        let Some((owner, _)) = desktop_tool_owner(client) else {
            return;
        };
        if self
            .desktop_tools
            .copiers
            .iter()
            .any(|(id, _)| *id == client.id())
        {
            return;
        }
        let connection = self.connection_identity(client.id());
        let tools = &mut self.desktop_tools;
        if tools.copiers.len() >= MAX_SCREEN_COPIERS {
            return;
        }
        tools.copiers.push((
            client.id(),
            ScreenCopier {
                id: connection,
                owner,
            },
        ));
        tools.changed = true;
    }

    pub(super) fn is_screen_copier(&self, client: &ClientId) -> bool {
        self.desktop_tools
            .copiers
            .iter()
            .any(|(copier, _)| copier == client)
    }

    pub(super) fn prune_screen_copiers(&mut self) {
        let backend = self.display_handle.backend_handle();
        let tools = &mut self.desktop_tools;
        let before = tools.copiers.len();
        tools
            .copiers
            .retain(|(client, _)| backend.get_client_data(client.clone()).is_ok());
        if tools.copiers.len() != before {
            tools.changed = true;
        }
    }

    /// The person stopped one copier: the program behind it stops. Every
    /// copier of its launch stops copying, and the launch copies nothing more
    /// until the person allows it again; its next copy asks.
    pub(super) fn stop_screen_copy(&mut self, copier: u64) {
        let tools = &mut self.desktop_tools;
        let Some(instance) = tools
            .copiers
            .iter()
            .find(|(_, held)| held.id == copier)
            .map(|(_, held)| held.owner.instance)
        else {
            return;
        };
        tools.withdrawn.insert(instance);
        tools.allowed.remove(&(instance, DesktopTool::ScreenCopy));
        let mut ended = Vec::new();
        tools.copiers.retain(|(client, held)| {
            let of_launch = held.owner.instance == instance;
            if of_launch {
                ended.push(client.clone());
            }
            !of_launch
        });
        tools.changed = true;
        info!(
            event = "screen_copy_stopped",
            copier,
            launch_copiers = ended.len()
        );
        for client in ended {
            self.fail_screen_copies_of(&client);
        }
    }

    /// Stops every copier's connection, as locking the screen does. Each
    /// connection copies nothing more; its program may reconnect.
    pub(super) fn stop_all_screen_copies(&mut self) {
        let copiers = std::mem::take(&mut self.desktop_tools.copiers);
        if copiers.is_empty() {
            return;
        }
        self.desktop_tools.changed = true;
        for (client, copier) in copiers {
            self.desktop_tools.stopped.insert(copier.id);
            info!(event = "screen_copy_stopped", copier = copier.id);
            self.fail_screen_copies_of(&client);
        }
    }

    /// The opaque identity of one live connection, the one its windows carry
    /// as [`DesktopWindow::client_connection`].
    pub(super) fn connection_identity(&mut self, client: ClientId) -> u64 {
        if let Some(&identity) = self.client_connections.get(&client) {
            return identity;
        }
        let identity = self.next_client_connection;
        self.next_client_connection = self.next_client_connection.saturating_add(1);
        self.client_connections.insert(client, identity);
        identity
    }
}
