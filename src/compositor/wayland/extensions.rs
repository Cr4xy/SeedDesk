use super::*;
use crate::desktop_protocol::ActivationTokenTarget;

/// Store the broker surface ID on user data because the Wayland destruction callback receives an
/// inert wrapper whose own identity can no longer be resolved.
#[derive(Debug)]
struct InlayData {
    id: u64,
}

/// User data on a standard xdg-foreign export. The random handle is public to
/// the exporting client but remains content-free broker state.
#[derive(Debug)]
struct ExportedParentData {
    handle: String,
}

/// Process-wide fail-closed cap preventing never-mapped toplevels from creating unbounded broker
/// state; sized well above the maximum desktop while the per-window limit enforces the API bound.
const MAX_EXPORTED_PARENT_HANDLES: usize = 256;

impl WaylandState {
    /// Session protection retires local shell grants even if the same worker
    /// later unlocks before their ordinary expiry.
    pub(super) fn revoke_desktop_interaction_grants(&mut self) {
        let revoked = self
            .activation_grants
            .iter()
            .filter(|grant| {
                matches!(
                    grant.source,
                    ActivationGrantSource::DesktopInteraction { .. }
                )
            })
            .map(|grant| grant.token.clone())
            .collect::<Vec<_>>();
        self.activation_grants.retain(|grant| {
            !matches!(
                grant.source,
                ActivationGrantSource::DesktopInteraction { .. }
            )
        });
        for token in revoked {
            self.xdg_activation.remove_token(&token);
        }
    }

    /// xdg-foreign v2 has no server revocation event; removing the lookup before the role
    /// disappears makes existing handles inert while allowing the client to destroy the protocol
    /// object.
    pub(super) fn revoke_exported_parent_surface(&mut self, surface: &WlSurface) {
        let removed = self
            .exported_parent_handles
            .iter()
            .filter(|export| export.surface == *surface)
            .map(|export| export.object.id())
            .collect::<Vec<_>>();
        if removed.is_empty() {
            return;
        }
        self.invalidate_imported_parents(&removed);
        self.exported_parent_handles
            .retain(|export| !removed.contains(&export.object.id()));
        self.windows_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
    }
}

impl GlobalDispatch<ZxdgExporterV2, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgExporterV2>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgExporterV2, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZxdgExporterV2,
        request: zxdg_exporter_v2::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zxdg_exporter_v2::Request::ExportToplevel { id, surface } => {
                // Toolkits often export a parent after assigning `xdg_toplevel` but before
                // attaching its first buffer; validate the role now so the retained surface exposes
                // the handle once mapped.
                let is_toplevel = state.live_toplevel(&surface).is_some();
                let per_surface = state
                    .exported_parent_handles
                    .iter()
                    .filter(|export| export.surface == surface)
                    .count();
                if !is_toplevel
                    || per_surface >= MAX_WINDOW_PARENT_HANDLES
                    || state.exported_parent_handles.len() >= MAX_EXPORTED_PARENT_HANDLES
                {
                    // xdg-foreign defines only `InvalidSurface`; fail over-cap exports with it
                    // rather than issuing a token the desktop will silently reject.
                    resource.post_error(
                        zxdg_exporter_v2::Error::InvalidSurface,
                        if is_toplevel {
                            "this toplevel has too many live exported handles"
                        } else {
                            "only an xdg toplevel can be exported"
                        },
                    );
                    return;
                }
                let handle = Uuid::new_v4().simple().to_string();
                let object = data_init.init(
                    id,
                    ExportedParentData {
                        handle: handle.clone(),
                    },
                );
                object.handle(handle.clone());
                state.exported_parent_handles.push(ExportedParentHandle {
                    object,
                    surface,
                    handle,
                });
                state.windows_changed = true;
                state.state_revision = state.state_revision.saturating_add(1);
            }
            zxdg_exporter_v2::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZxdgExportedV2, ExportedParentData> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZxdgExportedV2,
        _request: zxdg_exported_v2::Request,
        _data: &ExportedParentData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZxdgExportedV2,
        data: &ExportedParentData,
    ) {
        state.invalidate_imported_parents(&[resource.id()]);
        let before = state.exported_parent_handles.len();
        state
            .exported_parent_handles
            .retain(|export| export.object.id() != resource.id() || export.handle != data.handle);
        if state.exported_parent_handles.len() != before {
            state.windows_changed = true;
            state.state_revision = state.state_revision.saturating_add(1);
        }
    }
}

impl GlobalDispatch<SeeddeskShellV1, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<SeeddeskShellV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<SeeddeskShellV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &SeeddeskShellV1,
        request: seeddesk_shell_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_shell_v1::Request::GetInlay { id, surface, role } => {
                // Wayland requires every accepted `new_id` to initialize an object; initialize
                // before validation so a refused offer stays inert without breaking the client's
                // other surfaces.
                let inlay_id = state.next_inlay_id;
                state.next_inlay_id = state.next_inlay_id.saturating_add(1);
                let inlay = data_init.init(id, InlayData { id: inlay_id });
                if !valid_inlay_role(&role) {
                    warn!(
                        event = "shell_inlay_rejected",
                        reason = "invalid_role",
                        "an inlay role must be 1 to 64 identifier bytes; keeping the client connected"
                    );
                    return;
                }
                // Panels are inlay records too, bounded on their own, so they
                // never take an offered surface's place.
                if state
                    .inlays
                    .iter()
                    .filter(|inlay| inlay.layer.is_none())
                    .count()
                    >= MAX_INLAYS
                {
                    warn!(
                        event = "shell_inlay_rejected",
                        reason = "too_many",
                        maximum = MAX_INLAYS,
                        "the desktop cannot adopt another inlay; keeping the client connected"
                    );
                    return;
                }
                if compositor::give_role(&surface, INLAY_SURFACE_ROLE).is_err() {
                    warn!(
                        event = "shell_inlay_rejected",
                        reason = "surface_role",
                        "the offered surface already has a role; keeping the client connected"
                    );
                    return;
                }
                state.adopt_inlay(inlay_id, inlay, surface, role);
            }
            seeddesk_shell_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<SeeddeskInlayV1, InlayData> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &SeeddeskInlayV1,
        _request: seeddesk_inlay_v1::Request,
        _data: &InlayData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // The only request is the destructor, and the broker answers that
        // where a client's disconnection also arrives.
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &SeeddeskInlayV1,
        data: &InlayData,
    ) {
        state.forget_inlay(data.id);
    }
}

delegate_compositor!(WaylandState);
delegate_pointer_constraints!(WaylandState);
delegate_pointer_gestures!(WaylandState);
delegate_relative_pointer!(WaylandState);
delegate_global_dispatch!(WaylandState: [WlDataDeviceManager: ()] => DataDeviceState);
delegate_dmabuf!(WaylandState);
delegate_drm_syncobj!(WaylandState);
delegate_shm!(WaylandState);
delegate_output!(WaylandState);
delegate_viewporter!(WaylandState);
delegate_fractional_scale!(WaylandState);
delegate_idle_inhibit!(WaylandState);
delegate_content_type!(WaylandState);
delegate_presentation!(WaylandState);

delegate_xdg_decoration!(WaylandState);
delegate_xdg_activation!(WaylandState);
delegate_xwayland_shell!(WaylandState);

/// The broker echoes the client's requested decoration mode (defaulting to `ClientSide` if
/// unspecified); whether to draw a title bar when the client declines is generation policy via
/// [`WindowPresentation::frame`](crate::desktop_protocol::WindowPresentation).
impl XdgDecorationHandler for WaylandState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.declare_decoration(&toplevel, DecorationMode::ClientSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        // A mode this build of the protocol does not know is not a mode the
        // broker can carry out, and answering it with something else would
        // leave the client believing it was granted. It is told the default.
        let mode = match mode {
            DecorationMode::ServerSide => DecorationMode::ServerSide,
            _ => DecorationMode::ClientSide,
        };
        self.declare_decoration(&toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.declare_decoration(&toplevel, DecorationMode::ClientSide);
    }
}

// seeddesk-window-menu-v1: broker authenticates the surface-to-client mapping and forwards menu
// declarations/activations, while generation policy decides display, order, and activation.

pub(super) const WINDOW_MENU_PROTOCOL_VERSION: u32 = 1;

/// Double-buffered menu entries (`staged` vs `committed`) so rebuilding entries never exposes a
/// partially rewritten menu to the desktop before commit.
#[derive(Debug, Default)]
pub(super) struct WindowMenuEntries {
    staged: Vec<WindowMenuEntry>,
    pub(super) committed: Vec<WindowMenuEntry>,
    /// One request made the current staged transaction invalid. Everything
    /// until its next clear is ignored, and commit discards it as a unit, so
    /// rejecting bad application data can never expose a partial menu.
    invalid: bool,
}

#[derive(Debug)]
pub(super) struct WindowMenuData {
    pub(super) surface: WlSurface,
    pub(super) entries: Mutex<WindowMenuEntries>,
    /// False for a refused duplicate object. Wayland `new_id` requests must
    /// still initialize their object even when application-level validation
    /// rejects them; an inert object lets the client destroy it normally.
    active: bool,
}

/// The physical control one press was made with, so that the end of that same
/// gesture can be told apart from every other release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhysicalGesture {
    /// A pointer button, by its evdev code.
    PointerButton(u32),
    /// A keyboard key, by its XKB keycode.
    Key(u32),
}

/// How long a press is evidence that a person meant to act on its surface,
/// measured from the end of its gesture: the release of the same button or
/// key on the same surface, or the press itself where no such release came.
pub(super) const USER_INTENT_EVIDENCE_TTL_MILLIS: u64 = 5_000;
const MAX_RECENT_USER_INTENTS: usize = 32;

/// Physical input evidence authorizing focus/activation; TTL (`USER_INTENT_EVIDENCE_TTL_MILLIS`)
/// runs from release of the same control on the same surface (else from press) while staying bound
/// to the press serial, surface, and client.
#[derive(Clone, Debug)]
pub(super) struct PhysicalUserIntent {
    serial: u32,
    surface: WlSurface,
    observed_at: Instant,
    /// Control currently held for this press; `None` after release, if a newer press of the same
    /// control supersedes it, or for remote/non-physical input.
    held: Option<PhysicalGesture>,
    /// When the same button or key was released on the same surface.
    released_at: Option<Instant>,
    activation_consumed: bool,
    /// Tracked separately from `activation_consumed` so a file opener trying a system handler then
    /// SeedDesk's fallback on one click can consume each bridge at most once.
    service_activation_consumed: bool,
    pub(super) remote: Option<service_window_access::RemoteInputOrigin>,
}

impl PhysicalUserIntent {
    fn last_physical_moment(&self) -> Instant {
        self.released_at.unwrap_or(self.observed_at)
    }

    fn is_fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_physical_moment())
            <= Duration::from_millis(USER_INTENT_EVIDENCE_TTL_MILLIS)
    }

    /// Whether this press is worth keeping at `now`: it is still evidence, or
    /// its gesture is still held and its release may yet make it evidence
    /// again. A held press is not evidence merely for being held.
    fn is_retained(&self, now: Instant) -> bool {
        self.is_fresh(now) || self.held.is_some()
    }
}

/// Deliberately shorter than slow process startups: desktop launches stay trusted via
/// `WindowArrival`, while this token only transfers immediate intent to an existing instance or
/// surface.
pub(super) const XDG_ACTIVATION_TOKEN_TTL: Duration = Duration::from_secs(5);
pub(super) const MAX_XDG_ACTIVATION_TOKENS: usize = 64;
/// Smithay-generated protocol tokens are 32 ASCII bytes. Keep direct bridge
/// inputs bounded too: X11 properties are client-controlled and must not make
/// rejection allocate an arbitrarily large token string.
pub(super) const MAX_XDG_ACTIVATION_TOKEN_BYTES: usize = 512;

