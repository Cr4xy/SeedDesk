//! `seeddesk_hosted_content_v1`: a window of one launch showing content that
//! belongs to another, such as a terminal tab moved to a window of another
//! terminal, whose shell stays with the launch that started it.
//!
//! What the person works in is what the window holding the keyboard shows, so
//! the checks that ask which launch that is ([`WaylandState::worked_in_launch`])
//! answer the content's launch while its window shows it. The broker takes
//! neither launch's word alone: a client of the content's launch lends it,
//! and only a client it gave the token can name it on a surface, its own.
//! Either of them going, the loan ending, or the surface naming something
//! else ends it, because nothing is remembered past the two objects.
//!
//! The content's programs then have what the window's own launch has, and
//! never more: a launch under window control brings its private clipboard to
//! the content it shows ([`WaylandState::launch_under_window_control`]).
use super::*;
pub(super) use crate::protocol_servers::hosted_content::seeddesk_hosted_content_manager_v1::SeeddeskHostedContentManagerV1 as HostedContentManager;
use crate::protocol_servers::hosted_content::{
    seeddesk_hosted_content_manager_v1,
    seeddesk_hosted_content_v1::{self, SeeddeskHostedContentV1 as HostedContentObject},
};

pub(super) const HOSTED_CONTENT_PROTOCOL_VERSION: u32 = 1;

/// How much content one launch, and all of them together, may lend. A
/// terminal lends one for each tab it gave away.
const MAX_HOSTED_CONTENTS_PER_LAUNCH: usize = 64;
const MAX_HOSTED_CONTENTS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HostedLaunch {
    pub(super) application_id: String,
    pub(super) instance: DesktopApplicationInstance,
    /// The process-tree root, by which the launch's X server is known.
    pub(super) launch_pid: u32,
}

impl HostedLaunch {
    fn of(client: &Client) -> Option<Self> {
        let identity = client.get_data::<ClientState>()?.application.as_ref()?;
        Some(Self {
            application_id: identity.application_id.clone(),
            instance: identity.instance,
            launch_pid: identity.launch_pid,
        })
    }

    pub(super) fn is(&self, application_id: &str, instance: DesktopApplicationInstance) -> bool {
        self.application_id == application_id && self.instance == instance
    }
}

#[derive(Debug)]
pub(super) struct HostedContent {
    object: HostedContentObject,
    token: String,
    owner: HostedLaunch,
    shown: Option<WlSurface>,
    /// The launch that showed it last. It holds the content until another
    /// launch shows it, whether or not it shows it at the moment.
    host: Option<HostedLaunch>,
}

impl WaylandState {
    /// The launch whose content `window` shows in place of its own, if it
    /// shows any.
    pub(super) fn hosted_launch(&self, window: u64) -> Option<&HostedLaunch> {
        if self.hosted_contents.is_empty() {
            return None;
        }
        let surface = self
            .windows
            .iter()
            .find(|record| record.id == window)?
            .surface()?;
        self.hosted_contents
            .iter()
            .find(|content| {
                content
                    .shown
                    .as_ref()
                    .is_some_and(|shown| shown.is_alive() && *shown == surface)
            })
            .map(|content| &content.owner)
    }

    /// Whether the person is working in the launch `application_id` and
    /// `instance` name: the one whose content the window holding the keyboard
    /// shows, or that window's own.
    pub(super) fn worked_in_launch(
        &self,
        application_id: &str,
        instance: DesktopApplicationInstance,
    ) -> bool {
        let Some(focus) = self.keyboard.current_focus() else {
            return false;
        };
        if let Some(hosted) = self
            .window_drawing(focus.surface())
            .and_then(|window| self.hosted_launch(window))
        {
            return hosted.is(application_id, instance);
        }
        focus
            .surface()
            .client()
            .and_then(|client| self.transfer_principal(&client))
            .is_some_and(|(application, launch)| {
                application == application_id && launch == instance
            })
    }

    /// Whether a launch under window control holds content of the launch
    /// `application_id` and `instance` name: an agent can type at it there.
    pub(super) fn hosted_under_window_control(
        &self,
        application_id: &str,
        instance: DesktopApplicationInstance,
    ) -> bool {
        self.hosted_contents.iter().any(|content| {
            content.owner.is(application_id, instance)
                && content.host.as_ref().is_some_and(|host| {
                    self.principal_under_window_control(&host.application_id, host.instance)
                })
        })
    }

    fn lend_content(&mut self, client: &Client, object: HostedContentObject) {
        let Some(owner) = HostedLaunch::of(client) else {
            return;
        };
        let lent = self
            .hosted_contents
            .iter()
            .filter(|content| content.owner == owner)
            .count();
        if lent >= MAX_HOSTED_CONTENTS_PER_LAUNCH
            || self.hosted_contents.len() >= MAX_HOSTED_CONTENTS
        {
            warn!(
                event = "hosted_content_refused",
                application_id = %owner.application_id,
                lent,
                "a launch lends too much content"
            );
            return;
        }
        let token = Uuid::new_v4().simple().to_string();
        object.token(token.clone());
        self.hosted_contents.push(HostedContent {
            object,
            token,
            owner,
            shown: None,
            host: None,
        });
    }

    fn show_content(&mut self, client: &Client, surface: &WlSurface, token: Option<&str>) {
        for content in &mut self.hosted_contents {
            if content.shown.as_ref() == Some(surface) {
                content.shown = None;
            }
        }
        // A client no launch accounts for cannot be told to be under window
        // control, so it shows nothing.
        let (Some(token), Some(host)) = (token, HostedLaunch::of(client)) else {
            return;
        };
        if let Some(content) = self
            .hosted_contents
            .iter_mut()
            .find(|content| content.token == token)
        {
            content.shown = Some(surface.clone());
            content.host = Some(host);
        }
    }
}

impl GlobalDispatch<HostedContentManager, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<HostedContentManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<HostedContentManager, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &HostedContentManager,
        request: seeddesk_hosted_content_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_hosted_content_manager_v1::Request::Lend { id } => {
                let object = data_init.init(id, ());
                state.lend_content(client, object);
            }
            seeddesk_hosted_content_manager_v1::Request::Show { surface, token } => {
                state.show_content(client, &surface, token.as_deref());
            }
            seeddesk_hosted_content_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<HostedContentObject, ()> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &HostedContentObject,
        request: seeddesk_hosted_content_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_hosted_content_v1::Request::Destroy => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &HostedContentObject, _data: &()) {
        state
            .hosted_contents
            .retain(|content| content.object != *resource);
    }
}