fn valid_activation_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_XDG_ACTIVATION_TOKEN_BYTES
        && !token.chars().any(char::is_control)
}

/// Birth fencing also refuses zombies and another user's processes. The
/// generation supplies no application identity; only the broker resolves it.
pub(super) fn activation_target_process_is_live(target: ActivationTokenTarget, uid: u32) -> bool {
    let ActivationTokenTarget::Process { pid, start_ticks } = target;
    pid != 0
        && start_ticks != 0
        && fs::metadata(format!("/proc/{pid}")).is_ok_and(|metadata| metadata.uid() == uid)
        && process_state_and_start_ticks(pid)
            .is_ok_and(|(state, birth)| !matches!(state, 'Z' | 'X' | 'x') && birth == start_ticks)
}

fn desktop_interaction_target_matches(
    application: &str,
    instance: DesktopApplicationInstance,
    target_application: &str,
    target_instance: Option<DesktopApplicationInstance>,
) -> bool {
    application == target_application && target_instance == Some(instance)
}

#[derive(Clone, Debug)]
pub(super) enum ActivationGrantSource {
    /// A physical input event on an authenticated client's focused window.
    Client {
        client_id: ClientId,
        application_id: String,
        requesting_window: u64,
        requesting_surface: WlSurface,
        intended_app_id: Option<String>,
        remote: Option<service_window_access::RemoteInputOrigin>,
    },
    /// A launch asked for by desktop policy. The process receiving the token
    /// must still present it back on a window belonging to this exact trusted
    /// registry identity.
    DesktopLaunch {
        application_id: String,
        target: LaunchActivationTarget,
    },
    /// One accepted local shell response delegated to one exact live instance.
    DesktopInteraction {
        application_id: String,
        application_instance: DesktopApplicationInstance,
        target: ActivationTokenTarget,
        uid: u32,
        generation: ObservedProcess,
    },
    /// A launch returned for one authenticated application-service request.
    /// The broker correlated the request with fresh input on this exact live
    /// client and surface before the potentially delayed process start.
    ApplicationService {
        client_id: ClientId,
        application_id: String,
        application_instance: DesktopApplicationInstance,
        requesting_window: u64,
        requesting_surface: WlSurface,
        launched_application_id: String,
        remote: Option<service_window_access::RemoteInputOrigin>,
        target: LaunchActivationTarget,
    },
}

/// A launch either issues a newly proven grant or carries an existing token.
/// Forwarding never reissues that token or extends its original lifetime.
#[derive(Clone)]
pub(super) struct PreparedActivation {
    pub(super) source: ActivationGrantSource,
    forwarded_token: Option<String>,
    /// The forwarded token's grant had already been given to a process.
    handed_on: bool,
}

impl PreparedActivation {
    pub(super) fn remote_origin(&self) -> Option<service_window_access::RemoteInputOrigin> {
        match &self.source {
            ActivationGrantSource::Client { remote, .. }
            | ActivationGrantSource::ApplicationService { remote, .. } => remote.clone(),
            ActivationGrantSource::DesktopLaunch { .. }
            | ActivationGrantSource::DesktopInteraction { .. } => None,
        }
    }

    pub(super) fn new(source: ActivationGrantSource) -> Self {
        Self {
            source,
            forwarded_token: None,
            handed_on: false,
        }
    }

    /// A token a client outside the broker asked for on its own window and that no process has
    /// been handed: the only kind a sandboxed requester may carry as the person's choice.
    pub(super) fn is_fresh_client_token(&self) -> bool {
        self.forwarded_token.is_some()
            && !self.handed_on
            && matches!(self.source, ActivationGrantSource::Client { .. })
    }

    /// The application on whose window the person's own local input stands
    /// behind this grant, or `None` for a grant no such input stands behind:
    /// a launch the desktop started, or input that came from a remote helper.
    pub(super) fn chosen_in(&self) -> Option<&str> {
        match &self.source {
            ActivationGrantSource::Client {
                application_id,
                remote: None,
                ..
            }
            | ActivationGrantSource::ApplicationService {
                application_id,
                remote: None,
                ..
            }
            | ActivationGrantSource::DesktopInteraction { application_id, .. } => {
                Some(application_id)
            }
            ActivationGrantSource::Client { .. }
            | ActivationGrantSource::ApplicationService { .. }
            | ActivationGrantSource::DesktopLaunch { .. } => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ActivationGrant {
    token: XdgActivationToken,
    expires_at: Instant,
    source: ActivationGrantSource,
    /// The broker gave this token to a process: in a launch's environment, or
    /// as a desktop interaction's token. A client's own request leaves it
    /// false until then.
    handed_on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivationGrantRejection {
    Unknown,
    Stale,
}

/// Takes a grant before its target is inspected. A failed target check may
/// therefore never be retried, and an opaque value absent from the bounded
/// queue is indistinguishable from a forged or already-used one.
fn take_activation_grant(
    grants: &mut VecDeque<ActivationGrant>,
    token: &XdgActivationToken,
    now: Instant,
) -> Result<ActivationGrant, ActivationGrantRejection> {
    let Some(position) = grants.iter().position(|grant| grant.token == *token) else {
        return Err(ActivationGrantRejection::Unknown);
    };
    let grant = grants
        .remove(position)
        .expect("the activation grant position came from this queue");
    if grant.expires_at <= now {
        return Err(ActivationGrantRejection::Stale);
    }
    Ok(grant)
}

impl WaylandState {
    fn prune_user_intents(&mut self, now: Instant) {
        self.recent_user_intents
            .retain(|intent| intent.is_retained(now));
    }

    /// Records one press delivered to `surface`. `gesture` names the button or
    /// key the person is now holding, whose release on the same surface ends
    /// the gesture; `None` for input no hand is holding.
    pub(super) fn remember_physical_user_intent(
        &mut self,
        serial: Serial,
        surface: WlSurface,
        gesture: Option<PhysicalGesture>,
    ) {
        let now = crate::clock::behaviour();
        self.prune_user_intents(now);
        if let Some(gesture) = gesture {
            // A control cannot go down twice without coming up in between, so
            // an older press still marked as holding this one lost its
            // release. Nothing may end that press any more.
            self.abandon_held_user_intents(gesture);
        }
        while self.recent_user_intents.len() >= MAX_RECENT_USER_INTENTS {
            self.recent_user_intents.pop_front();
        }
        self.recent_user_intents.push_back(PhysicalUserIntent {
            serial: serial.into(),
            surface,
            observed_at: now,
            held: gesture,
            released_at: None,
            activation_consumed: false,
            service_activation_consumed: false,
            remote: None,
        });
    }

    /// True only for physical device presses delivered to `client`; agent Take Over input (tagged
    /// with its chat) and remote/virtual input are excluded.
    pub(super) fn press_is_the_persons(&mut self, client: &Client, serial: u32) -> bool {
        self.prune_user_intents(crate::clock::behaviour());
        self.recent_user_intents.iter().any(|intent| {
            intent.serial == serial
                && intent.remote.is_none()
                && intent.surface.client().as_ref() == Some(client)
        })
    }

    /// Ends `gesture` on release; `released_here` is false when a pointer was dragged off the
    /// surface before release (still delivered to it, but not over it), which ends the gesture
    /// without refreshing intent TTL.
    pub(super) fn end_physical_user_intent(
        &mut self,
        gesture: PhysicalGesture,
        press_serial: Option<u32>,
        surface: &WlSurface,
        released_here: bool,
    ) {
        let now = crate::clock::behaviour();
        let Some(intent) = self
            .recent_user_intents
            .iter_mut()
            .rev()
            .find(|intent| intent.held == Some(gesture))
        else {
            return;
        };
        intent.held = None;
        if intent.remote.is_none()
            && press_serial.is_none_or(|serial| serial == intent.serial)
            && &intent.surface == surface
            && released_here
        {
            intent.released_at = Some(now);
        }
    }

    /// Forgets that `gesture` is held: its release was lost, or will be one
    /// nobody made, so whatever comes up next cannot end any press made
    /// before.
    pub(super) fn abandon_held_user_intents(&mut self, gesture: PhysicalGesture) {
        for intent in &mut self.recent_user_intents {
            if intent.held == Some(gesture) {
                intent.held = None;
            }
        }
    }

    fn prune_activation_grants(&mut self, now: Instant) {
        let expired = self
            .activation_grants
            .iter()
            .filter(|grant| grant.expires_at <= now)
            .map(|grant| grant.token.clone())
            .collect::<Vec<_>>();
        self.activation_grants
            .retain(|grant| grant.expires_at > now);
        for token in expired {
            self.xdg_activation.remove_token(&token);
        }
    }

    fn remember_activation_grant(
        &mut self,
        token: XdgActivationToken,
        source: ActivationGrantSource,
        handed_on: bool,
        now: Instant,
    ) {
        self.prune_activation_grants(now);
        while self.activation_grants.len() >= MAX_XDG_ACTIVATION_TOKENS {
            if let Some(displaced) = self.activation_grants.pop_front() {
                self.xdg_activation.remove_token(&displaced.token);
            }
        }
        self.activation_grants.push_back(ActivationGrant {
            token,
            expires_at: now + XDG_ACTIVATION_TOKEN_TTL,
            source,
            handed_on,
        });
    }

    /// Captures the grant for a direct foreground operation of the desktop.
    /// Its token is created immediately before the process starts so time
    /// spent waiting for a private X server cannot age the capability.
    pub(super) fn desktop_launch_activation(
        application_id: &str,
        target: LaunchActivationTarget,
    ) -> PreparedActivation {
        PreparedActivation::new(ActivationGrantSource::DesktopLaunch {
            application_id: application_id.to_owned(),
            target,
        })
    }

    /// Correlates an application-service call with fresh physical input on that launch instance's
    /// focused surface (or host window for `wayland_hosted_content`); helpers cannot forge launch
    /// identity, and failure denies foreground authority.
    pub(super) fn application_service_activation(
        &mut self,
        application_id: &str,
        application_instance: DesktopApplicationInstance,
        launched_application_id: &str,
        target: LaunchActivationTarget,
    ) -> Option<PreparedActivation> {
        let now = crate::clock::behaviour();
        let remote_window = self
            .recent_user_intents
            .iter()
            .rev()
            .find(|intent| {
                !intent.service_activation_consumed
                    && intent.is_fresh(now)
                    && intent.remote.as_ref().is_some_and(|origin| {
                        self.window_sessions.iter().any(|session| {
                            session.id == origin.session && session.controls(origin.window)
                        })
                    })
                    && intent
                        .surface
                        .client()
                        .and_then(|client| {
                            client
                                .get_data::<ClientState>()
                                .and_then(|state| state.application.clone())
                        })
                        .is_some_and(|identity| {
                            identity.application_id == application_id
                                && identity.instance == application_instance
                        })
            })
            .and_then(|intent| intent.remote.as_ref().map(|origin| origin.window));
        let (requesting_window, requesting_surface, client_id, requester) = {
            let hosted = |window: &WindowRecord| {
                remote_window.is_none()
                    && self
                        .hosted_launch(window.id)
                        .is_some_and(|launch| launch.is(application_id, application_instance))
            };
            let window = self.windows.iter().find(|window| {
                ((Some(window.id) == self.focused_window
                    && window.presented()
                    && remote_window.is_none())
                    || remote_window == Some(window.id))
                    && (window.application.as_deref() == Some(application_id) || hosted(window))
            })?;
            let requesting_surface = root_surface(&window.surface()?);
            let client = requesting_surface.client()?;
            let authenticated = client.get_data::<ClientState>()?.application.as_ref()?;
            let own = authenticated.application_id == application_id
                && authenticated.instance == application_instance;
            if !own && !hosted(window) {
                return None;
            }
            let requester = (authenticated.application_id.clone(), authenticated.instance);
            (window.id, requesting_surface, client.id(), requester)
        };
        self.prune_user_intents(now);
        let intent = self.recent_user_intents.iter_mut().rev().find(|intent| {
            root_surface(&intent.surface) == requesting_surface
                && !intent.service_activation_consumed
                && intent.is_fresh(now)
        })?;
        let remote = intent.remote.clone();
        intent.service_activation_consumed = true;
        Some(PreparedActivation::new(
            ActivationGrantSource::ApplicationService {
                client_id,
                application_id: requester.0,
                application_instance: requester.1,
                requesting_window,
                requesting_surface,
                launched_application_id: launched_application_id.to_owned(),
                remote,
                target,
            },
        ))
    }

    /// Carries a live bearer token without changing its grant. The service
    /// transport authenticates the pending caller; possession is delegable,
    /// just as when that caller passes the token directly to another client.
    pub(super) fn forwarded_service_activation(
        &mut self,
        token: &str,
    ) -> Option<PreparedActivation> {
        if !valid_activation_token(token) {
            return None;
        }
        self.prune_activation_grants(crate::clock::behaviour());
        let grant = self
            .activation_grants
            .iter()
            .find(|grant| grant.token.as_str() == token)?;
        Some(PreparedActivation {
            source: grant.source.clone(),
            forwarded_token: Some(token.to_owned()),
            handed_on: grant.handed_on,
        })
    }

    /// Issues one standards token for a grant already validated at its source.
    /// The opaque value is never logged and is useful only once.
    pub(super) fn issue_prepared_activation_token(
        &mut self,
        prepared: PreparedActivation,
    ) -> String {
        if let Some(token) = prepared.forwarded_token {
            if let Some(grant) = self
                .activation_grants
                .iter_mut()
                .find(|grant| grant.token.as_str() == token)
            {
                grant.handed_on = true;
            }
            return token;
        }
        let source = prepared.source;
        let now = crate::clock::behaviour();
        let data = XdgActivationTokenData {
            timestamp: now,
            ..XdgActivationTokenData::default()
        };
        let token = {
            let (token, _) = self.xdg_activation.create_external_token(data);
            token.clone()
        };
        self.remember_activation_grant(token.clone(), source, true, now);
        token.into()
    }

    fn client_activation_source(
        &mut self,
        data: &XdgActivationTokenData,
    ) -> Option<ActivationGrantSource> {
        // Use `clock::behaviour()` rather than Smithay's `data.timestamp` (machine clock);
        // comparing machine timestamps against behaviour time would break when the test harness
        // moves the clock.
        let now = crate::clock::behaviour();
        let client_id = data.client_id.clone()?;
        let (serial, seat) = data.serial.as_ref()?;
        let remote_seat = self.window_session_for_seat(seat);
        if !self.seat.owns(seat) && remote_seat.is_none() {
            return None;
        }
        let requesting_surface = data.surface.as_ref()?;
        let requesting_client = requesting_surface.client()?;
        if requesting_client.id() != client_id {
            return None;
        }
        let requested_root = root_surface(requesting_surface);
        let (requesting_window, application_id) = self
            .windows
            .iter()
            .find(|window| {
                ((Some(window.id) == self.focused_window
                    && window.presented()
                    && remote_seat.is_none())
                    || remote_seat.as_ref().is_some_and(|id| {
                        self.window_sessions
                            .iter()
                            .any(|session| &session.id == id && session.controls(window.id))
                    }))
                    && window.draws(&requested_root)
            })
            .and_then(|window| Some((window.id, window.application.clone()?)))?;
        let authenticated = requesting_client
            .get_data::<ClientState>()?
            .application
            .as_ref()?;
        if authenticated.application_id != application_id {
            return None;
        }
        let serial: u32 = (*serial).into();
        self.prune_user_intents(now);
        let intent = self.recent_user_intents.iter_mut().rev().find(|intent| {
            intent.serial == serial
                && root_surface(&intent.surface) == requested_root
                && !intent.activation_consumed
                && intent.is_fresh(now)
        })?;
        if intent.remote.as_ref().map(|origin| &origin.session) != remote_seat.as_ref() {
            return None;
        }
        let remote = intent.remote.clone();
        intent.activation_consumed = true;
        let intended_app_id = match data.app_id.as_deref() {
            None => None,
            Some(app_id)
                if !app_id.is_empty()
                    && app_id.len() <= MAX_CLIENT_APP_ID_BYTES
                    && !app_id.chars().any(char::is_control) =>
            {
                Some(app_id.to_owned())
            }
            Some(_) => return None,
        };
        Some(ActivationGrantSource::Client {
            client_id,
            application_id,
            requesting_window,
            requesting_surface: requested_root,
            intended_app_id,
            remote,
        })
    }

    /// Consumes one token against one canonical target. Removing it precedes
    /// every check, so a stale, mismatched, or otherwise invalid attempt can
    /// never be retried with a more convenient target.
    pub(super) fn consume_activation_for_window(&mut self, token: &str, target: u64) -> bool {
        if !valid_activation_token(token) {
            debug!(
                event = "xdg_activation_rejected",
                reason = "malformed",
                "ignoring a malformed activation token"
            );
            return false;
        }
        let typed = XdgActivationToken::from(token.to_owned());
        self.xdg_activation.remove_token(&typed);
        let now = crate::clock::behaviour();
        let grant = match take_activation_grant(&mut self.activation_grants, &typed, now) {
            Ok(grant) => grant,
            Err(ActivationGrantRejection::Unknown) => {
                debug!(
                    event = "xdg_activation_rejected",
                    reason = "unknown",
                    "ignoring an unknown or already-consumed activation token"
                );
                return false;
            }
            Err(ActivationGrantRejection::Stale) => {
                debug!(
                    event = "xdg_activation_rejected",
                    reason = "stale",
                    "ignoring an expired activation token"
                );
                return false;
            }
        };
        let Some(target_window) = self
            .windows
            .iter()
            .find(|window| window.id == target && window.shell.alive())
        else {
            debug!(
                event = "xdg_activation_rejected",
                reason = "unknown_target",
                "ignoring activation for a surface without a canonical window"
            );
            return false;
        };
        let Some(target_application) = target_window.application.as_deref() else {
            debug!(
                event = "xdg_activation_rejected",
                reason = "unauthenticated_target",
                "ignoring activation for an unauthenticated client"
            );
            return false;
        };
        let remote = match &grant.source {
            ActivationGrantSource::Client { remote, .. }
            | ActivationGrantSource::ApplicationService { remote, .. } => remote.clone(),
            ActivationGrantSource::DesktopLaunch { .. }
            | ActivationGrantSource::DesktopInteraction { .. } => None,
        };
        let eligible = match grant.source {
            ActivationGrantSource::DesktopInteraction {
                application_id,
                application_instance,
                target,
                uid,
                generation,
            } => {
                !self.desktop_appearance.lock_screen
                    && self.desktop_appearance.scene_plane != ScenePlane::Exclusive
                    && !self.desktop_power.lock_required
                    && self.desktop.worker_identity() == Some(generation.pid)
                    && process_start_ticks(generation.pid).ok() == Some(generation.start_ticks)
                    && activation_target_process_is_live(target, uid)
                    && desktop_interaction_target_matches(
                        &application_id,
                        application_instance,
                        target_application,
                        target_window.application_instance,
                    )
            }
            ActivationGrantSource::DesktopLaunch {
                application_id,
                target,
            } => match target {
                LaunchActivationTarget::RegisteredApplication => {
                    application_id == target_application
                }
                LaunchActivationTarget::ApplicationId { app_id } => {
                    target_window.shell.client_app_id() == app_id
                }
                LaunchActivationTarget::SystemSelectedApplication => true,
            },
            ActivationGrantSource::Client {
                client_id,
                application_id,
                requesting_window,
                requesting_surface,
                intended_app_id,
                remote: _,
            } => {
                let source_is_live = self.windows.iter().any(|window| {
                    window.id == requesting_window
                        && window.shell.alive()
                        && window.application.as_deref() == Some(application_id.as_str())
                        && window.surface().as_ref() == Some(&requesting_surface)
                        && requesting_surface
                            .client()
                            .is_some_and(|client| client.id() == client_id)
                });
                let intended_matches = intended_app_id
                    .as_ref()
                    .is_none_or(|intended| target_window.shell.client_app_id() == *intended);
                source_is_live && intended_matches
            }
            ActivationGrantSource::ApplicationService {
                client_id,
                application_id,
                application_instance,
                requesting_window,
                requesting_surface,
                launched_application_id,
                target,
                remote: _,
            } => {
                let source_is_live = self.windows.iter().any(|window| {
                    if window.id != requesting_window
                        || !window.shell.alive()
                        || window.application.as_deref() != Some(application_id.as_str())
                        || window.surface().as_ref() != Some(&requesting_surface)
                    {
                        return false;
                    }
                    let Some(client) = requesting_surface.client() else {
                        return false;
                    };
                    if client.id() != client_id {
                        return false;
                    }
                    client
                        .get_data::<ClientState>()
                        .and_then(|state| state.application.as_ref())
                        .is_some_and(|authenticated| {
                            authenticated.application_id == application_id
                                && authenticated.instance == application_instance
                        })
                });
                let target_matches = match target {
                    LaunchActivationTarget::RegisteredApplication => {
                        launched_application_id == target_application
                    }
                    LaunchActivationTarget::ApplicationId { app_id } => {
                        target_window.shell.client_app_id() == app_id
                    }
                    LaunchActivationTarget::SystemSelectedApplication => true,
                };
                source_is_live && target_matches
            }
        };
        if !eligible {
            debug!(
                event = "xdg_activation_rejected",
                reason = "identity_mismatch",
                "ignoring activation whose authenticated source or intended application does not match"
            );
        }
        if let Some(origin) = remote {
            if eligible {
                self.accept_window_handoff(&origin, target, false);
            }
            // A scoped activation opens work inside its family; it never
            // steals the person's desktop focus or carries physical consent.
            return false;
        }
        eligible
    }
}

impl XdgActivationHandler for WaylandState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation
    }

    fn token_created(&mut self, token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let Some(source) = self.client_activation_source(&data) else {
            debug!(
                event = "xdg_activation_token_refused",
                reason = "ineligible_request",
                "returning an inert activation token"
            );
            return false;
        };
        self.remember_activation_grant(token, source, false, crate::clock::behaviour());
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        _token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        let target_surface = root_surface(&surface);
        let target = self
            .windows
            .iter()
            .find(|window| window.shell.alive() && window.draws(&target_surface))
            .map(|window| window.id);
        let Some(target) = target else {
            // Consume known tokens even when the target is not a canonical
            // toplevel; retrying the same proof is never allowed.
            self.consume_activation_for_window(token.as_str(), u64::MAX);
            return;
        };
        if self.consume_activation_for_window(token.as_str(), target) {
            self.pending_client_events.push_from(
                surface.client().map(|client| client.id()),
                DesktopEvent::WindowActivationRequested { window: target },
            );
            debug!(
                event = "xdg_activation_forwarded",
                "forwarding a validated activation request to desktop policy"
            );
        }
    }
}

impl GlobalDispatch<ApplicationPerformanceManager, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ApplicationPerformanceManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ApplicationPerformanceManager, ()> for WaylandState {
    fn request(
        _state: &mut Self,
        client: &Client,
        _resource: &ApplicationPerformanceManager,
        request: seeddesk_application_performance_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_application_performance_manager_v1::Request::GetRecorder { recorder } => {
                let client_state = client.get_data::<ClientState>();
                let application = client_state
                    .and_then(|state| state.application.as_ref())
                    .cloned();
                let reporter = client_state
                    .and_then(|state| state.peer_process.as_ref())
                    .cloned();
                data_init.init(
                    recorder,
                    ApplicationPerformanceRecorderData {
                        application,
                        reporter,
                    },
                );
            }
            seeddesk_application_performance_manager_v1::Request::Destroy => {}
        }
    }
}

#[derive(Debug)]
struct ApplicationPerformanceRecorderData {
    application: Option<ApplicationConnectionIdentity>,
    reporter: Option<Arc<SocketPeerProcess>>,
}

impl Dispatch<ApplicationPerformanceRecorder, ApplicationPerformanceRecorderData> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ApplicationPerformanceRecorder,
        request: seeddesk_application_performance_recorder_v1::Request,
        data: &ApplicationPerformanceRecorderData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_application_performance_recorder_v1::Request::Operation { batch } => {
                let Some(application) = &data.application else {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                let Some(batch) =
                    crate::application_performance_protocol::operations::OperationBatch::decode(
                        &batch,
                    )
                else {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                performance::recorder()
                    .record_application_operation(&application.application_id, &batch);
            }
            seeddesk_application_performance_recorder_v1::Request::Interaction { batch } => {
                let Some(application) = &data.application else {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                let Some(batch) =
                    crate::application_performance_protocol::interactions::InteractionBatch::decode(
                        &batch,
                    )
                else {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                performance::recorder()
                    .record_application_interaction(&application.application_id, &batch);
            }
            seeddesk_application_performance_recorder_v1::Request::Sample {
                phase,
                count,
                total_us,
                max_us,
            } => {
                let Some(application) = &data.application else {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                let phase = match phase {
                    smithay::reexports::wayland_server::WEnum::Value(
                        seeddesk_application_performance_recorder_v1::Phase::Event,
                    ) => seeddesk_ui::ApplicationPhase::Event,
                    smithay::reexports::wayland_server::WEnum::Value(
                        seeddesk_application_performance_recorder_v1::Phase::Layout,
                    ) => seeddesk_ui::ApplicationPhase::Layout,
                    smithay::reexports::wayland_server::WEnum::Value(
                        seeddesk_application_performance_recorder_v1::Phase::Paint,
                    ) => seeddesk_ui::ApplicationPhase::Paint,
                    smithay::reexports::wayland_server::WEnum::Value(
                        seeddesk_application_performance_recorder_v1::Phase::Present,
                    ) => seeddesk_ui::ApplicationPhase::Present,
                    _ => {
                        performance::recorder().increment(Counter::SamplesRefused);
                        return;
                    }
                };
                performance::recorder().record_application_sample(
                    &application.application_id,
                    phase,
                    u64::from(count),
                    u64::from(total_us).saturating_mul(1_000),
                    u64::from(max_us).saturating_mul(1_000),
                );
            }
            seeddesk_application_performance_recorder_v1::Request::SetProcessRoles { roles } => {
                let Some(application) = &data.application else {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                let Some(reporter) = &data.reporter else {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                let reporter_is_live = reporter
                    .inspect_while_live(|identity| {
                        process_is_launch_group_member(identity.pid, application.launch_pid)
                    })
                    .unwrap_or(false);
                if !reporter_is_live {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                }
                let Some(decoded) = decode_process_role_roots(&roles) else {
                    // An authorized reporter replacing its own set with a
                    // malformed payload must fail closed rather than leaving
                    // an earlier semantic claim standing indefinitely.
                    state
                        .application_process_roles
                        .remove(&application.instance);
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                };
                let decoded_len = decoded.len();
                let roots = decoded
                    .into_iter()
                    .filter(|root| {
                        process_start_ticks(root.pid).ok() == Some(root.start_ticks)
                            && process_belongs_to_launch(root.pid, application.launch_pid)
                    })
                    .collect::<Vec<_>>();
                performance::recorder().count(
                    Counter::SamplesRefused,
                    u64::try_from(decoded_len.saturating_sub(roots.len())).unwrap_or(u64::MAX),
                );
                if !state
                    .application_process_roles
                    .contains_key(&application.instance)
                    && state.application_process_roles.len() >= MAX_APPLICATIONS
                {
                    performance::recorder().increment(Counter::SamplesRefused);
                    return;
                }
                state.application_process_roles.insert(
                    application.instance,
                    RegisteredApplicationProcessRoles {
                        application_id: application.application_id.clone(),
                        launch_pid: application.launch_pid,
                        roots,
                    },
                );
            }
            seeddesk_application_performance_recorder_v1::Request::Destroy => {}
        }
    }
}

impl GlobalDispatch<WindowMenuManager, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WindowMenuManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WindowMenuManager, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WindowMenuManager,
        request: seeddesk_window_menu_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_window_menu_manager_v1::Request::GetWindowMenu { id, surface } => {
                // One menu per surface. A second one would leave two clients'
                // worth of entries claiming the same window with no way to say
                // which the desktop should believe.
                let active = state.window_menu_of(&surface).is_none();
                let menu = data_init.init(
                    id,
                    WindowMenuData {
                        surface,
                        entries: Mutex::new(WindowMenuEntries::default()),
                        active,
                    },
                );
                if active {
                    state.window_menus.push(menu);
                } else {
                    warn!(
                        event = "window_menu_rejected",
                        reason = "already_menued",
                        "the surface already has a menu; leaving the duplicate object inert"
                    );
                }
            }
            seeddesk_window_menu_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<WindowMenu, WindowMenuData> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WindowMenu,
        request: seeddesk_window_menu_v1::Request,
        data: &WindowMenuData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.active {
            return;
        }
        match request {
            seeddesk_window_menu_v1::Request::AddEntry { tag, label } => {
                let mut entries = data.entries.lock().expect("window menu entries");
                if entries.invalid {
                    return;
                }
                if entries.staged.len() >= MAX_WINDOW_MENU_ENTRIES {
                    entries.staged.clear();
                    entries.invalid = true;
                    warn!(
                        event = "window_menu_transaction_rejected",
                        reason = "too_many_entries",
                        maximum = MAX_WINDOW_MENU_ENTRIES,
                        "discarding the invalid menu transaction and keeping the client connected"
                    );
                    return;
                }
                if !valid_window_menu_label(&label) {
                    entries.staged.clear();
                    entries.invalid = true;
                    warn!(
                        event = "window_menu_transaction_rejected",
                        reason = "invalid_label",
                        "discarding the invalid menu transaction and keeping the client connected"
                    );
                    return;
                }
                if entries.staged.iter().any(|entry| entry.tag == tag) {
                    entries.staged.clear();
                    entries.invalid = true;
                    warn!(
                        event = "window_menu_transaction_rejected",
                        reason = "duplicate_tag",
                        tag,
                        "discarding the invalid menu transaction and keeping the client connected"
                    );
                    return;
                }
                entries.staged.push(WindowMenuEntry { tag, label });
            }
            seeddesk_window_menu_v1::Request::Clear => {
                let mut entries = data.entries.lock().expect("window menu entries");
                entries.staged.clear();
                entries.invalid = false;
            }
            seeddesk_window_menu_v1::Request::Commit => {
                let mut entries = data.entries.lock().expect("window menu entries");
                if entries.invalid {
                    entries.staged.clear();
                    entries.invalid = false;
                    return;
                }
                let staged = std::mem::take(&mut entries.staged);
                if entries.committed == staged {
                    return;
                }
                entries.committed = staged;
                let declared = entries.committed.len();
                drop(entries);
                // The declaration is part of what the desktop is, so it counts
                // as a change to the desktop even though nothing moved: the
                // next state the generation is handed has to carry it.
                state.state_revision = state.state_revision.saturating_add(1);
                debug!(event = "window_menu_committed", entries = declared);
            }
            seeddesk_window_menu_v1::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &WindowMenu,
        data: &WindowMenuData,
    ) {
        if !data.active {
            return;
        }
        let before = state.window_menus.len();
        state.window_menus.retain(|menu| menu != resource);
        if state.window_menus.len() != before {
            state.state_revision = state.state_revision.saturating_add(1);
        }
    }
}

// seeddesk-press-trigger-v1: broker intercepts and withholds the primary press on declared trigger
// regions from the desktop/generation, while the client owns trigger behavior.

pub(super) const PRESS_TRIGGER_PROTOCOL_VERSION: u32 = 1;

/// The only button a press trigger holds back: the primary one, by its evdev
/// code. Every other button on the same control reaches it as usual.
pub(super) const PRESS_TRIGGER_BUTTON: u32 = 0x110;

#[derive(Debug)]
pub(super) struct PressTriggerData {
    surface: WlSurface,
    /// The rectangle in the surface's own logical coordinates, or none while
    /// the client has withdrawn it or never named one.
    region: Mutex<Option<crate::model::Rect>>,
    /// False for a refused duplicate object, which stays inert until the
    /// client destroys it.
    active: bool,
}

impl WaylandState {
    fn press_trigger_of(&self, surface: &WlSurface) -> Option<&PressTrigger> {
        self.press_triggers.iter().find(|trigger| {
            trigger
                .data::<PressTriggerData>()
                .is_some_and(|data| &data.surface == surface)
        })
    }

    /// Resolves the press trigger under `point` using the seat's surface hit test (so overlapping
    /// windows, popups, or desktop art block it) while ignoring active popup grab redirection.
    pub(super) fn press_trigger_at(&self, point: crate::model::Point) -> Option<PressTrigger> {
        if self.press_triggers.is_empty() {
            return None;
        }
        let (surface, origin) = self.pointer_focus_at(point)?;
        let trigger = self.press_trigger_of(&surface)?;
        let region = (*trigger
            .data::<PressTriggerData>()?
            .region
            .lock()
            .expect("press trigger region"))?;
        region
            .contains(crate::model::Point {
                x: point.x - origin.x,
                y: point.y - origin.y,
            })
            .then(|| trigger.clone())
    }
}

impl GlobalDispatch<PressTriggerManager, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<PressTriggerManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<PressTriggerManager, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &PressTriggerManager,
        request: seeddesk_press_trigger_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_press_trigger_manager_v1::Request::GetPressTrigger { id, surface } => {
                // One trigger per surface, so one press can never be claimed
                // by two declarations that disagree about where it landed.
                let active = state.press_trigger_of(&surface).is_none();
                let trigger = data_init.init(
                    id,
                    PressTriggerData {
                        surface,
                        region: Mutex::new(None),
                        active,
                    },
                );
                if active {
                    state.press_triggers.push(trigger);
                } else {
                    warn!(
                        event = "press_trigger_rejected",
                        reason = "already_declared",
                        "the surface already has a press trigger; leaving the duplicate object inert"
                    );
                }
            }
            seeddesk_press_trigger_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<PressTrigger, PressTriggerData> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &PressTrigger,
        request: seeddesk_press_trigger_v1::Request,
        data: &PressTriggerData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.active {
            return;
        }
        match request {
            seeddesk_press_trigger_v1::Request::SetRegion {
                x,
                y,
                width,
                height,
            } => {
                // A rectangle whose far edge does not fit the coordinate type
                // is withdrawn like an empty one rather than trusted to
                // arithmetic that would overflow on the next press.
                let fits = x.checked_add(width).is_some() && y.checked_add(height).is_some();
                *data.region.lock().expect("press trigger region") =
                    (width > 0 && height > 0 && fits).then_some(crate::model::Rect {
                        x,
                        y,
                        width,
                        height,
                    });
            }
            seeddesk_press_trigger_v1::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &PressTrigger,
        data: &PressTriggerData,
    ) {
        if data.active {
            state.press_triggers.retain(|trigger| trigger != resource);
        }
    }
}

// seeddesk-host-card-v1: only Mutator or Settings may declare host cards (carried on
// `CompositedSurfacePlacement::shows_host_card`), suppressing theme effects and withholding the
// pointer across displays; any client may protect sensitive input.

pub(super) const HOST_CARD_PROTOCOL_VERSION: u32 = 2;

const HOST_CARD_APPLICATIONS: [&str; 2] = ["mutator", "settings"];

/// The marker can go away before a commit replaces its card. Keep the
/// surface discoverable for as long as its last buffer can be visible.
pub(super) struct HostCardSurface {
    surface: WlSurface,
    registered: bool,
}

#[derive(Debug)]
pub(super) struct HostCardData {
    surface: WlSurface,
    /// False for an object from another program or a duplicate, which stays
    /// inert until the client destroys it.
    active: bool,
}

/// Apply each declaration with its buffer. A missing update preserves that
/// declaration through both cached transactions and ordinary commits.
#[derive(Debug, Default, Clone, Copy)]
struct SurfaceProtectionState {
    card: Option<bool>,
    field: Option<bool>,
}

impl compositor::Cacheable for SurfaceProtectionState {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        into.card = self.card.or(into.card);
        into.field = self.field.or(into.field);
    }
}

fn committed_protection(surface: &WlSurface) -> SurfaceProtectionState {
    compositor::with_states(surface, |states| {
        *states
            .cached_state
            .get::<SurfaceProtectionState>()
            .current()
    })
}

pub(crate) fn committed_host_card(surface: &WlSurface) -> bool {
    committed_protection(surface).card.unwrap_or(false)
}

impl WindowRecord {
    pub(super) fn shows_sensitive_input(&self) -> bool {
        self.tracks_sensitive_input
            && self.presented()
            && self
                .surface()
                .is_some_and(|surface| committed_protection(&surface).field == Some(true))
    }
}

impl WaylandState {
    pub(super) fn presented_card_windows(&self) -> impl Iterator<Item = &WindowRecord> {
        self.host_cards.iter().filter_map(|card| {
            if !card.surface.is_alive() || !committed_host_card(&card.surface) {
                return None;
            }
            self.application_frame_window(&card.surface)
                .filter(|window| window.presented())
        })
    }

    /// Mark the whole window including every popup, from the same committed
    /// state as its buffers. While an Asset Repository theme is active, keep
    /// the window at its input geometry and withhold other windows' shaders
    /// and meshes that can paint past their bounds on any display the marked
    /// window reaches (or everywhere for `None`). Built-in themes and Original
    /// keep their window transforms and shaders.
    pub(super) fn protect_private_windows(
        &self,
        windows: &mut [WindowSnapshot],
        display: Option<Rect>,
    ) {
        let sensitive = self
            .sensitive_input_surface()
            .and_then(|surface| self.application_frame_window(&surface));
        for root in self
            .presented_card_windows()
            .chain(sensitive)
            .filter_map(WindowRecord::surface)
        {
            if let Some(window) = windows.iter_mut().find(|window| window.surface == root) {
                window.private_input = true;
            }
        }
        if !self.active_theme_is_repository() {
            return;
        }
        // Client field declarations are already on their own snapshots.
        // Visiting them here avoids a separate search per marked window.
        let reached = windows.iter().any(|window| {
            display.map_or(window.private_input, |display| {
                window.privately_reaches(display)
            })
        });
        for window in windows {
            if window.private_input {
                window.visual = None;
            } else if let Some(visual) = window.visual.as_mut().filter(|_| reached) {
                visual.effect = None;
                visual.deform = None;
            }
        }
    }

    fn register_host_card(&mut self, surface: &WlSurface) -> bool {
        if let Some(card) = self
            .host_cards
            .iter_mut()
            .find(|card| card.surface == *surface)
        {
            return !std::mem::replace(&mut card.registered, true);
        }
        compositor::add_destruction_hook::<Self, _>(surface, |state, surface| {
            state.host_cards.retain(|card| card.surface != *surface);
        });
        self.host_cards.push(HostCardSurface {
            surface: surface.clone(),
            registered: true,
        });
        true
    }
}

fn set_pending_host_card(surface: &WlSurface, shown: bool) {
    compositor::with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceProtectionState>()
            .pending()
            .card = Some(shown);
    });
}

impl GlobalDispatch<HostCardManager, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<HostCardManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<HostCardManager, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &HostCardManager,
        request: seeddesk_host_card_manager_v1::Request,
        _data: &(),
        handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_host_card_manager_v1::Request::GetHostCard { id, surface } => {
                let permitted = may_start_desktop_pick(client, handle, &HOST_CARD_APPLICATIONS);
                let active = permitted && state.register_host_card(&surface);
                data_init.init(id, HostCardData { surface, active });
                if !active {
                    warn!(
                        event = "host_card_rejected",
                        reason = if permitted {
                            "already_declared"
                        } else {
                            "not_an_honoured_program"
                        },
                        "leaving the card marker inert"
                    );
                }
            }
            seeddesk_host_card_manager_v1::Request::SetSensitiveInput { surface, shown } => {
                // Wayland object arguments belong to this client. Only keep
                // state for an existing toplevel, tied to its own lifetime.
                if let Some(window) = state
                    .windows
                    .iter_mut()
                    .find(|window| window.draws(&surface))
                {
                    window.tracks_sensitive_input = true;
                    compositor::with_states(&surface, |states| {
                        states
                            .cached_state
                            .get::<SurfaceProtectionState>()
                            .pending()
                            .field = Some(shown != 0);
                    });
                }
            }
            seeddesk_host_card_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<HostCard, HostCardData> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &HostCard,
        request: seeddesk_host_card_v1::Request,
        data: &HostCardData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.active {
            return;
        }
        match request {
            seeddesk_host_card_v1::Request::SetShown { shown } => {
                set_pending_host_card(&data.surface, shown != 0);
            }
            seeddesk_host_card_v1::Request::Destroy => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &HostCard, data: &HostCardData) {
        if data.active {
            if let Some(card) = state
                .host_cards
                .iter_mut()
                .find(|card| card.surface == data.surface)
            {
                card.registered = false;
            }
            if data.surface.is_alive() {
                set_pending_host_card(&data.surface, false);
            }
        }
    }
}

// seeddesk-widget-inspector-v1: broker resolves and validates surface handles and app identities,
// while generation policy drives queries/picks and providers answer using their UI hit test.

const MAX_WIDGET_INSPECTORS: usize = 256;
type WidgetSurfaceHit = (
    WlSurface,
    SmithayPoint<f64, Logical>,
    SmithayPoint<i32, Logical>,
);

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingWidgetQuery {
    pub(super) picker: u64,
    pub(super) query: u32,
    pub(super) window: u64,
    /// The point as the provider received it, in surface-local logical units.
    pub(super) local_point: crate::model::Point,
    /// Where that provider surface begins in desktop logical coordinates.
    pub(super) origin: crate::model::Point,
}

#[derive(Default, Debug)]
pub(super) struct WidgetQueryQueue {
    sent: Option<PendingWidgetQuery>,
    /// The newest query requested while `sent` is outstanding. Intermediate
    /// pointer positions have no value once the generation has moved on.
    queued: Option<PendingWidgetQuery>,
}

impl WidgetQueryQueue {
    pub(super) fn enqueue(&mut self, query: PendingWidgetQuery) -> Option<PendingWidgetQuery> {
        if self.sent.is_some() {
            self.queued = Some(query);
            None
        } else {
            self.sent = Some(query);
            Some(query)
        }
    }

    pub(super) fn take_answer(&mut self, query: u32) -> Option<PendingWidgetQuery> {
        if self.sent.is_some_and(|pending| pending.query == query) {
            self.sent.take()
        } else {
            None
        }
    }

    pub(super) fn promote(&mut self) -> Option<PendingWidgetQuery> {
        let next = self.queued.take()?;
        debug_assert!(self.sent.is_none());
        self.sent = Some(next);
        Some(next)
    }

    fn drain(&mut self) -> impl Iterator<Item = PendingWidgetQuery> {
        self.sent.take().into_iter().chain(self.queued.take())
    }
}

#[derive(Debug)]
struct WidgetInspectorData {
    surface: WlSurface,
    pending: Mutex<WidgetQueryQueue>,
    /// In-flight chunks of a long hierarchy answer; Wayland messages hold only a few KB, so earlier
    /// chunks buffer here until the final `result` completes them.
    assembling: Mutex<Option<AssemblingWidgetPayload>>,
    /// The one trusted inventory query currently outstanding on this
    /// provider. Point queries remain independent and may continue while it
    /// is being answered.
    inventory_pending: Mutex<Option<PendingWidgetInventoryQuery>>,
    inventory_assembling: Mutex<Option<AssemblingWidgetPayload>>,
    /// False for a refused duplicate or over-limit provider. The object stays
    /// valid on the wire but is never selected to answer a desktop query.
    active: bool,
    geometry: Mutex<ProviderGeometry>,
}

#[derive(Debug, Default)]
struct ProviderGeometry {
    active: bool,
    observation: u32,
    current: Option<(u64, seeddesk_ui::accessibility::geometry::FocusGeometry)>,
}

#[derive(Clone, Copy, Debug)]
struct PendingWidgetInventoryQuery {
    request: u64,
    query: u32,
    window: u64,
    origin: crate::model::Point,
}

#[derive(Debug)]
struct AssemblingWidgetPayload {
    /// Which query these parts answer. Parts for another query replace them:
    /// a provider answers one query at a time, and an abandoned run of parts
    /// is not something to keep.
    query: u32,
    payload: String,
    /// Set once the parts came to more than the schema allows, so that the
    /// answer they complete is handled as unavailable rather than as a
    /// hierarchy with a piece missing.
    overflowed: bool,
}

#[derive(Debug)]
struct WidgetPickData {
    id: u64,
    /// The manager version that created this object. Version-3 and older
    /// pickers receive the original JSON shape even when the stable broker is
    /// new enough to attach a canonical window fence for version 4.
    manager_version: u32,
    completed: AtomicBool,
}

#[derive(Debug)]
struct WindowProcessPickData {
    id: u64,
    completed: AtomicBool,
}

/// Wayland owns every created protocol object until its client destroys it.
/// The compositor retains only the one object still doing a desktop pick.
pub(super) enum ActiveDesktopPick {
    Widget(WidgetPick),
    WindowProcess(WindowProcessPick),
}

impl WaylandState {
    /// Toggle only the current provider, preserving a bounded subscription and
    /// an observation token which invalidates replies from an ended focus.
    pub(super) fn synchronize_target_geometry_observers(&mut self) {
        let wanted = self
            .desktop_appearance
            .observe_target_geometry
            .then(|| {
                self.focused_window
                    .and_then(|id| {
                        self.windows.iter().find(|window| {
                            window.id == id
                                && window.presented()
                                && !self.window_client_is_controlled(id)
                        })
                    })
                    .and_then(WindowRecord::surface)
            })
            .flatten()
            .and_then(|surface| self.widget_inspector_of(&surface).cloned())
            .filter(|provider| provider.version() >= 5);
        if self.target_geometry_provider == wanted {
            return;
        }
        self.retire_target_geometry_observer();
        if let Some(provider) = wanted {
            if let Some(data) = provider.data::<WidgetInspectorData>() {
                let mut geometry = data.geometry.lock().expect("target geometry observation");
                geometry.active = true;
                geometry.current = None;
                geometry.observation = geometry.observation.wrapping_add(1);
                provider.observe_target_geometry(1, geometry.observation);
            }
            self.target_geometry_provider = Some(provider);
        }
    }

    /// Retire immediately at a seat focus transition, including two changes
    /// coalesced into one loop turn which end on the same surface again.
    pub(super) fn retire_target_geometry_observer(&mut self) {
        if let Some(previous) = self.target_geometry_provider.take() {
            if let Some(data) = previous.data::<WidgetInspectorData>() {
                let mut geometry = data.geometry.lock().expect("target geometry observation");
                geometry.active = false;
                geometry.current = None;
                geometry.observation = geometry.observation.wrapping_add(1);
                if previous.is_alive() {
                    previous.observe_target_geometry(0, geometry.observation);
                }
            }
        }
    }

    pub(super) fn observed_focus_geometry(
        &self,
        surface: &WlSurface,
    ) -> Option<(u64, seeddesk_ui::accessibility::geometry::FocusGeometry)> {
        let provider = self
            .target_geometry_provider
            .as_ref()
            .filter(|provider| provider.is_alive())?;
        let data = provider.data::<WidgetInspectorData>()?;
        if !data.active || &data.surface != surface {
            return None;
        }
        let geometry = data.geometry.lock().expect("target geometry observation");
        geometry.active.then(|| geometry.current.clone()).flatten()
    }

    pub(super) fn widget_inspector_of(&self, surface: &WlSurface) -> Option<&WidgetInspector> {
        self.widget_inspectors.iter().find(|inspector| {
            inspector
                .data::<WidgetInspectorData>()
                .is_some_and(|data| &data.surface == surface)
        })
    }

    fn live_widget_pick(&self, id: u64) -> Option<&WidgetPick> {
        match self.active_desktop_pick.as_ref()? {
            ActiveDesktopPick::Widget(pick)
                if pick
                    .data::<WidgetPickData>()
                    .is_some_and(|data| data.id == id) =>
            {
                Some(pick)
            }
            _ => None,
        }
    }

    fn live_window_process_pick(&self, id: u64) -> Option<&WindowProcessPick> {
        match self.active_desktop_pick.as_ref()? {
            ActiveDesktopPick::WindowProcess(pick)
                if pick
                    .data::<WindowProcessPickData>()
                    .is_some_and(|data| data.id == id) =>
            {
                Some(pick)
            }
            _ => None,
        }
    }

    fn a_desktop_pick_is_active(&self) -> bool {
        self.active_desktop_pick.is_some()
    }

    /// Resolves the surface under the pointer inside `window_id` without consulting the generation
    /// scene; uses the policy-named canonical window rather than current focus, which may shift
    /// before this async action runs.
    fn widget_surface_at(
        &self,
        window_id: u64,
        point: crate::model::Point,
    ) -> Option<WidgetSurfaceHit> {
        let window = self.windows.iter().find(|window| {
            window.id == window_id && window.presented() && window.surface().is_some()
        })?;
        let window_origin = window.surface_origin();
        let (surface, origin) = self
            .overlay_focus_at(window, point)
            .or_else(|| self.window_content_focus_at(window, point))?;
        Some((surface, origin, window_origin))
    }

    /// Ask the nearest provider able to describe the surface under the
    /// current pointer.  No provider is an ordinary result and is reflected
    /// to the generation immediately as `None`.
    pub(super) fn query_widget(&mut self, picker: u64, query: u32, window: u64) {
        if self.live_widget_pick(picker).is_none() {
            return;
        }
        let point = self.pointer_positions.input;
        let Some((hit_surface, hit_origin, window_origin)) = self.widget_surface_at(window, point)
        else {
            self.pending_client_events
                .push(DesktopEvent::WidgetInspection {
                    picker,
                    query,
                    window,
                    inspection: None,
                });
            return;
        };

        // Walk exact surface -> subsurface ancestors -> canonical toplevel so popups without their
        // own provider fall back to the toplevel's window-local provider.
        let mut candidate = Some((hit_surface.clone(), hit_origin));
        let mut provider = None;
        while let Some((surface, origin)) = candidate {
            if let Some(found) = self.widget_inspector_of(&surface) {
                provider = Some((found.clone(), origin));
                break;
            }
            let parent = compositor::get_parent(&surface);
            let offset = compositor::with_states(&surface, |states| {
                states
                    .cached_state
                    .get::<smithay::wayland::compositor::SubsurfaceCachedState>()
                    .current()
                    .location
            });
            candidate = parent.map(|parent| (parent, origin - offset.to_f64()));
        }
        if provider.is_none() {
            let toplevel = self
                .windows
                .iter()
                .find(|record| record.id == window)
                .and_then(WindowRecord::surface);
            if let Some(toplevel) = toplevel {
                provider = self
                    .widget_inspector_of(&toplevel)
                    .cloned()
                    .map(|inspector| (inspector, window_origin.to_f64()));
            }
        }
        let Some((provider, origin)) = provider else {
            self.pending_client_events
                .push(DesktopEvent::WidgetInspection {
                    picker,
                    query,
                    window,
                    inspection: None,
                });
            return;
        };
        let local_point = crate::model::Point {
            x: point.x - origin.x,
            y: point.y - origin.y,
        };
        let Some(data) = provider.data::<WidgetInspectorData>() else {
            return;
        };
        let pending = PendingWidgetQuery {
            picker,
            query,
            window,
            local_point,
            origin: crate::model::Point {
                x: origin.x,
                y: origin.y,
            },
        };
        let send = data
            .pending
            .lock()
            .expect("widget inspection query")
            .enqueue(pending);
        if let Some(send) = send {
            provider.inspect(send.query, send.local_point.x, send.local_point.y);
        }
    }

    /// Queries a window's top-level opt-in provider for semantic inventory; distinguishes
    /// missing/older (`Unsupported`) and failing (`Unavailable`) providers rather than treating
    /// either as empty.
    pub(super) fn query_widget_inventory(&mut self, request: u64, query: u32, window: u64) {
        let Some(record) = self.windows.iter().find(|candidate| {
            candidate.id == window && candidate.presented() && candidate.surface().is_some()
        }) else {
            self.pending_client_events
                .push(DesktopEvent::WidgetInventory {
                    request,
                    query,
                    window,
                    reply: WidgetInventoryProviderReply::Unavailable,
                });
            return;
        };
        let origin = record.surface_origin().to_f64();
        let Some(surface) = record.surface() else {
            return;
        };
        let Some(provider) = self.widget_inspector_of(&surface).cloned() else {
            self.pending_client_events
                .push(DesktopEvent::WidgetInventory {
                    request,
                    query,
                    window,
                    reply: WidgetInventoryProviderReply::Unsupported,
                });
            return;
        };
        if provider.version() < 4 {
            self.pending_client_events
                .push(DesktopEvent::WidgetInventory {
                    request,
                    query,
                    window,
                    reply: WidgetInventoryProviderReply::Unsupported,
                });
            return;
        }
        let Some(data) = provider.data::<WidgetInspectorData>() else {
            return;
        };
        let mut pending = data
            .inventory_pending
            .lock()
            .expect("widget inventory query");
        if let Some(earlier) = pending.take() {
            // Prevent an unresponsive provider from wedging future inventory queries: emit failure
            // for the superseded query, replace `pending`, and let query identity neutralize late
            // replies.
            self.pending_client_events
                .push(DesktopEvent::WidgetInventory {
                    request: earlier.request,
                    query: earlier.query,
                    window: earlier.window,
                    reply: WidgetInventoryProviderReply::Unavailable,
                });
            *data
                .inventory_assembling
                .lock()
                .expect("widget inventory parts") = None;
        }
        *pending = Some(PendingWidgetInventoryQuery {
            request,
            query,
            window,
            origin: crate::model::Point {
                x: origin.x,
                y: origin.y,
            },
        });
        drop(pending);
        provider.inventory(
            query,
            u32::try_from(MAX_WIDGET_INVENTORY_NODES).expect("inventory node limit fits u32"),
        );
    }

    pub(super) fn complete_widget_pick(
        &mut self,
        picker: u64,
        selection: Option<&crate::widget_inspection::WidgetSelection>,
    ) {
        let Some(resource) = self.live_widget_pick(picker).cloned() else {
            return;
        };
        let Some(data) = resource.data::<WidgetPickData>() else {
            return;
        };
        if data.completed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.active_desktop_pick = None;
        match selection {
            Some(selection) => {
                if let Err(error) = validate_widget_selection(selection) {
                    error!(
                        event = "widget_pick_result_rejected",
                        error = %format_args!("{error:#}")
                    );
                    resource
                        .cancelled("the desktop produced an invalid widget hierarchy".to_owned());
                    return;
                }
                let payload = if data.manager_version >= 4 {
                    serde_json::to_string(selection)
                } else {
                    serde_json::to_value(selection).and_then(|mut value| {
                        if let Some(object) = value.as_object_mut() {
                            object.remove("window");
                        }
                        serde_json::to_string(&value)
                    })
                };
                match payload {
                    Ok(payload) => {
                        let parts = crate::widget_inspection::widget_payload_parts(&payload);
                        let Some((last, earlier)) = parts.split_last() else {
                            resource.cancelled("the widget hierarchy is empty".to_owned());
                            return;
                        };
                        // Pre-v2 pickers lack the chunking event, and sending an oversized single
                        // message would disconnect/break their Wayland connection instead of
                        // delivering it.
                        if !earlier.is_empty() && resource.version() < 2 {
                            warn!(
                                event = "widget_pick_result_rejected",
                                reason = "picker_cannot_receive_a_long_selection",
                                bytes = payload.len(),
                                version = resource.version()
                            );
                            resource.cancelled(
                                "this widget hierarchy is longer than the picker can receive"
                                    .to_owned(),
                            );
                            return;
                        }
                        for part in earlier {
                            resource.picked_chunk((*part).to_owned());
                        }
                        resource.picked((*last).to_owned());
                    }
                    Err(error) => {
                        error!(event = "widget_pick_result_encode_failed", %error);
                        resource.cancelled("the widget hierarchy could not be encoded".to_owned());
                    }
                }
            }
            None => resource.cancelled("cancelled".to_owned()),
        }
    }

    /// Authenticates the window's drawing process: Wayland uses kernel peer credentials, while
    /// client-supplied X11 PIDs are accepted only within the broker's tracked launch tree (else
    /// falling back to the launch root).
    fn window_process_identity(&self, window: &WindowRecord) -> Option<(u32, u64)> {
        Some(match &window.shell {
            WindowShell::Xdg(toplevel) => toplevel.wl_surface().client().and_then(|client| {
                client
                    .get_data::<ClientState>()
                    .and_then(ClientState::observed_peer_process)
                    .map(|identity| (identity.pid, identity.start_ticks))
            })?,
            WindowShell::X11(surface) => {
                let launch_pid = self.xwayland_launch_pid(surface.xwm_id()?)?;
                let pid = authenticated_x11_window_pid(surface.pid(), launch_pid);
                (pid, process_start_ticks(pid).ok()?)
            }
        })
    }

    pub(super) fn complete_window_process_pick(&mut self, picker: u64, window: Option<u64>) {
        let Some(resource) = self.live_window_process_pick(picker).cloned() else {
            return;
        };
        let Some(data) = resource.data::<WindowProcessPickData>() else {
            return;
        };
        if data.completed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.active_desktop_pick = None;
        let process = window
            .and_then(|window| {
                self.windows
                    .iter()
                    .find(|candidate| candidate.id == window && candidate.presented())
            })
            .and_then(|window| self.window_process_identity(window));
        let Some((pid, start_ticks)) = process else {
            resource.cancelled(if window.is_some() {
                "The selected window's process is no longer running.".to_owned()
            } else {
                "cancelled".to_owned()
            });
            return;
        };
        resource.picked(
            pid,
            u32::try_from(start_ticks >> 32).unwrap_or(0),
            u32::try_from(start_ticks & u64::from(u32::MAX)).unwrap_or(0),
        );
    }
}

/// The program that offers the person **Point at…**, the one launch a
/// desktop-wide widget pick is started for.
const WIDGET_PICK_APPLICATION: &str = "mutator";
/// The programs a window-process pick is started for: Task Manager's **Find
/// window**, and the Mutator.
const WINDOW_PROCESS_PICK_APPLICATIONS: [&str; 2] = ["task-manager", "mutator"];

/// Authorizes global input-grabbing picks only for broker-authenticated `applications` (proven by
/// socket/process tree, never client-stated name) or UID 0 (admin / acceptance harness).
fn may_start_desktop_pick(client: &Client, handle: &DisplayHandle, applications: &[&str]) -> bool {
    let launched = client
        .get_data::<ClientState>()
        .and_then(|state| state.application.as_ref())
        .is_some_and(|identity| applications.contains(&identity.application_id.as_str()));
    launched
        || client
            .get_credentials(handle)
            .is_ok_and(|credentials| credentials.uid == 0)
}

impl GlobalDispatch<WidgetInspectorManager, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WidgetInspectorManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WidgetInspectorManager, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WidgetInspectorManager,
        request: seeddesk_widget_inspector_manager_v1::Request,
        _data: &(),
        handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            seeddesk_widget_inspector_manager_v1::Request::InspectSurface { id, surface } => {
                let reason = if state.widget_inspector_of(&surface).is_some() {
                    Some("already_inspected")
                } else if state.widget_inspectors.len() >= MAX_WIDGET_INSPECTORS {
                    Some("too_many_providers")
                } else {
                    None
                };
                let inspector = data_init.init(
                    id,
                    WidgetInspectorData {
                        surface,
                        pending: Mutex::new(WidgetQueryQueue::default()),
                        assembling: Mutex::new(None),
                        inventory_pending: Mutex::new(None),
                        inventory_assembling: Mutex::new(None),
                        active: reason.is_none(),
                        geometry: Mutex::new(ProviderGeometry::default()),
                    },
                );
                if let Some(reason) = reason {
                    warn!(
                        event = "widget_inspector_rejected",
                        reason,
                        maximum = MAX_WIDGET_INSPECTORS,
                        "leaving the refused provider inert and keeping the client connected"
                    );
                } else {
                    state.widget_inspectors.push(inspector);
                }
            }
            seeddesk_widget_inspector_manager_v1::Request::Pick { id } => {
                let pick_id = state.next_widget_pick_id;
                state.next_widget_pick_id = state.next_widget_pick_id.saturating_add(1);
                let permitted = may_start_desktop_pick(client, handle, &[WIDGET_PICK_APPLICATION]);
                let busy = state.a_desktop_pick_is_active();
                let pick = data_init.init(
                    id,
                    WidgetPickData {
                        id: pick_id,
                        manager_version: resource.version(),
                        completed: AtomicBool::new(busy || !permitted),
                    },
                );
                if !permitted {
                    warn!(
                        event = "widget_pick_refused",
                        "only the Mutator may point at the desktop's widgets"
                    );
                    pick.cancelled(
                        "Only the Mutator can point at parts of the desktop.".to_owned(),
                    );
                    return;
                }
                if busy {
                    pick.cancelled("Another desktop picker is already in use.".to_owned());
                    return;
                }
                state.active_desktop_pick = Some(ActiveDesktopPick::Widget(pick));
                state.pending_client_events.push_from(
                    Some(client.id()),
                    DesktopEvent::WidgetPickRequested { picker: pick_id },
                );
            }
            seeddesk_widget_inspector_manager_v1::Request::PickWindowProcess { id } => {
                let pick_id = state.next_widget_pick_id;
                state.next_widget_pick_id = state.next_widget_pick_id.saturating_add(1);
                let permitted =
                    may_start_desktop_pick(client, handle, &WINDOW_PROCESS_PICK_APPLICATIONS);
                let busy = state.a_desktop_pick_is_active();
                let pick = data_init.init(
                    id,
                    WindowProcessPickData {
                        id: pick_id,
                        completed: AtomicBool::new(busy || !permitted),
                    },
                );
                if !permitted {
                    warn!(
                        event = "window_process_pick_refused",
                        "only Task Manager and the Mutator may pick a window's process"
                    );
                    pick.cancelled(
                        "Only Task Manager can find the program behind a window.".to_owned(),
                    );
                    return;
                }
                if busy {
                    pick.cancelled("Another desktop picker is already in use.".to_owned());
                    return;
                }
                state.active_desktop_pick = Some(ActiveDesktopPick::WindowProcess(pick));
                state.pending_client_events.push_from(
                    Some(client.id()),
                    DesktopEvent::WindowProcessPickRequested {
                        picker: pick_id,
                        purpose: crate::desktop_protocol::WindowPickPurpose::FindProcess,
                    },
                );
            }
            seeddesk_widget_inspector_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<WidgetInspector, WidgetInspectorData> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WidgetInspector,
        request: seeddesk_widget_inspector_v1::Request,
        data: &WidgetInspectorData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.active {
            return;
        }
        let Some(request) = state.accept_app_call_request(resource, request) else {
            return;
        };
        match &request {
            seeddesk_widget_inspector_v1::Request::PointerTarget {
                observation,
                revision_hi,
                revision_lo,
                target,
                operations,
                control,
                x,
                y,
                width,
                height,
            } => {
                let Some(control) =
                    seeddesk_ui::accessibility::pointer::PointerControl::from_wire(*control)
                else {
                    return;
                };
                state.accept_pointer_target(
                    resource,
                    *observation,
                    crate::desktop_protocol::PointerTarget {
                        revision: (u64::from(*revision_hi) << 32) | u64::from(*revision_lo),
                        identity: target.clone(),
                        operations: *operations,
                        control,
                        rectangle: seeddesk_ui::accessibility::pointer::PointerRectangle {
                            x: *x,
                            y: *y,
                            width: *width,
                            height: *height,
                        },
                    },
                );
                return;
            }
            seeddesk_widget_inspector_v1::Request::AssistPointerResult { request, accepted } => {
                state.accept_pointer_assist_result(resource, *request, *accepted == 1);
                return;
            }
            seeddesk_widget_inspector_v1::Request::CheckPress { serial } => {
                let own = state.press_is_the_persons(client, *serial);
                resource.press_origin(*serial, u32::from(own));
                return;
            }
            _ => {}
        }
        if let seeddesk_widget_inspector_v1::Request::TargetGeometry {
            observation,
            revision_hi,
            revision_lo,
            target,
            availability,
            x,
            y,
            width,
            height,
        } = &request
        {
            let revision = (u64::from(*revision_hi) << 32) | u64::from(*revision_lo);
            let fact = seeddesk_ui::accessibility::geometry::FocusGeometry {
                target: target.clone(),
                rectangle: (*availability == 1).then_some(
                    seeddesk_ui::composition::CursorRectangle {
                        x: *x,
                        y: *y,
                        width: *width,
                        height: *height,
                    },
                ),
                offscreen: *availability == 2,
            };
            let mut geometry = data.geometry.lock().expect("target geometry observation");
            if geometry.active
                && geometry.observation == *observation
                && revision > 0
                && geometry
                    .current
                    .as_ref()
                    .is_none_or(|(old, _)| revision > *old)
                && target.len() <= 1024
                && *availability <= 2
                && fact.valid()
            {
                geometry.current = Some((revision, fact));
            }
            return;
        }
        if matches!(
            &request,
            seeddesk_widget_inspector_v1::Request::InventoryResult { .. }
                | seeddesk_widget_inspector_v1::Request::InventoryResultChunk { .. }
                | seeddesk_widget_inspector_v1::Request::InventoryUnavailable { .. }
        ) {
            let query = match &request {
                seeddesk_widget_inspector_v1::Request::InventoryResult { query, .. }
                | seeddesk_widget_inspector_v1::Request::InventoryUnavailable { query } => *query,
                seeddesk_widget_inspector_v1::Request::InventoryResultChunk { query, part } => {
                    let expected = data
                        .inventory_pending
                        .lock()
                        .expect("widget inventory query")
                        .as_ref()
                        .is_some_and(|pending| pending.query == *query);
                    if !expected {
                        warn!(
                            event = "widget_inventory_response_rejected",
                            reason = "unexpected_query",
                            query,
                            "ignoring a stale inventory chunk and keeping the client connected"
                        );
                        return;
                    }
                    let mut assembling = data
                        .inventory_assembling
                        .lock()
                        .expect("widget inventory parts");
                    let carried = match assembling.as_mut() {
                        Some(carried) if carried.query == *query => carried,
                        _ => assembling.insert(AssemblingWidgetPayload {
                            query: *query,
                            payload: String::new(),
                            overflowed: false,
                        }),
                    };
                    if !carried.overflowed {
                        if carried.payload.len().saturating_add(part.len())
                            > crate::widget_inspection::MAX_WIDGET_INSPECTION_BYTES
                        {
                            carried.overflowed = true;
                            carried.payload.clear();
                        } else {
                            carried.payload.push_str(part);
                        }
                    }
                    return;
                }
                _ => unreachable!(),
            };
            let mut pending = data
                .inventory_pending
                .lock()
                .expect("widget inventory query");
            if !pending
                .as_ref()
                .is_some_and(|pending| pending.query == query)
            {
                warn!(
                    event = "widget_inventory_response_rejected",
                    reason = "unexpected_query",
                    query,
                    "ignoring a stale inventory response and keeping the client connected"
                );
                return;
            }
            let answered = pending.take().expect("matching inventory query");
            drop(pending);
            let carried = data
                .inventory_assembling
                .lock()
                .expect("widget inventory parts")
                .take()
                .filter(|carried| carried.query == query);
            let reply = match request {
                seeddesk_widget_inspector_v1::Request::InventoryResult { payload, .. } => {
                    let validated = (|| -> Result<_> {
                        let payload = match carried {
                            Some(carried) if carried.overflowed => {
                                bail!("the widget inventory payload is oversized")
                            }
                            Some(carried) => carried.payload + &payload,
                            None => payload,
                        };
                        if payload.len() > crate::widget_inspection::MAX_WIDGET_INSPECTION_BYTES {
                            bail!("the widget inventory payload is oversized");
                        }
                        let payload = serde_json::from_str::<WidgetInventoryPayload>(&payload)
                            .context("the widget inventory payload is not valid JSON")?;
                        validate_widget_inventory_payload(&payload)
                            .context("invalid widget inventory")?;
                        let payload = place_widget_inventory_payload(payload, answered.origin);
                        validate_widget_inventory_payload(&payload)
                            .context("translated widget inventory is invalid")?;
                        Ok(payload)
                    })();
                    match validated {
                        Ok(inventory) => WidgetInventoryProviderReply::Provided { inventory },
                        Err(error) => {
                            warn!(
                                event = "widget_inventory_response_rejected",
                                reason = "invalid_result",
                                error = %format_args!("{error:#}"),
                                "using an unavailable inventory result and keeping the client connected"
                            );
                            WidgetInventoryProviderReply::Unavailable
                        }
                    }
                }
                seeddesk_widget_inspector_v1::Request::InventoryUnavailable { .. } => {
                    WidgetInventoryProviderReply::Unavailable
                }
                seeddesk_widget_inspector_v1::Request::InventoryResultChunk { .. }
                | seeddesk_widget_inspector_v1::Request::Destroy
                | seeddesk_widget_inspector_v1::Request::Result { .. }
                | seeddesk_widget_inspector_v1::Request::ResultChunk { .. }
                | seeddesk_widget_inspector_v1::Request::Unavailable { .. }
                | seeddesk_widget_inspector_v1::Request::TargetGeometry { .. }
                | seeddesk_widget_inspector_v1::Request::PointerTarget { .. }
                | seeddesk_widget_inspector_v1::Request::CallResultChunk { .. }
                | seeddesk_widget_inspector_v1::Request::CallPicture { .. }
                | seeddesk_widget_inspector_v1::Request::CallResult { .. }
                | seeddesk_widget_inspector_v1::Request::CallUnavailable { .. }
                | seeddesk_widget_inspector_v1::Request::CheckPress { .. }
                | seeddesk_widget_inspector_v1::Request::AssistPointerResult { .. } => {
                    unreachable!()
                }
            };
            state.pending_client_events.push_from(
                Some(client.id()),
                DesktopEvent::WidgetInventory {
                    request: answered.request,
                    query: answered.query,
                    window: answered.window,
                    reply,
                },
            );
            return;
        }
        let query = match &request {
            seeddesk_widget_inspector_v1::Request::Result { query, .. }
            | seeddesk_widget_inspector_v1::Request::Unavailable { query } => *query,
            seeddesk_widget_inspector_v1::Request::ResultChunk { query, part } => {
                let mut assembling = data.assembling.lock().expect("widget inspection parts");
                let carried = match assembling.as_mut() {
                    Some(carried) if carried.query == *query => carried,
                    _ => assembling.insert(AssemblingWidgetPayload {
                        query: *query,
                        payload: String::new(),
                        overflowed: false,
                    }),
                };
                // Bound unbounded chunk streams at the schema limit and refuse the completed answer
                // on overflow rather than returning partial data.
                if carried.overflowed {
                    return;
                }
                if carried.payload.len().saturating_add(part.len())
                    > crate::widget_inspection::MAX_WIDGET_INSPECTION_BYTES
                {
                    carried.overflowed = true;
                    carried.payload = String::new();
                    return;
                }
                carried.payload.push_str(part);
                return;
            }
            seeddesk_widget_inspector_v1::Request::Destroy => return,
            seeddesk_widget_inspector_v1::Request::InventoryResult { .. }
            | seeddesk_widget_inspector_v1::Request::InventoryResultChunk { .. }
            | seeddesk_widget_inspector_v1::Request::InventoryUnavailable { .. }
            | seeddesk_widget_inspector_v1::Request::TargetGeometry { .. }
            | seeddesk_widget_inspector_v1::Request::PointerTarget { .. }
            | seeddesk_widget_inspector_v1::Request::CallResultChunk { .. }
            | seeddesk_widget_inspector_v1::Request::CallPicture { .. }
            | seeddesk_widget_inspector_v1::Request::CallResult { .. }
            | seeddesk_widget_inspector_v1::Request::CallUnavailable { .. }
            | seeddesk_widget_inspector_v1::Request::CheckPress { .. }
            | seeddesk_widget_inspector_v1::Request::AssistPointerResult { .. } => unreachable!(),
        };
        let mut pending = data.pending.lock().expect("widget inspection query");
        let Some(answered) = pending.take_answer(query) else {
            warn!(
                event = "widget_inspection_response_rejected",
                reason = "unexpected_query",
                query,
                "ignoring a stale response and keeping the client connected"
            );
            return;
        };
        drop(pending);
        // Whatever arrived in parts for this same query goes in front of the
        // part the result itself carries. Parts left over from another query
        // are dropped with it: a provider answers one query at a time.
        let carried = data
            .assembling
            .lock()
            .expect("widget inspection parts")
            .take()
            .filter(|carried| carried.query == query);
        let inspection = match request {
            seeddesk_widget_inspector_v1::Request::Result { payload, .. } => {
                let validated = (|| -> Result<_> {
                    let payload = match carried {
                        Some(carried) if carried.overflowed => {
                            bail!("the widget inspection payload is oversized")
                        }
                        Some(carried) => carried.payload + &payload,
                        None => payload,
                    };
                    if payload.len() > crate::widget_inspection::MAX_WIDGET_INSPECTION_BYTES {
                        bail!("the widget inspection payload is oversized");
                    }
                    let payload = serde_json::from_str::<WidgetInspectionPayload>(&payload)
                        .context("the widget inspection payload is not valid JSON")?;
                    validate_widget_payload(&payload, answered.local_point)
                        .context("invalid widget inspection")?;
                    let application_id = state
                        .windows
                        .iter()
                        .find(|window| window.id == answered.window)
                        .and_then(|window| window.application.clone())
                        .unwrap_or_else(|| "unmanaged".to_owned());
                    let inspection = place_widget_payload(application_id, payload, answered.origin);
                    validate_widget_inspection(&inspection)
                        .context("translated widget inspection is invalid")?;
                    Ok(inspection)
                })();
                match validated {
                    Ok(inspection) => Some(inspection),
                    Err(error) => {
                        warn!(
                            event = "widget_inspection_response_rejected",
                            reason = "invalid_result",
                            error = %format_args!("{error:#}"),
                            "using an unavailable result and keeping the client connected"
                        );
                        None
                    }
                }
            }
            seeddesk_widget_inspector_v1::Request::Unavailable { .. } => None,
            seeddesk_widget_inspector_v1::Request::ResultChunk { .. }
            | seeddesk_widget_inspector_v1::Request::Destroy
            | seeddesk_widget_inspector_v1::Request::InventoryResult { .. }
            | seeddesk_widget_inspector_v1::Request::InventoryResultChunk { .. }
            | seeddesk_widget_inspector_v1::Request::InventoryUnavailable { .. }
            | seeddesk_widget_inspector_v1::Request::TargetGeometry { .. }
            | seeddesk_widget_inspector_v1::Request::PointerTarget { .. }
            | seeddesk_widget_inspector_v1::Request::CallResultChunk { .. }
            | seeddesk_widget_inspector_v1::Request::CallPicture { .. }
            | seeddesk_widget_inspector_v1::Request::CallResult { .. }
            | seeddesk_widget_inspector_v1::Request::CallUnavailable { .. }
            | seeddesk_widget_inspector_v1::Request::CheckPress { .. }
            | seeddesk_widget_inspector_v1::Request::AssistPointerResult { .. } => unreachable!(),
        };
        state.pending_client_events.push_from(
            Some(client.id()),
            DesktopEvent::WidgetInspection {
                picker: answered.picker,
                query: answered.query,
                window: answered.window,
                inspection,
            },
        );
        let next = data
            .pending
            .lock()
            .expect("widget inspection query")
            .promote();
        if let Some(next) = next {
            resource.inspect(next.query, next.local_point.x, next.local_point.y);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &WidgetInspector,
        data: &WidgetInspectorData,
    ) {
        if !data.active {
            return;
        }
        let mut pending = data.pending.lock().expect("widget inspection query");
        for answered in pending.drain() {
            state
                .pending_client_events
                .push(DesktopEvent::WidgetInspection {
                    picker: answered.picker,
                    query: answered.query,
                    window: answered.window,
                    inspection: None,
                });
        }
        drop(pending);
        if let Some(answered) = data
            .inventory_pending
            .lock()
            .expect("widget inventory query")
            .take()
        {
            state
                .pending_client_events
                .push(DesktopEvent::WidgetInventory {
                    request: answered.request,
                    query: answered.query,
                    window: answered.window,
                    reply: WidgetInventoryProviderReply::Unavailable,
                });
        }
        state.abandon_app_calls(resource);
        state.widget_inspectors.retain(|held| held != resource);
    }
}

impl Dispatch<WidgetPick, WidgetPickData> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WidgetPick,
        _request: seeddesk_widget_pick_v1::Request,
        _data: &WidgetPickData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &WidgetPick,
        data: &WidgetPickData,
    ) {
        if state.live_widget_pick(data.id) == Some(resource) {
            state.active_desktop_pick = None;
        }
        if !data.completed.swap(true, Ordering::SeqCst) {
            state
                .pending_client_events
                .push(DesktopEvent::WidgetPickCancelled { picker: data.id });
        }
    }
}

impl Dispatch<WindowProcessPick, WindowProcessPickData> for WaylandState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WindowProcessPick,
        _request: seeddesk_window_process_pick_v1::Request,
        _data: &WindowProcessPickData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &WindowProcessPick,
        data: &WindowProcessPickData,
    ) {
        if state.live_window_process_pick(data.id) == Some(resource) {
            state.active_desktop_pick = None;
        }
        if !data.completed.swap(true, Ordering::SeqCst) {
            state
                .pending_client_events
                .push(DesktopEvent::WindowProcessPickCancelled { picker: data.id });
        }
    }
}

impl WaylandState {
    /// Deterministic renderer-space surface identifier unique across Wayland
    /// clients for the lifetime of the session.
    pub(in crate::compositor) fn renderer_surface_id(&mut self, surface: &WlSurface) -> u64 {
        let proto_id = u64::from(surface.id().protocol_id());
        if let Some(client) = surface.client() {
            let conn = self.connection_identity(client.id());
            (conn << 32) | proto_id
        } else {
            proto_id.max(1)
        }
    }
}

#[cfg(test)]
mod activation_security_tests {
    use super::*;

    #[test]
    fn desktop_interaction_grants_require_exact_instance_and_live_process_birth() {
        let instance = DesktopApplicationInstance::Launch { serial: 17 };
        assert!(desktop_interaction_target_matches(
            "tray-app",
            instance,
            "tray-app",
            Some(instance)
        ));
        assert!(
            !desktop_interaction_target_matches(
                "tray-app",
                instance,
                "tray-app",
                Some(DesktopApplicationInstance::Launch { serial: 18 })
            ),
            "another instance with the same registry ID never inherits the token"
        );
        assert!(!desktop_interaction_target_matches(
            "tray-app",
            instance,
            "other-app",
            Some(instance)
        ));
        assert!(!desktop_interaction_target_matches(
            "tray-app", instance, "tray-app", None
        ));
        let pid = std::process::id();
        let uid = unsafe { libc::getuid() };
        let target = ActivationTokenTarget::Process {
            pid,
            start_ticks: process_start_ticks(pid).unwrap(),
        };
        assert!(activation_target_process_is_live(target, uid));
        assert!(!activation_target_process_is_live(
            target,
            uid.wrapping_add(1)
        ));
        assert!(!activation_target_process_is_live(
            ActivationTokenTarget::Process {
                pid,
                start_ticks: 0
            },
            uid
        ));
    }

    fn desktop_grant(token: &str, expires_at: Instant) -> ActivationGrant {
        ActivationGrant {
            token: XdgActivationToken::from(token.to_owned()),
            expires_at,
            source: ActivationGrantSource::DesktopLaunch {
                application_id: "reader".to_owned(),
                target: LaunchActivationTarget::RegisteredApplication,
            },
            handed_on: true,
        }
    }

    #[test]
    fn activation_grants_are_single_use_and_forgery_does_not_find_one() {
        let now = crate::clock::behaviour();
        let mut grants = VecDeque::from([desktop_grant(
            "issued-proof",
            now + XDG_ACTIVATION_TOKEN_TTL,
        )]);
        assert_eq!(
            take_activation_grant(
                &mut grants,
                &XdgActivationToken::from("forged-proof".to_owned()),
                now,
            )
            .unwrap_err(),
            ActivationGrantRejection::Unknown
        );
        assert_eq!(grants.len(), 1, "a forgery cannot consume another proof");
        assert!(take_activation_grant(
            &mut grants,
            &XdgActivationToken::from("issued-proof".to_owned()),
            now,
        )
        .is_ok());
        assert_eq!(
            take_activation_grant(
                &mut grants,
                &XdgActivationToken::from("issued-proof".to_owned()),
                now,
            )
            .unwrap_err(),
            ActivationGrantRejection::Unknown,
            "a replay sees no standing grant"
        );
    }

    #[test]
    fn stale_activation_is_consumed_while_it_is_refused() {
        let now = crate::clock::behaviour();
        let mut grants = VecDeque::from([desktop_grant("old-proof", now)]);
        assert_eq!(
            take_activation_grant(
                &mut grants,
                &XdgActivationToken::from("old-proof".to_owned()),
                now,
            )
            .unwrap_err(),
            ActivationGrantRejection::Stale
        );
        assert!(grants.is_empty());
    }

    #[test]
    fn activation_bridge_values_are_bounded_before_allocation() {
        assert!(valid_activation_token("issued-proof"));
        assert!(!valid_activation_token(""));
        assert!(!valid_activation_token("line\nbreak"));
        assert!(!valid_activation_token(
            &"x".repeat(MAX_XDG_ACTIVATION_TOKEN_BYTES + 1)
        ));
    }
}
