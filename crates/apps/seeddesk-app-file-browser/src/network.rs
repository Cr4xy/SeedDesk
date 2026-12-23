//! File Explorer's network location controls. Filesystem operations stay on the worker.
use crate::explorer_locale as ui;
use crate::{
    app::{next_checked_id as next_id, App},
    canvas::Canvas,
    field::Field,
    geom::Rect,
    gvfs_protocol as native,
    keys::Key,
    network_locations_protocol::{
        Connection, Found, Location, Reply, Request, Shares, State, Transport,
    },
    paint::{self, Look},
    scroll_view::{Extent, ScrollView},
    text::Align,
    theme,
};
use seeddesk_ui::TextFieldModifiers;
use std::{path::PathBuf, sync::atomic::AtomicU64};
pub const DEFINITION: crate::widget::WidgetSource = crate::widget_source!(Definition);

/// Process-wide monotonic counter (like crate::app::Dialog): each panel opening gets a unique,
/// never-reused identity so callers can tell whether it is still the same opening.
static NEXT_PANEL: AtomicU64 = AtomicU64::new(1);
static NEXT_SUBMISSION: AtomicU64 = AtomicU64::new(1);

/// One process-local command receipt. Polling carries no such authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubmissionId(u64);
impl SubmissionId {
    fn next() -> Self {
        Self(next_id(
            &NEXT_SUBMISSION,
            "network submission identity exhausted",
        ))
    }
}

/// Every interactive control the network panel places, with one bijective
/// mapping to the stable numeric IDs used by `Target::Network` and inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    Close,
    Add,
    Connect,
    Disconnect,
    Edit,
    Forget,
    CopyLocalPath,
    CopyRemoteAddress,
    OpenTerminal,
    ReadOnly,
    OnSessionStart,
    SaveAndConnect,
    SaveDisconnected,
    ToggleHosts,
    RefreshHosts,
    QuestionAccept,
    QuestionCancel,
    ConnectionsPrev,
    ConnectionsNext,
    QuestionAnswer,
    HostsPrev,
    HostsNext,
    ScrollUp,
    ScrollDown,
    NativeAnonymous,
    NativeAccept,
    NativeCancel,
    ToggleFound,
    SearchAgain,
    EditorField(usize),
    NativeField(usize),
    Connection(usize),
    Host(usize),
    Found(usize),
}

impl Control {
    const FIXED: [(usize, Self); 29] = [
        (0, Self::Close),
        (1, Self::Add),
        (2, Self::Connect),
        (3, Self::Disconnect),
        (4, Self::Edit),
        (5, Self::Forget),
        (6, Self::CopyLocalPath),
        (7, Self::CopyRemoteAddress),
        (8, Self::OpenTerminal),
        (13, Self::ReadOnly),
        (14, Self::OnSessionStart),
        (15, Self::SaveAndConnect),
        (16, Self::SaveDisconnected),
        (17, Self::ToggleHosts),
        (18, Self::RefreshHosts),
        (19, Self::QuestionAccept),
        (20, Self::QuestionCancel),
        (21, Self::ConnectionsPrev),
        (22, Self::ConnectionsNext),
        (23, Self::QuestionAnswer),
        (24, Self::HostsPrev),
        (25, Self::HostsNext),
        (26, Self::ScrollUp),
        (27, Self::ScrollDown),
        (31, Self::NativeAnonymous),
        (32, Self::NativeAccept),
        (33, Self::NativeCancel),
        (34, Self::ToggleFound),
        (35, Self::SearchAgain),
    ];

    const ACTIONS: [(Self, &'static str); 7] = [
        (Self::Connect, "Open / Connect"),
        (Self::Disconnect, "Disconnect"),
        (Self::Edit, "Edit"),
        (Self::Forget, "Forget"),
        (Self::CopyLocalPath, "Copy local path"),
        (Self::CopyRemoteAddress, "Copy remote address"),
        (Self::OpenTerminal, "Open terminal here"),
    ];

    pub(crate) fn from_id(id: usize) -> Option<Self> {
        match id {
            10..=12 => Some(Self::EditorField(id - 10)),
            28..=30 => Some(Self::NativeField(id - 28)),
            100..=199 => Some(Self::Connection(id - 100)),
            200..=299 => Some(Self::Host(id - 200)),
            300.. => Some(Self::Found(id - 300)),
            _ => Self::FIXED.iter().find(|&&(n, _)| n == id).map(|&(_, c)| c),
        }
    }

    pub(crate) fn id(self) -> usize {
        match self {
            Self::EditorField(i) => 10 + i,
            Self::NativeField(i) => 28 + i,
            Self::Connection(i) => 100 + i,
            Self::Host(i) => 200 + i,
            Self::Found(i) => 300 + i,
            _ => {
                Self::FIXED
                    .iter()
                    .find(|&&(_, c)| c == self)
                    .expect("fixed network control")
                    .0
            }
        }
    }

    pub(crate) const fn role(self) -> &'static str {
        match self {
            Self::QuestionAnswer | Self::NativeField(_) => "password-field",
            Self::EditorField(_) => "text-field",
            _ => "button",
        }
    }

    fn checked(self, network: &Network) -> Option<bool> {
        match self {
            Self::NativeAnonymous => {
                Some(network.native_auth.as_ref().is_some_and(|a| a.anonymous))
            }
            Self::ReadOnly => Some(
                network
                    .editor
                    .as_ref()
                    .is_some_and(|e| e.location().read_only),
            ),
            Self::OnSessionStart => {
                Some(network.editor.as_ref().is_some_and(|e| e.on_session_start))
            }
            _ => None,
        }
    }
}

/// A finite network command whose result belongs to this window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub identity: SubmissionId,
    pub request: Request,
}

struct Save {
    identity: SubmissionId,
    opening: u64,
    revision: u64,
    location: Location,
    connect: bool,
}

impl Editor {
    fn location(&self) -> Location {
        let mut location = Location {
            id: self.id.clone(),
            server: self.fields[0].text().trim().into(),
            folder: self.fields[1].text().into(),
            name: self.fields[2].text().trim().into(),
            read_only: self.read_only,
            on_session_start: self.on_session_start,
        };
        // Shares follow the server's permissions; only SSHFS mounts read-only.
        if location.transport() != Transport::Sshfs {
            location.read_only = false;
        }
        location
    }
}

#[derive(Default)]
pub struct Network {
    pub connections: Vec<Connection>,
    /// Single source of truth for both whether the panel is open (Some) and which opening it is, so
    /// open state and identity cannot fall out of sync.
    panel: Option<u64>,
    pub selected: Option<String>,
    pub editor: Option<Editor>,
    pub hosts: Vec<String>,
    /// File servers the last network search found; none before a search.
    pub servers: Option<Vec<Found>>,
    searching: bool,
    /// The shares of the SMB server last asked, or why it listed none.
    pub shares: Option<Shares>,
    listing_shares: bool,
    pub notes: String,
    pub error: String,
    error_source: Option<StoredFailure>,
    pub copy: Option<String>,
    pub terminal: Option<PathBuf>,
    pub requests: Vec<Request>,
    pub(crate) owned_requests: Vec<Command>,
    active_save: Option<Save>,
    queued_save: Option<Save>,
    retained: std::collections::HashMap<String, Editor>,
    save_error: Option<String>,
    save_error_source: Option<StoredFailure>,
    connect_receipt: Option<SubmissionId>,
    connection_confirmed: bool,
    native_connect_attempt: Option<native::Handle>,
    native_connect_preparing: bool,
    pub(crate) closing: bool,
    pub(crate) close_saving: bool,
    suspended_panel: Option<u64>,
    pub(crate) close_question: Option<crate::document::Question<crate::document::Unsaved>>,
    pub open_when_connected: Option<String>,
    pub answer: Field,
    stable_rows: crate::stable_list::StableList<Observation, String>,
    question_serial: Option<u64>,
    answered_serial: Option<u64>,
    pending_paste: Option<(String, usize, Option<u64>)>,
    pub page: usize,
    /// How far the panel's body is scrolled, in pixels.
    scroll: ScrollView,
    transport_failed: bool,
    native_auth: Option<NativeAuth>,
}

// Public identity only; credentials live in secret Fields and must never appear here.
#[derive(Clone, PartialEq, Eq)]
struct NativeBinding {
    bookmark: String,
    attempt: native::Handle,
    mount: native::MountHandle,
    serial: u64,
    flags: [bool; 4],
}
impl NativeBinding {
    fn of(connection: &Connection) -> Option<Self> {
        let native = connection.native.as_ref()?;
        let mount = native.mount.as_ref()?;
        let q = mount.challenge.as_ref()?;
        (connection.state == State::NeedsAuthentication && q.serial != 0).then(|| Self {
            bookmark: connection.location.id.clone(),
            attempt: native.attempt.clone(),
            mount: mount.handle.clone(),
            serial: q.serial,
            flags: [
                q.need_username,
                q.need_domain,
                q.need_password,
                q.anonymous_supported,
            ],
        })
    }
}
struct NativeAuth {
    binding: NativeBinding,
    receipt: SubmissionId,
    fields: [Field; 3],
    focus: usize,
    anonymous: bool,
    answered: bool,
}
impl NativeAuth {
    fn new(binding: NativeBinding) -> Self {
        let focus = binding.flags[..3]
            .iter()
            .position(|needed| *needed)
            .unwrap_or(0);
        Self {
            binding,
            receipt: SubmissionId::next(),
            fields: std::array::from_fn(|_| Field::secret().with_limit(native::MAX_TEXT)),
            focus,
            anonymous: false,
            answered: false,
        }
    }
    fn clear(&mut self) {
        self.fields = std::array::from_fn(|_| Field::secret().with_limit(native::MAX_TEXT));
        self.anonymous = false;
    }
}

#[derive(Clone)]
struct Observation {
    connections: Vec<Connection>,
    hosts: Vec<String>,
}

pub struct Editor {
    opening: u64,
    revision: u64,
    submitted: bool,
    failure: Option<String>,
    failure_source: Option<StoredFailure>,
    id: String,
    fields: [Field; 3],
    focus: usize,
    // The SSH preference survives entering an SMB, WebDAV or NFS address.
    read_only: bool,
    on_session_start: bool,
    host_page: usize,
    hosts_open: bool,
    /// The network chooser stands in place of the form.
    found_open: bool,
}
impl Editor {
    fn choosing(&self) -> bool {
        self.hosts_open || self.found_open
    }
}

#[derive(Clone)]
enum StoredFailure {
    Save {
        subject: String,
        detail: String,
        owned_detail: Option<&'static str>,
        uncertain: bool,
        changed: bool,
    },
    Static(&'static str),
}
impl StoredFailure {
    fn presentation(&self) -> ui::Presented {
        match self {
            Self::Static(key) => ui::owned(key, &[]).into(),
            Self::Save {
                subject,
                detail,
                owned_detail,
                uncertain,
                changed,
            } => {
                let key = match (*uncertain, *changed) {
                    (false, false) => "network.save.failed",
                    (false, true) => "network.save.failed.changed",
                    (true, false) => "network.save.unknown",
                    (true, true) => "network.save.unknown.changed",
                };
                let detail =
                    owned_detail.map_or_else(|| detail.clone(), |key| ui::text(key).to_owned());
                // Large external details remain outside the formatter's bounds.
                if subject.len() > 4096 || detail.len() > 4096 {
                    return ui::Presented::with_detail(
                        ui::owned(
                            if *uncertain {
                                "network.save.unknown.large"
                            } else {
                                "network.save.failed.large"
                            },
                            &[],
                        ),
                        format!("{subject}\n{detail}"),
                    );
                }
                if let Some(detail_key) = owned_detail {
                    ui::owned(key, &[("subject", subject)])
                        .with_message_argument("detail", ui::owned(detail_key, &[]))
                        .into()
                } else {
                    ui::owned(key, &[("subject", subject), ("detail", &detail)]).into()
                }
            }
        }
    }
    fn changed(&self) -> Self {
        match self {
            Self::Save {
                subject,
                detail,
                owned_detail,
                uncertain,
                ..
            } => Self::Save {
                subject: subject.clone(),
                detail: detail.clone(),
                owned_detail: *owned_detail,
                uncertain: *uncertain,
                changed: true,
            },
            value => value.clone(),
        }
    }
}
impl Editor {
    fn set_failure(&mut self, source: StoredFailure) {
        self.failure = Some(source.presentation().text);
        self.failure_source = Some(source);
    }
}

impl Network {
    fn sync_native_auth(&mut self) {
        let binding = self.current().and_then(NativeBinding::of);
        if self.native_auth.as_ref().map(|auth| &auth.binding) != binding.as_ref() {
            self.native_auth = binding.map(NativeAuth::new);
            self.pending_paste = None;
            if self.editor.is_none() {
                self.scroll.reset();
            }
        }
    }
    fn native_asking(&self) -> bool {
        self.panel_open()
            && self.editor.is_none()
            && !self.transport_failed
            && self.native_auth.as_ref().is_some_and(|auth| {
                !auth.answered
                    && self.live_current().and_then(NativeBinding::of).as_ref()
                        == Some(&auth.binding)
                    && self.current().and_then(NativeBinding::of).as_ref() == Some(&auth.binding)
            })
    }
    pub(crate) fn native_value(
        &self,
        connection: &Connection,
    ) -> Option<seeddesk_app_ui::inventory::Value> {
        let native = connection.native.as_ref()?;
        let challenge = NativeBinding::of(connection).map(|binding| serde_json::json!({
            "serial": binding.serial,
            "need_username": binding.flags[0], "need_domain": binding.flags[1],
            "need_password": binding.flags[2], "anonymous_supported": binding.flags[3],
            "asking": self.native_asking() && self.native_auth.as_ref().is_some_and(|auth| auth.binding == binding),
        }));
        let value = serde_json::json!({
            "bookmark": connection.location.id, "state": connection.state,
            "attempt": native.attempt, "mount": native.mount.as_ref().map(|m| &m.handle),
            "readiness": native.mount.as_ref().map(|m| match &m.readiness {
                native::Readiness::Starting => serde_json::json!({"state": "starting"}),
                native::Readiness::Ready => serde_json::json!({"state": "ready"}),
                native::Readiness::Failed { failure } => serde_json::json!({"state":"failed", "failure": {"kind": failure.kind, "native":failure.native}}),
            }),
            "bridge_identity": native.bridge.as_ref().map(|b| b.identity),
            "failure": native.failure.as_ref().map(|failure| serde_json::json!({
                "kind": failure.kind, "native": failure.native,
            })), "challenge": challenge,
        });
        Some(seeddesk_app_ui::inventory::Value::resource(
            "network.native",
            &value.to_string(),
            &format!("{}:{}", native.attempt.service, native.attempt.epoch),
        ))
    }
    pub(crate) fn error_presentation(&self) -> ui::Presented {
        self.error_source
            .as_ref()
            .map_or_else(|| self.error.clone().into(), StoredFailure::presentation)
    }
    pub fn refresh_language(&mut self) {
        for editor in self.editor.iter_mut().chain(self.retained.values_mut()) {
            if let Some(source) = &editor.failure_source {
                editor.failure = Some(source.presentation().text);
            }
        }
        if let Some(source) = &self.save_error_source {
            self.save_error = Some(source.presentation().text);
        }
        if let Some(source) = &self.error_source {
            self.error = source.presentation().text;
        }
    }
    pub(crate) fn hidden_failure(&self) -> Option<&str> {
        if self.panel_open() {
            return None;
        }
        self.editor
            .iter()
            .chain(self.retained.values())
            .find_map(|editor| editor.failure.as_deref())
    }
    pub(crate) fn unsaved(&self) -> bool {
        let connections = self
            .stable_rows
            .pending()
            .map_or(&self.connections, |observation| &observation.connections);
        self.editor
            .iter()
            .chain(self.retained.values())
            .any(|editor| {
                (editor.revision != 0 || editor.submitted)
                    && !connections
                        .iter()
                        .any(|connection| connection.location == editor.location())
            })
    }
    pub(crate) fn suspend(&mut self) {
        self.suspended_panel = self.panel.take();
    }
    pub(crate) fn resume(&mut self) {
        if self.panel.is_none() {
            self.panel = self.suspended_panel.take();
        }
    }
    fn clear_error(&mut self) {
        self.error_source = None;
        self.error.clear();
    }
    fn clear_save_error(&mut self) {
        self.save_error_source = None;
        self.save_error = None;
    }
    fn clear_all_errors(&mut self) {
        self.clear_save_error();
        self.clear_error();
    }
    fn set_save_error(&mut self, source: Option<StoredFailure>, text: String) {
        self.save_error_source = source.clone();
        self.error_source = source;
        self.save_error = Some(text.clone());
        self.error = text;
    }
    fn find_editor_mut(&mut self, matches: impl Fn(&Editor) -> bool) -> Option<&mut Editor> {
        self.editor
            .as_mut()
            .filter(|editor| matches(editor))
            .or_else(|| self.retained.values_mut().find(|editor| matches(editor)))
    }
    pub(crate) fn discard_drafts(&mut self) {
        self.editor = None;
        self.retained.clear();
        self.clear_save_error();
        self.suspended_panel = None;
        self.cancel_connection();
    }
    pub(crate) fn save_for_close(&mut self) {
        if self.editor.is_none() {
            if let Some(id) = self.retained.keys().next().cloned() {
                self.editor = self.retained.remove(&id);
            }
        }
        self.save(false);
    }
    pub fn saving(&self) -> bool {
        self.active_save.is_some()
    }

    pub(crate) fn edited(&mut self) {
        if let Some(editor) = &mut self.editor {
            editor.revision = editor
                .revision
                .checked_add(1)
                .expect("network edit revision exhausted");
            editor.failure_source = None;
            editor.failure = None;
        }
        self.clear_all_errors();
    }

    fn retain_editor(&mut self) {
        if let Some(editor) = self.editor.take() {
            if self
                .active_save
                .as_ref()
                .is_some_and(|save| save.opening == editor.opening)
                || self
                    .queued_save
                    .as_ref()
                    .is_some_and(|save| save.opening == editor.opening)
                || editor.failure.is_some()
                || editor.revision != 0
                || editor.submitted
            {
                self.retained.insert(editor.id.clone(), editor);
            }
        }
    }

    pub(crate) fn cancel_connection(&mut self) {
        self.owned_requests
            .retain(|command| !matches!(command.request, Request::Connect { .. }));
        self.open_when_connected = None;
        self.connect_receipt = None;
        self.connection_confirmed = false;
        self.native_connect_attempt = None;
        self.native_connect_preparing = false;
        if let Some(save) = &mut self.active_save {
            save.connect = false;
        }
        if let Some(save) = &mut self.queued_save {
            save.connect = false;
        }
    }

    fn connect(&mut self, id: String) {
        self.cancel_connection();
        let identity = SubmissionId::next();
        self.open_when_connected = Some(id.clone());
        self.connect_receipt = Some(identity);
        self.connection_confirmed = false;
        self.owned_requests.push(Command {
            identity,
            request: Request::Connect { id },
        });
    }

    pub(crate) fn navigation_authorized(&self) -> bool {
        self.connection_confirmed && self.open_when_connected.is_some()
    }

    /// Caller matched mount against Ready snapshot; bind early Connect->Prepare owner handoff once.
    pub(crate) fn native_navigation_authorized(
        &mut self,
        connection: &Connection,
        validated: &native::Mount,
    ) -> bool {
        let Some(candidate) = connection.native.as_ref() else {
            return false;
        };
        if !self.navigation_authorized()
            || self.open_when_connected.as_ref() != Some(&connection.location.id)
            || !self.live_current().is_some_and(|current| {
                current.location.id == connection.location.id
                    && current
                        .native
                        .as_ref()
                        .is_some_and(|native| native.attempt == candidate.attempt)
            })
            || candidate.mount.as_ref() != Some(validated)
            || candidate.attempt.service != validated.handle.service
            || !matches!(validated.readiness, native::Readiness::Ready)
            || !validated.capabilities.native_list
            || !validated.capabilities.native_pull
        {
            return false;
        }
        let Some(receipt) = &mut self.native_connect_attempt else {
            return false;
        };
        if *receipt != candidate.attempt {
            if !self.native_connect_preparing
                || receipt.id != candidate.attempt.id
                || receipt.epoch != candidate.attempt.epoch
            {
                return false;
            }
            *receipt = candidate.attempt.clone();
        }
        self.native_connect_preparing = false;
        true
    }

    fn dispatch_save(&mut self, save: Save) {
        self.owned_requests.push(Command {
            identity: save.identity,
            request: Request::Save {
                location: save.location.clone(),
                connect: false,
            },
        });
        self.active_save = Some(save);
    }

    pub fn received_owned(&mut self, identity: SubmissionId, reply: Result<Reply, String>) -> bool {
        self.receive_owned(identity, reply, None)
    }
    fn receive_owned(
        &mut self,
        identity: SubmissionId,
        reply: Result<Reply, String>,
        owned_detail: Option<&'static str>,
    ) -> bool {
        if self.connect_receipt == Some(identity) {
            let connection = reply.as_ref().ok().and_then(|reply| {
                reply.connections.iter().find(|connection| {
                    self.open_when_connected.as_ref() == Some(&connection.location.id)
                })
            });
            self.native_connect_preparing = connection.is_some_and(|connection| {
                connection.state == State::Connecting
                    && connection
                        .native
                        .as_ref()
                        .is_some_and(|native| native.mount.is_none() && native.failure.is_none())
            });
            self.native_connect_attempt = connection
                .and_then(|connection| connection.native.as_ref())
                .map(|native| native.attempt.clone());
            self.connection_confirmed = reply.as_ref().is_ok_and(|reply| reply.error.is_none());
            if !self.connection_confirmed {
                self.cancel_connection();
            }
            self.received(reply);
            if let Some(key) = owned_detail {
                self.error_source = Some(StoredFailure::Static(key));
            }
            return true;
        }
        if !self
            .active_save
            .as_ref()
            .is_some_and(|save| save.identity == identity)
        {
            return false;
        }
        let save = self.active_save.take().expect("owned active save");
        let subject = if save.location.name.is_empty() {
            &save.location.server
        } else {
            &save.location.name
        };
        let failure = match &reply {
            Ok(reply) => reply.error.as_ref().map(|reason| StoredFailure::Save {
                subject: subject.clone(),
                detail: reason.clone(),
                owned_detail,
                uncertain: false,
                changed: false,
            }),
            Err(reason) => Some(StoredFailure::Save {
                subject: subject.clone(),
                detail: reason.clone(),
                owned_detail,
                uncertain: true,
                changed: false,
            }),
        };
        if let Ok(mut observation) = reply {
            observation.error = None;
            self.received(Ok(observation));
        }
        let current = self.editor.as_ref().is_some_and(|editor| {
            editor.opening == save.opening
                && editor.revision == save.revision
                && editor.location() == save.location
        });
        if let Some(reason) = failure {
            if !current && self.queued_save.is_none() {
                if let Some(editor) = self
                    .find_editor_mut(|e| e.opening == save.opening && e.revision != save.revision)
                {
                    editor.set_failure(reason.changed());
                }
            }
            if let Some(editor) =
                self.find_editor_mut(|e| e.opening == save.opening && e.revision == save.revision)
            {
                editor.set_failure(reason.clone());
            }
            if self.queued_save.is_none() {
                if let Some((source, reason)) = self
                    .editor
                    .as_ref()
                    .filter(|editor| editor.opening == save.opening)
                    .and_then(|editor| {
                        editor
                            .failure
                            .clone()
                            .map(|reason| (editor.failure_source.clone(), reason))
                    })
                {
                    self.set_save_error(source, reason);
                }
            }
        } else {
            if !self.panel_open() && !current && self.queued_save.is_none() {
                if let Some(editor) = self.find_editor_mut(|e| e.opening == save.opening) {
                    editor.set_failure(StoredFailure::Static("These settings changed while the earlier save was running and still need to be saved."));
                }
            }
            if current && self.queued_save.is_none() {
                self.editor = None;
                self.clear_all_errors();
                if save.connect && self.panel_open() && !self.closing {
                    self.connect(save.location.id.clone());
                }
            }
            if self.retained.get(&save.location.id).is_some_and(|editor| {
                editor.opening == save.opening
                    && editor.revision == save.revision
                    && editor.location() == save.location
            }) && !self
                .queued_save
                .as_ref()
                .is_some_and(|queued| queued.opening == save.opening)
            {
                self.retained.remove(&save.location.id);
            }
        }
        if let Some(queued) = self.queued_save.take() {
            self.dispatch_save(queued);
        }
        true
    }

    pub(crate) fn unconfirmed(&mut self, identity: Option<SubmissionId>) {
        if identity.is_some_and(|identity| {
            !self
                .active_save
                .as_ref()
                .is_some_and(|save| save.identity == identity)
                && self.connect_receipt != Some(identity)
        }) {
            return;
        }
        let stopped_key = "The network helper stopped before confirming the result";
        let stopped = ui::text(stopped_key);
        if let Some(save) = self.active_save.as_ref() {
            if identity.is_none_or(|identity| identity == save.identity) {
                let identity = save.identity;
                let queued = self.queued_save.take();
                self.owned_requests
                    .retain(|command| command.identity != identity);
                self.receive_owned(identity, Err(stopped.into()), Some(stopped_key));
                if let Some(queued) = queued {
                    let reason_key = "The network helper stopped before confirming the earlier save. These latest settings have not been sent and still need to be saved.";
                    let reason = ui::text(reason_key);
                    if let Some(editor) = self.find_editor_mut(|e| {
                        e.opening == queued.opening && e.revision == queued.revision
                    }) {
                        editor.set_failure(StoredFailure::Static(reason_key));
                    }
                    if self.editor.as_ref().is_some_and(|editor| {
                        editor.opening == queued.opening && editor.revision == queued.revision
                    }) {
                        self.set_save_error(Some(StoredFailure::Static(reason_key)), reason.into());
                    }
                }
            }
        }
        if let Some(connect) = self
            .connect_receipt
            .filter(|connect| identity.is_none_or(|identity| identity == *connect))
        {
            self.receive_owned(connect, Err(stopped.into()), Some(stopped_key));
        }
        self.cancel_connection();
    }

    fn hide(&mut self) {
        self.close_panel();
        self.cancel_connection();
        self.pending_paste = None;
        if !self.editor.as_ref().is_some_and(|editor| {
            self.active_save
                .as_ref()
                .is_some_and(|save| save.opening == editor.opening)
                || self
                    .queued_save
                    .as_ref()
                    .is_some_and(|save| save.opening == editor.opening)
        }) {
            self.editor = None;
            self.clear_save_error();
        }
    }
    pub(crate) fn reset_wheel(&mut self) {
        self.scroll.reset_wheel();
    }
    pub fn received(&mut self, reply: Result<Reply, String>) {
        match reply {
            Ok(reply) => {
                if self.transport_failed && self.save_error.is_none() {
                    self.error_source = None;
                    self.error.clear();
                    self.transport_failed = false;
                }
                if let Some(found) = reply.found.clone() {
                    self.servers = Some(found);
                    self.searching = false;
                }
                if let Some(shares) = reply.shares.clone() {
                    self.shares = Some(shares);
                    self.listing_shares = false;
                }
                let hosts = if reply.hosts_refreshed {
                    self.notes = reply.discovery_notes.join(" ");
                    reply.hosts
                } else {
                    self.stable_rows
                        .pending()
                        .map_or_else(|| self.hosts.clone(), |update| update.hosts.clone())
                };
                if let Some(error) = reply.error.filter(|_| self.save_error.is_none()) {
                    self.error_source = None;
                    self.error = error;
                    self.answered_serial = None;
                }
                if let Some(update) = self.stable_rows.offer(Observation {
                    connections: reply.connections,
                    hosts,
                }) {
                    self.apply_observation(update);
                }
            }
            Err(error) => {
                if self.save_error.is_none() {
                    self.error_source = None;
                    self.error = error;
                }
                self.transport_failed = true;
                self.pending_paste = None;
                if let Some(auth) = &mut self.native_auth {
                    auth.clear();
                }
            }
        }
    }

    fn apply_observation(&mut self, update: Observation) {
        let content_changed = self.connections != update.connections || self.hosts != update.hosts;
        self.connections = update.connections;
        self.hosts = update.hosts;
        let serial = self
            .current()
            .and_then(|c| c.question.as_ref())
            .map(|q| q.serial);
        if self.question_serial != serial {
            if self.editor.is_none() {
                self.scroll.reset();
            }
            self.question_serial = serial;
            self.answered_serial = None;
            self.answer = Field::secret();
        }
        self.sync_native_auth();
        if content_changed {
            self.scroll.reset_wheel();
        }
    }

    pub(crate) fn pointer(&mut self, over: bool) -> bool {
        if let Some(update) = self.stable_rows.pointer(over) {
            self.apply_observation(update);
            true
        } else {
            false
        }
    }

    pub(crate) fn press(&mut self, control: usize) {
        if let Some(identity) = self.control_id(control) {
            self.stable_rows.press(identity);
        }
    }

    pub(crate) fn connection_control(index: usize) -> usize {
        Control::Connection(index).id()
    }

    pub(crate) fn release(&mut self, control: Option<usize>) -> bool {
        let Some(pressed) = self.stable_rows.release() else {
            return false;
        };
        control.is_some_and(|control| {
            self.enabled(control) && self.control_id(control) == Some(pressed)
        })
    }

    pub fn current(&self) -> Option<&Connection> {
        let id = self.selected.as_ref()?;
        self.connections.iter().find(|c| &c.location.id == id)
    }
    #[cfg(test)]
    pub(crate) fn assume_settled(&mut self) {
        self.pointer(false);
    }

    pub fn panel_open(&self) -> bool {
        self.panel.is_some()
    }
    /// Opening identity kept across page transitions until close and replaced on next open, so
    /// semantic inventory can distinguish the same panel opening from a new one.
    pub fn panel_identity(&self) -> Option<u64> {
        self.panel
    }
    fn live_current(&self) -> Option<&Connection> {
        let id = self.selected.as_ref()?;
        let connections = self
            .stable_rows
            .pending()
            .map_or(&self.connections, |update| &update.connections);
        connections.iter().find(|c| &c.location.id == id)
    }

    /// The identity the inventory publishes for this opening of the panel.
    /// The window's scope names its modal by it and the panel's own node
    /// carries it, so a reader can go from the one to the other.
    pub fn panel_control_id(&self) -> Option<String> {
        self.panel.map(|identity| format!("network-{identity}"))
    }
    pub fn panel_title(&self) -> &'static str {
        if self.editor.as_ref().is_some_and(|e| e.hosts_open) {
            ui::text("Choose a configured SSH host")
        } else if self.editor.as_ref().is_some_and(|e| e.found_open) {
            ui::text("Choose a file server on this network")
        } else if self.editor.is_some() {
            ui::text("Add / edit network location")
        } else {
            ui::text("Network Locations")
        }
    }
    /// Stable semantic-inventory ID from control/identity rather than layout position:
    /// network-control-<n>, network-connection-<id>, network-host-<alias>, or
    /// network-question-<id>-<serial>-<n> (prevents press inheritance across questions).
    /// Returns None for missing rows or names that cannot form a bounded identity so one row cannot
    /// invalidate the inventory.
    pub fn control_id(&self, control: usize) -> Option<String> {
        let identity = match Control::from_id(control) {
            Some(
                Control::NativeField(_)
                | Control::NativeAnonymous
                | Control::NativeAccept
                | Control::NativeCancel,
            ) => {
                let auth = self.native_auth.as_ref()?;
                format!(
                    "network-native-{}-{}-{control}",
                    auth.binding.bookmark, auth.receipt.0
                )
            }
            Some(Control::Found(index)) => {
                format!("network-found-{}", self.found_rows().get(index)?)
            }
            Some(Control::Host(index)) => format!("network-host-{}", self.hosts.get(index)?),
            Some(Control::Connection(index)) => {
                format!(
                    "network-connection-{}",
                    self.connections.get(index)?.location.id
                )
            }
            Some(Control::QuestionAccept | Control::QuestionCancel | Control::QuestionAnswer) => {
                let current = self.current()?;
                format!(
                    "network-question-{}-{}-{control}",
                    current.location.id,
                    current.question.as_ref()?.serial
                )
            }
            _ => format!("network-control-{control}"),
        };
        (identity.len() <= seeddesk_app_ui::inventory::MAX_CONTROL_ID_BYTES
            && !identity.chars().any(char::is_control))
        .then_some(identity)
    }
    pub(crate) fn control_value(
        &self,
        control: Control,
    ) -> Option<seeddesk_app_ui::inventory::Value> {
        match control {
            Control::NativeAccept | Control::NativeCancel => {
                self.current().and_then(|c| self.native_value(c))
            }
            Control::Connection(index) => self
                .connections
                .get(index)
                .and_then(|c| self.native_value(c)),
            _ => None,
        }
    }
    /// Put the panel in front of the window, or leave it there: an opening
    /// keeps its identity across the pages it moves between.
    fn open_panel(&mut self) {
        if self.panel.is_some() {
            return;
        }
        self.panel = Some(next_id(&NEXT_PANEL, "network panel identity exhausted"));
    }
    /// Take the panel down, ending this opening of it. The window does this
    /// itself once the location the panel was opened to reach is connected,
    /// which is why it is public.
    pub fn close_panel(&mut self) {
        self.panel = None;
        if let Some(auth) = &mut self.native_auth {
            auth.clear();
        }
        self.pending_paste = None;
        self.stable_rows.release();
        self.pointer(false);
    }
    /// The same focus state the panel paints and uses to route text input.
    pub fn field_focused(&self, control: usize) -> Option<bool> {
        self.control_field_focused(Control::from_id(control)?)
    }
    pub(crate) fn control_field_focused(&self, control: Control) -> Option<bool> {
        let enabled = self.panel_open() && self.control_enabled(control);
        match control {
            Control::EditorField(index) => self
                .editor
                .as_ref()
                .map(|editor| enabled && editor.focus == index),
            Control::QuestionAnswer => Some(enabled && self.native_auth.is_none()),
            Control::NativeField(index) => self
                .native_auth
                .as_ref()
                .map(|auth| enabled && auth.focus == index),
            _ => None,
        }
    }
    pub fn row_selected(&self, control: usize) -> Option<bool> {
        self.control_row_selected(Control::from_id(control)?)
    }
    pub(crate) fn control_row_selected(&self, control: Control) -> Option<bool> {
        let Control::Connection(index) = control else {
            return None;
        };
        if !self.panel_open() {
            return None;
        }
        self.connections
            .get(index)
            .map(|connection| self.selected.as_ref() == Some(&connection.location.id))
    }
    pub fn enabled(&self, control: usize) -> bool {
        Control::from_id(control).is_none_or(|control| self.control_enabled(control))
    }
    pub fn connection_enabled(&self, index: usize) -> bool {
        self.control_enabled(Control::Connection(index))
    }
    pub(crate) fn control_enabled(&self, control: Control) -> bool {
        if let Some(update) = self.stable_rows.pending() {
            let still_present = match control {
                Control::Found(index) => index < self.found_rows().len(),
                Control::Host(index) => self
                    .hosts
                    .get(index)
                    .is_some_and(|host| update.hosts.contains(host)),
                Control::Connection(index) => self.connections.get(index).is_some_and(|shown| {
                    update
                        .connections
                        .iter()
                        .any(|live| live.location.id == shown.location.id)
                }),
                Control::NativeField(_)
                | Control::NativeAnonymous
                | Control::NativeAccept
                | Control::NativeCancel => self.native_asking(),
                Control::QuestionAccept | Control::QuestionCancel | Control::QuestionAnswer => {
                    self.current().is_some_and(|shown| {
                        update.connections.iter().any(|live| {
                            live.location.id == shown.location.id && live.question == shown.question
                        })
                    })
                }
                _ => true,
            };
            if !still_present {
                return false;
            }
        }
        if matches!(control, Control::SaveAndConnect | Control::SaveDisconnected)
            && self.active_save.as_ref().is_some_and(|save| {
                self.editor.as_ref().is_some_and(|editor| {
                    editor.opening == save.opening && editor.revision == save.revision
                })
            })
        {
            return false;
        }
        let current = self.live_current();
        match control {
            Control::ReadOnly => self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.location().transport() == Transport::Sshfs),
            Control::Connect => current
                .is_some_and(|c| !matches!(c.state, State::Connecting | State::Disconnecting)),
            Control::Disconnect => current.is_some_and(|c| {
                owns_mount(c) || matches!(c.state, State::Connecting | State::NeedsAuthentication)
            }),
            Control::Edit | Control::Forget => current.is_some_and(|c| {
                !owns_mount(c)
                    && matches!(
                        c.state,
                        State::Disconnected | State::Unavailable | State::NeedsAuthentication
                    )
            }),
            Control::CopyLocalPath => current.is_some_and(|c| {
                c.location.transport() == Transport::Sshfs
                    || (c.state == State::Connected && !c.local_path.as_os_str().is_empty())
            }),
            Control::CopyRemoteAddress => current.is_some(),
            Control::OpenTerminal => current.is_some_and(|c| {
                c.state == State::Connected && !c.local_path.as_os_str().is_empty()
            }),
            Control::NativeField(index) => {
                self.native_asking()
                    && self
                        .native_auth
                        .as_ref()
                        .is_some_and(|auth| auth.binding.flags[index] && !auth.anonymous)
            }
            Control::NativeAnonymous => {
                self.native_asking()
                    && self
                        .native_auth
                        .as_ref()
                        .is_some_and(|auth| auth.binding.flags[3])
            }
            Control::NativeAccept | Control::NativeCancel => self.native_asking(),
            Control::QuestionAccept | Control::QuestionCancel | Control::QuestionAnswer => current
                .and_then(|c| c.question.as_ref())
                .is_some_and(|q| self.answered_serial != Some(q.serial)),
            Control::ConnectionsPrev => self.page > 0,
            Control::ConnectionsNext => (self.page + 1) * PAGE < self.connections.len(),
            Control::HostsPrev => self.editor.as_ref().is_some_and(|e| e.host_page > 0),
            Control::HostsNext => self
                .editor
                .as_ref()
                .is_some_and(|e| (e.host_page + 1) * HOST_PAGE < self.hosts.len()),
            Control::ToggleFound => self.editor.as_ref().is_some_and(|e| !e.hosts_open),
            Control::SearchAgain => {
                self.editor.as_ref().is_some_and(|e| e.found_open)
                    && !self.searching
                    && !self.listing_shares
            }
            Control::Found(index) => {
                !self.searching && !self.listing_shares && index < self.found_rows().len()
            }
            _ => true,
        }
    }
    pub fn can_disconnect(&self, index: usize) -> bool {
        self.connection_enabled(index)
            && self
                .connections
                .get(index)
                .is_some_and(|c| sidebar_action(c).is_some())
    }

    /// Disconnects the saved location at index from its sidebar row and leaves the panel closed,
    /// avoiding an extra modal after an explicit row action.
    pub fn disconnect(&mut self, index: usize) {
        self.cancel_connection();
        if !self.can_disconnect(index) {
            return;
        }
        let Some(id) = self.connections.get(index).map(|c| c.location.id.clone()) else {
            return;
        };
        self.clear_error();
        self.selected = Some(id.clone());
        self.open_when_connected = None;
        self.requests.push(Request::Disconnect { id });
    }

    pub fn show(&mut self) {
        self.scroll.reset();
        self.open_panel();
        self.cancel_connection();
        if self.editor.is_none() {
            if let Some(id) = self
                .retained
                .iter()
                .find(|(_, editor)| editor.failure.is_some())
                .map(|(id, _)| id.clone())
                .or_else(|| self.retained.keys().next().cloned())
            {
                self.editor = self.retained.remove(&id);
            }
        }
        if let Some(reason) = self
            .editor
            .as_ref()
            .and_then(|editor| editor.failure.clone())
        {
            self.save_error = Some(reason.clone());
            self.error = reason;
        } else if self.save_error.is_none() {
            self.clear_error();
        }
        self.requests.push(Request::List);
    }
    pub fn open(&mut self, index: usize) {
        self.cancel_connection();
        if !self.connection_enabled(index) {
            return;
        }

        self.retain_editor();
        self.clear_save_error();
        if let Some((id, connected, attempt)) = self.connections.get(index).map(|c| {
            (
                c.location.id.clone(),
                c.state == State::Connected,
                c.native.as_ref().map(|native| native.attempt.clone()),
            )
        }) {
            self.scroll.reset();
            self.clear_error();
            self.selected = Some(id.clone());
            if !connected {
                self.open_panel();
                self.connect(id);
            } else {
                self.open_when_connected = Some(id);
                self.connection_confirmed = true;
                self.native_connect_attempt = attempt;
            }
        }
    }
    /// A connected location that could not be opened from what is known is
    /// asked about at once rather than at the next look.
    pub(crate) fn look_again(&mut self) {
        if self.navigation_authorized() {
            self.requests.push(Request::List);
        }
    }
    pub fn edit(&mut self, existing: bool) {
        self.cancel_connection();
        self.scroll.reset();
        let location = if existing {
            self.current().map(|c| c.location.clone())
        } else {
            None
        };
        if self.editor.as_ref().is_some_and(|editor| {
            !existing && editor.submitted
                || location
                    .as_ref()
                    .is_some_and(|location| location.id == editor.id)
        }) {
            self.open_panel();
            return;
        }
        self.retain_editor();
        let retained_id = location
            .as_ref()
            .map(|location| location.id.clone())
            .or_else(|| {
                self.retained
                    .values()
                    .filter(|editor| {
                        !self
                            .connections
                            .iter()
                            .any(|connection| connection.location.id == editor.id)
                    })
                    .min_by_key(|editor| editor.opening)
                    .map(|editor| editor.id.clone())
            });
        if let Some(editor) = retained_id.and_then(|id| self.retained.remove(&id)) {
            self.save_error_source = editor.failure_source.clone();
            self.error_source = self.save_error_source.clone();
            self.save_error = editor.failure.clone();
            self.error = editor.failure.clone().unwrap_or_default();
            self.editor = Some(editor);
            self.open_panel();
            return;
        }
        let id = location.as_ref().map(|l| l.id.clone()).unwrap_or_else(|| {
            use std::io::Read;
            let mut bytes = [0; 16];
            if std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut bytes))
                .is_err()
            {
                return String::new();
            }
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        });
        let field = |pick: fn(&Location) -> &str| {
            Field::new(
                location
                    .as_ref()
                    .map_or_else(String::new, |l| pick(l).into()),
            )
        };
        self.editor = Some(Editor {
            opening: next_id(&NEXT_PANEL, "network editor identity exhausted"),
            revision: 0,
            submitted: false,
            failure: None,
            failure_source: None,
            id,
            fields: [
                field(|l| &l.server),
                field(|l| &l.folder),
                field(|l| &l.name),
            ],
            focus: 0,
            read_only: location.as_ref().is_some_and(|l| l.read_only),
            on_session_start: location.as_ref().is_some_and(|l| l.on_session_start),
            host_page: 0,
            hosts_open: false,
            found_open: false,
        });
        self.open_panel();
        self.clear_all_errors();
        self.requests.push(Request::Hosts);
    }
    fn search_network(&mut self) {
        self.searching = true;
        self.servers = None;
        self.requests.push(Request::Servers);
    }
    fn shares_page(&self) -> Option<&Shares> {
        let server = self.editor.as_ref().filter(|e| e.found_open)?.fields[0].text();
        self.shares
            .as_ref()
            .filter(|shares| shares.server == server.trim())
    }
    fn found_rows(&self) -> Vec<String> {
        if let Some(shares) = self.shares_page() {
            return shares.names.clone();
        }
        self.servers
            .iter()
            .flatten()
            .map(|found| format!("{} — {}", found.name, protocol_name(&found.server)))
            .collect()
    }
    fn pick_found(&mut self, index: usize) {
        if let Some(server) = self
            .shares_page()
            .and_then(|shares| Some(format!("{}{}", shares.server, shares.names.get(index)?)))
        {
            if let Some(editor) = &mut self.editor {
                editor.fields[0].set(server);
                editor.found_open = false;
            }
            self.shares = None;
            return;
        }
        let Some(found) = self.servers.as_ref().and_then(|s| s.get(index)).cloned() else {
            return;
        };
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.fields[0].set(found.server.clone());
        editor.fields[1].set(found.folder.clone());
        if editor.fields[2].text().trim().is_empty() {
            editor.fields[2].set(found.name.clone());
        }
        if found.server.starts_with("smb://") && found.server.ends_with('/') {
            self.shares = None;
            self.listing_shares = true;
            self.requests.push(Request::Shares {
                server: found.server,
            });
        } else {
            editor.found_open = false;
        }
    }
    pub fn click(&mut self, control: usize) {
        let Some(control) = Control::from_id(control) else {
            return;
        };
        self.click_control(control);
    }
    fn click_control(&mut self, control: Control) {
        if !self.control_enabled(control) {
            return;
        }
        if self.save_error.is_none() {
            self.clear_error();
        }
        match control {
            Control::Close => {
                if self.editor.is_none() && self.native_asking() {
                    self.click_control(Control::NativeCancel);
                }
                self.hide();
            }
            Control::Add => self.edit(false),
            Control::Connect => {
                if let Some(c) = self.live_current() {
                    let id = c.location.id.clone();
                    self.connect(id);
                }
            }
            Control::Disconnect => {
                if let Some(c) = self.live_current() {
                    self.requests.push(Request::Disconnect {
                        id: c.location.id.clone(),
                    });
                }
            }
            Control::Edit => self.edit(true),
            Control::Forget => {
                if let Some(c) = self.live_current() {
                    self.requests.push(Request::Forget {
                        id: c.location.id.clone(),
                    });
                }
            }
            Control::CopyLocalPath => {
                self.copy = self
                    .live_current()
                    .map(|c| c.local_path.to_string_lossy().into_owned());
            }
            Control::CopyRemoteAddress => {
                self.copy = self.live_current().map(|c| c.location.remote_address());
            }
            Control::OpenTerminal => {
                self.terminal = self
                    .live_current()
                    .filter(|c| c.state == State::Connected)
                    .map(|c| c.local_path.clone());
            }
            Control::EditorField(index) => {
                if let Some(editor) = &mut self.editor {
                    editor.focus = index;
                }
            }
            Control::ReadOnly => {
                if let Some(editor) = &mut self.editor {
                    editor.read_only = !editor.read_only;
                }
                self.edited();
            }
            Control::OnSessionStart => {
                if let Some(editor) = &mut self.editor {
                    editor.on_session_start = !editor.on_session_start;
                }
                self.edited();
            }
            Control::SaveAndConnect => self.save(true),
            Control::SaveDisconnected => self.save(false),
            Control::ToggleHosts => {
                self.scroll.reset();
                if let Some(editor) = &mut self.editor {
                    editor.hosts_open = !editor.hosts_open;
                }
            }
            Control::HostsPrev | Control::HostsNext => {
                self.scroll.reset();
                if let Some(editor) = &mut self.editor {
                    if control == Control::HostsPrev {
                        editor.host_page = editor.host_page.saturating_sub(1);
                    } else if (editor.host_page + 1) * HOST_PAGE < self.hosts.len() {
                        editor.host_page += 1;
                    }
                }
            }
            Control::ToggleFound => {
                self.scroll.reset();
                let open = self.editor.as_ref().is_some_and(|e| !e.found_open);
                if let Some(editor) = &mut self.editor {
                    editor.found_open = open;
                }
                self.shares = None;
                if open && self.servers.is_none() && !self.searching {
                    self.search_network();
                }
            }
            Control::SearchAgain => {
                self.scroll.reset();
                self.shares = None;
                self.search_network();
            }
            Control::Found(index) => {
                self.scroll.reset();
                self.pick_found(index);
                self.edited();
            }
            Control::Host(index) => {
                self.scroll.reset();
                if let Some(host) = self.hosts.get(index) {
                    if let Some(editor) = &mut self.editor {
                        editor.fields[0].set(host.clone());
                        editor.hosts_open = false;
                    }
                }
                self.edited();
            }
            Control::RefreshHosts => self.requests.push(Request::Hosts),
            Control::NativeField(index) => {
                if let Some(auth) = &mut self.native_auth {
                    auth.focus = index;
                }
            }
            Control::NativeAnonymous => {
                if let Some(auth) = &mut self.native_auth {
                    let anonymous = !auth.anonymous;
                    auth.clear();
                    auth.anonymous = anonymous;
                }
                self.pending_paste = None;
            }
            Control::NativeAccept | Control::NativeCancel => {
                let cancel = control == Control::NativeCancel;
                if let Some(auth) = &mut self.native_auth {
                    let binding = &auth.binding;
                    let field = |index: usize| {
                        if binding.flags[index] && !auth.anonymous {
                            auth.fields[index].text().into()
                        } else {
                            String::new()
                        }
                    };
                    let answer = if cancel {
                        native::AuthAnswer::Cancel
                    } else {
                        native::AuthAnswer::Credentials {
                            username: field(0),
                            domain: field(1),
                            password: field(2),
                            anonymous: auth.anonymous,
                        }
                    };
                    self.requests.push(Request::NativeAnswer {
                        id: binding.bookmark.clone(),
                        attempt: binding.attempt.clone(),
                        mount: binding.mount.clone(),
                        serial: binding.serial,
                        answer,
                    });
                    auth.clear();
                    auth.answered = true;
                    self.pending_paste = None;
                    if cancel {
                        self.cancel_connection();
                    }
                }
            }
            Control::QuestionAccept | Control::QuestionCancel => {
                let accept = control == Control::QuestionAccept;
                if let Some(c) = self.current() {
                    if let Some(q) = &c.question {
                        let serial = q.serial;
                        self.requests.push(Request::Answer {
                            id: c.location.id.clone(),
                            serial: q.serial,
                            answer: accept.then(|| {
                                if q.confirmation {
                                    "yes".into()
                                } else {
                                    self.answer.text().into()
                                }
                            }),
                        });
                        self.answered_serial = Some(serial);
                        self.answer.set("");
                        if !accept {
                            self.open_when_connected = None;
                        }
                    }
                }
            }
            Control::ConnectionsPrev | Control::ConnectionsNext => {
                self.scroll.reset();
                if control == Control::ConnectionsPrev {
                    self.page = self.page.saturating_sub(1);
                } else if (self.page + 1) * PAGE < self.connections.len() {
                    self.page += 1;
                }
            }
            Control::Connection(index) => {
                self.scroll.reset();
                if let Some(c) = self.connections.get(index) {
                    self.selected = Some(c.location.id.clone());
                    self.open_when_connected = None;
                    self.answer = Field::secret();
                    self.sync_native_auth();
                }
            }
            Control::QuestionAnswer | Control::ScrollUp | Control::ScrollDown => {}
        }
    }
    fn save(&mut self, connect: bool) {
        self.cancel_connection();
        let Some(editor) = &self.editor else {
            return;
        };
        let location = editor.location();
        if let Err(error) = location.validate() {
            self.error_source = None;
            self.error = error;
            return;
        }
        self.selected = Some(location.id.clone());
        let save = Save {
            identity: SubmissionId::next(),
            opening: editor.opening,
            revision: editor.revision,
            location,
            connect,
        };
        if let Some(editor) = &mut self.editor {
            editor.submitted = true;
            editor.failure_source = None;
            editor.failure = None;
        }
        self.clear_all_errors();
        if self.active_save.is_some() {
            self.queued_save = Some(save);
        } else {
            self.dispatch_save(save);
        }
    }
    fn field_target(&self) -> Option<(String, usize, Option<u64>)> {
        if let Some(editor) = &self.editor {
            Some((editor.id.clone(), editor.focus, None))
        } else if self.native_asking() {
            let auth = self.native_auth.as_ref()?;
            (!auth.anonymous && auth.binding.flags[auth.focus]).then(|| {
                (
                    self.control_id(Control::NativeField(auth.focus).id())
                        .expect("native field identity"),
                    auth.focus,
                    Some(auth.binding.serial),
                )
            })
        } else {
            self.current().and_then(|c| {
                c.question
                    .as_ref()
                    .filter(|q| self.answered_serial != Some(q.serial))
                    .map(|q| (c.location.id.clone(), 0, Some(q.serial)))
            })
        }
    }
    pub fn paste(&mut self, text: &str) -> bool {
        let Some(target) = self.pending_paste.take() else {
            return false;
        };
        if !self.panel_open() || self.field_target().as_ref() != Some(&target) {
            return false;
        }
        let changed = self.active_field_mut().insert(text);
        if changed && self.editor.is_some() {
            self.edited();
        }
        changed
    }
    pub fn key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
    ) -> Option<crate::app::WindowClipboard> {
        if key == Key::Escape {
            if self.editor.is_none() && self.native_asking() {
                self.click_control(Control::NativeCancel);
            }
            self.hide();
            return None;
        }
        if self.editor.as_ref().is_some_and(Editor::choosing) {
            return None;
        }
        if key == Key::Enter {
            if self.editor.is_some() {
                if self.control_enabled(Control::SaveAndConnect) {
                    self.save(true);
                }
            } else if self.native_auth.is_some() {
                self.click_control(Control::NativeAccept);
            } else if self.current().is_some_and(|c| c.question.is_some()) {
                self.click_control(Control::QuestionAccept);
            } else {
                self.click_control(Control::Connect);
            }
            return None;
        }
        let target = self.field_target();
        let field = if let Some(editor) = &mut self.editor {
            if key == Key::Tab {
                editor.focus = (editor.focus + 1) % 3;
                return None;
            }
            &mut editor.fields[editor.focus]
        } else if let Some(auth) = &mut self.native_auth {
            target.as_ref()?;
            if key == Key::Tab {
                for offset in 1..=3 {
                    let next = (auth.focus + offset) % 3;
                    if auth.binding.flags[next] {
                        auth.focus = next;
                        break;
                    }
                }
                self.pending_paste = None;
                return None;
            }
            &mut auth.fields[auth.focus]
        } else if target.is_some() {
            &mut self.answer
        } else {
            return None;
        };
        let previous = field.text().to_owned();
        if let Some(command) = crate::keys::text_field_key(key, text, modifiers) {
            if let crate::field::Outcome::Command(command) = field.key(command, modifiers) {
                use crate::app::WindowClipboard;
                use seeddesk_ui::TextFieldCommand;
                let result = match command {
                    TextFieldCommand::Copy if !field.is_secret() => {
                        Some(WindowClipboard::Offer(field.selected().into()))
                    }
                    TextFieldCommand::Cut if !field.is_secret() => {
                        Some(WindowClipboard::Took(field.take_selection()))
                    }
                    TextFieldCommand::Paste => {
                        self.pending_paste = target;
                        Some(WindowClipboard::Wanted)
                    }
                    _ => None,
                };
                if field.text() != previous {
                    self.edited();
                }
                return result;
            }
        } else if key == Key::Character && !modifiers.control && !modifiers.logo && !modifiers.alt {
            if let Some(text) = text {
                field.insert(text);
            }
        }
        if field.text() != previous {
            self.edited();
        }
        None
    }
}

/// True only when this session mounted the location; only session-owned mounts offer a row
/// Disconnect button (row click connects; connecting/disconnecting states ignore presses).
fn owns_mount(connection: &Connection) -> bool {
    if connection.location.transport() == Transport::Sshfs {
        connection.mount_identity.is_some()
    } else {
        connection
            .native
            .as_ref()
            .is_some_and(|native| native.mount.is_some())
    }
}

pub fn sidebar_action(connection: &Connection) -> Option<&'static str> {
    (owns_mount(connection)
        && if connection.location.transport() == Transport::Sshfs {
            connection.state == State::Connected
        } else {
            connection.state != State::Disconnecting
        })
    .then_some(ui::text("Disconnect"))
}

/// Returns the saved location containing directory for sidebar marking; a remote mount is not a
/// local partition, so disk/device checks cannot identify it.
pub fn location_of(app: &App, directory: &std::path::Path) -> Option<usize> {
    app.network.connections.iter().position(|connection| {
        if connection.location.transport() != Transport::Sshfs {
            return connection
                .native
                .as_ref()
                .and_then(|native| native.mount.as_ref())
                .is_some_and(|mount| {
                    app.remote_place(directory)
                        .is_some_and(|place| place.mount.handle == mount.handle)
                });
        }
        connection.mount_identity.is_some()
            && !connection.local_path.as_os_str().is_empty()
            && crate::files::contains(&connection.local_path, directory)
    })
}

// Single-pass body-local layout (starting at y=0) instead of hand-counted window offsets: scroll
// extent, clip, drawing, and hit-testing share one pass so every reported control is actually
// drawn.

/// How wide the card is at most. A form of three fields reads badly across a
/// wide screen; past this the card stays put and the window shows through.
const CARD_WIDTH: i32 = 620;
fn header_height() -> i32 {
    seeddesk_ui::appearance::metric(46)
}
fn card_padding() -> i32 {
    seeddesk_ui::appearance::metric(16)
}
fn control_height() -> i32 {
    theme::field_height()
}
fn row_gap() -> i32 {
    seeddesk_ui::appearance::metric(10)
}
fn label_height() -> i32 {
    seeddesk_ui::appearance::metric(20)
}
fn detail_line_height() -> i32 {
    seeddesk_ui::appearance::metric(18)
}
fn section_height() -> i32 {
    seeddesk_ui::appearance::metric(26)
}
const PAGE: usize = 6;
const HOST_PAGE: usize = 6;

fn protocol_name(server: &str) -> &'static str {
    if server.starts_with("smb://") {
        "SMB"
    } else if server.starts_with("https://") {
        "WebDAV"
    } else if server.starts_with("nfs://") {
        "NFS"
    } else {
        "SSH"
    }
}

/// Single-pass geometry for the whole panel: card, header, body, scroll clip,
/// and body content, computed once per frame or inspection pass.
struct PanelLayout {
    card: Rect,
    header: Rect,
    body: Rect,
    clip: Rect,
    extent: Extent,
    maximum: i32,
    offset: i32,
    content: Content,
}

impl PanelLayout {
    fn compute(app: &App) -> Self {
        let area = app.area();
        let width = CARD_WIDTH.min((area.width - 24).max(0));
        let room = (area.height - 24).max(0);
        let least = header_height().min(room);
        let content = content_for(app, (width - 2 * card_padding()).max(1));
        let frame = header_height() + 2 * (card_padding() - 4);
        let steady = (frame + content.height - content.detail_height).clamp(least, room);
        let wanted = (frame + content.height).clamp(least, room);
        let anchored = Rect::centred_in(area, width, steady);
        let lowest_top = area.y + area.height - 12 - wanted;
        let top = anchored.y.min(lowest_top).max(area.y + 12);
        let card = Rect::new(anchored.x, top, width, wanted);
        let (header, below) = card.split_top(header_height());
        let body = below.inset_xy(card_padding(), card_padding() - 4);
        let clip = if content.height > body.height {
            Rect::new(
                body.x,
                body.y,
                body.width,
                (body.height - control_height() - row_gap()).max(0),
            )
        } else {
            body
        };
        let extent = Extent::pixels(content.height, clip.height);
        let pixels = |length: usize| i32::try_from(length).unwrap_or(i32::MAX);
        Self {
            card,
            header,
            body,
            clip,
            extent,
            maximum: pixels(extent.furthest()),
            offset: pixels(app.network.scroll.within(extent)),
            content,
        }
    }

    fn placed_controls(&self, app: &App) -> Vec<(Control, Rect, String)> {
        let close_width = label_button_width(app, ui::text("Close"));
        let mut controls = vec![(
            Control::Close,
            Rect::new(
                self.header.right() - card_padding() - close_width,
                self.header.centre_y() - control_height() / 2,
                close_width,
                control_height(),
            ),
            ui::text("Close").into(),
        )];
        for &(control, area, ref label) in &self.content.controls {
            let placed = area.offset(self.body.x, self.body.y - self.offset);
            if placed.intersect(self.clip) == placed {
                controls.push((control, placed, label.clone()));
            }
        }
        let up_width = label_button_width(app, ui::text("Scroll up"));
        if self.offset > 0 {
            controls.push((
                Control::ScrollUp,
                Rect::new(
                    self.body.x,
                    self.body.bottom() - control_height(),
                    up_width,
                    control_height(),
                ),
                ui::text("Scroll up").into(),
            ));
        }
        if self.offset < self.maximum {
            let up = if self.offset > 0 {
                up_width + row_gap()
            } else {
                0
            };
            controls.push((
                Control::ScrollDown,
                Rect::new(
                    self.body.x + up,
                    self.body.bottom() - control_height(),
                    label_button_width(app, ui::text("Scroll down")),
                    control_height(),
                ),
                ui::text("Scroll down").into(),
            ));
        }
        controls
    }
}

/// Sizes card to content and centers it excluding the async detail text (refusal, then health
/// check), growing downward so Close and action buttons never shift under an aimed press.
pub fn panel(app: &App) -> Rect {
    PanelLayout::compute(app).card
}

pub(crate) fn panel_controls(app: &App) -> (Rect, Vec<(Control, Rect, String)>) {
    let layout = PanelLayout::compute(app);
    let controls = layout.placed_controls(app);
    (layout.card, controls)
}

/// One piece of text the panel draws that is not a control's own label.
struct Line {
    area: Rect,
    text: String,
    size: LineSize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineSize {
    Section,
    Label,
    Detail,
}

/// Everything the panel holds, in the body's own coordinates, and how tall
/// all of it is.
struct Content {
    controls: Vec<(Control, Rect, String)>,
    lines: Vec<Line>,
    height: i32,
    /// Excluded from vertical centering so async detail updates don't shift controls above.
    detail_height: i32,
}

/// Declarative single-pass body builder shared across the panel's pages.
struct BodyBuilder<'a> {
    app: &'a App,
    width: i32,
    y: i32,
    controls: Vec<(Control, Rect, String)>,
    lines: Vec<Line>,
}

impl<'a> BodyBuilder<'a> {
    fn new(app: &'a App, width: i32) -> Self {
        Self {
            app,
            width,
            y: 0,
            controls: Vec::new(),
            lines: Vec::new(),
        }
    }

    fn section(&mut self, text: &str) {
        self.lines.push(Line {
            area: Rect::new(0, self.y, self.width, section_height()),
            text: text.to_owned(),
            size: LineSize::Section,
        });
        self.y += section_height() + row_gap() / 2;
    }

    fn detail(&mut self, text: impl Into<String>, gap: i32) {
        self.lines.push(Line {
            area: Rect::new(0, self.y, self.width, detail_line_height()),
            text: text.into(),
            size: LineSize::Detail,
        });
        self.y += detail_line_height() + gap;
    }

    fn push(&mut self, control: Control, area: Rect, label: impl Into<String>) {
        self.controls.push((control, area, label.into()));
    }

    fn full_row(&mut self, control: Control, label: impl Into<String>, gap: i32) {
        self.push(
            control,
            Rect::new(0, self.y, self.width, control_height()),
            label,
        );
        self.y += control_height() + gap;
    }

    fn labeled_field(&mut self, control: Control, label: &str) {
        self.lines.push(Line {
            area: Rect::new(0, self.y, self.width, label_height()),
            text: label.into(),
            size: LineSize::Label,
        });
        self.push(
            control,
            Rect::new(0, self.y + label_height(), self.width, control_height()),
            label,
        );
        self.y += label_height() + control_height() + row_gap();
    }

    fn button_pair(&mut self, first: (Control, &str), second: (Control, &str), equal: bool) {
        let w1 = label_button_width(self.app, first.1);
        let w2 = label_button_width(self.app, second.1);
        let (w1, w2) = if equal {
            let max = w1.max(w2);
            (max, max)
        } else {
            (w1, w2)
        };
        self.push(first.0, Rect::new(0, self.y, w1, control_height()), first.1);
        self.push(
            second.0,
            Rect::new(w1 + row_gap(), self.y, w2, control_height()),
            second.1,
        );
        self.y += control_height() + row_gap();
    }

    fn finish(mut self, with_detail: bool) -> Content {
        let above = self.y;
        if with_detail {
            for line in wrapped_detail(self.app, self.width) {
                self.detail(line, 0);
            }
        }
        Content {
            controls: self.controls,
            lines: self.lines,
            height: self.y,
            detail_height: self.y - above,
        }
    }
}

fn content_for(app: &App, width: i32) -> Content {
    let n = &app.network;
    let mut b = BodyBuilder::new(app, width);
    if let Some(e) = &n.editor {
        if e.hosts_open {
            b.section(ui::text("Hosts your SSH configuration names"));
            let back = ui::text("Back to location");
            b.push(
                Control::ToggleHosts,
                Rect::new(0, b.y, label_button_width(app, back), control_height()),
                back,
            );
            b.y += control_height() + row_gap();
            for (i, host) in n
                .hosts
                .iter()
                .enumerate()
                .skip(e.host_page * HOST_PAGE)
                .take(HOST_PAGE)
            {
                let control = Control::Host(i);
                let label = if n.control_enabled(control) {
                    host.clone()
                } else {
                    format!("{} — {}", host, ui::text("Unavailable"))
                };
                b.full_row(control, label, row_gap() / 2);
            }
            if n.hosts.len() > HOST_PAGE {
                b.y += row_gap() / 2;
                b.button_pair(
                    (Control::HostsPrev, ui::text("Previous")),
                    (Control::HostsNext, ui::text("Next")),
                    true,
                );
            }
            if n.hosts.is_empty() {
                b.detail(
                    ui::text("Your SSH configuration names no hosts."),
                    row_gap(),
                );
            }
            return b.finish(true);
        }
        if e.found_open {
            let shares = n.shares_page();
            b.section(ui::text(if shares.is_some() || n.listing_shares {
                "Shares on this server"
            } else {
                "File servers on this network"
            }));
            b.button_pair(
                (Control::ToggleFound, ui::text("Back to location")),
                (Control::SearchAgain, ui::text("Search again")),
                false,
            );
            let status = if n.searching {
                Some(ui::text("Searching this network…").to_owned())
            } else if n.listing_shares {
                Some(ui::text("Reading this server's shares…").to_owned())
            } else if let Some(shares) = shares {
                shares.note.clone()
            } else if n.servers.as_ref().is_some_and(Vec::is_empty) {
                Some(ui::text("No file servers answered on this network.").to_owned())
            } else {
                None
            };
            if let Some(status) = status {
                b.detail(status, row_gap());
            }
            if !n.searching && !n.listing_shares {
                for (i, row) in n.found_rows().into_iter().enumerate() {
                    b.full_row(Control::Found(i), row, row_gap() / 2);
                }
            }
            return b.finish(true);
        }
        b.section(ui::text("Where the files are"));
        let side_buttons = [
            (Control::ToggleHosts, ui::text("Choose configured host")),
            (Control::RefreshHosts, ui::text("Refresh SSH hosts")),
            (Control::ToggleFound, ui::text("Find on this network")),
        ];
        let side = side_buttons
            .iter()
            .map(|(_, label)| label_button_width(app, label))
            .max()
            .unwrap_or(0);
        for (i, label) in [
            ui::text("Server or address"),
            ui::text("Remote folder (optional)"),
            ui::text("Saved name"),
        ]
        .iter()
        .enumerate()
        {
            // Only the server shares its row with the buttons that fill it in;
            // the rest of the form has the whole width.
            let field_width = if i == 0 {
                (width - side - row_gap()).max(80)
            } else {
                width
            };
            b.lines.push(Line {
                area: Rect::new(0, b.y, field_width, label_height()),
                text: (*label).to_owned(),
                size: LineSize::Label,
            });
            let field = Rect::new(0, b.y + label_height(), field_width, control_height());
            if i == 0 {
                for (row, &(control, text)) in side_buttons.iter().enumerate() {
                    b.push(
                        control,
                        Rect::new(
                            width - side,
                            field.y + row as i32 * (control_height() + row_gap() / 2),
                            side,
                            control_height(),
                        ),
                        text,
                    );
                }
            }
            b.push(Control::EditorField(i), field, *label);
            b.y = field.bottom() + row_gap();
            if i == 0 {
                b.y =
                    b.y.max(field.y + 3 * control_height() + row_gap() + row_gap() / 2);
            }
        }
        b.y += row_gap() / 2;
        b.section(ui::text("Connection preferences"));
        b.full_row(Control::ReadOnly, ui::text("Read only"), row_gap() / 2);
        b.full_row(
            Control::OnSessionStart,
            ui::text("Connect when this SeedDesk session starts"),
            row_gap(),
        );
        b.button_pair(
            (Control::SaveAndConnect, ui::text("Connect")),
            (Control::SaveDisconnected, ui::text("Save disconnected")),
            false,
        );
        return b.finish(true);
    }
    if let Some(auth) = &n.native_auth {
        b.section(ui::text("Sign in to this location"));
        b.detail(
            ui::text("Credentials are used only for this session."),
            row_gap(),
        );
        for (index, label) in [
            ui::text("Username (not saved)"),
            ui::text("Domain (not saved)"),
            ui::text("Password (not saved)"),
        ]
        .into_iter()
        .enumerate()
        {
            if auth.binding.flags[index] {
                b.labeled_field(Control::NativeField(index), label);
            }
        }
        if auth.binding.flags[3] {
            b.full_row(Control::NativeAnonymous, ui::text("Anonymous"), row_gap());
        }
        b.button_pair(
            (Control::NativeAccept, ui::text("Continue")),
            (Control::NativeCancel, ui::text("Cancel")),
            false,
        );
        if auth.answered {
            b.detail(ui::text("Waiting for the server…"), 0);
        }
        return b.finish(false);
    }
    if let Some(q) = n.current().and_then(|c| c.question.as_ref()) {
        b.section(ui::text("The server is asking"));
        for line in wrapped_detail(app, width) {
            b.detail(line, 0);
        }
        b.y += row_gap();
        if !q.confirmation {
            b.labeled_field(
                Control::QuestionAnswer,
                ui::text("Password or passphrase (not saved)"),
            );
        }
        let accept = ui::text(if q.confirmation { "Accept" } else { "Continue" });
        b.button_pair(
            (Control::QuestionAccept, accept),
            (Control::QuestionCancel, ui::text("Cancel")),
            false,
        );
        // The question's own text belongs to the question, not under the controls.
        return b.finish(false);
    }
    b.section(ui::text("Saved locations"));
    let add_label = ui::text("Add network location…");
    b.push(
        Control::Add,
        Rect::new(0, b.y, label_button_width(app, add_label), control_height()),
        add_label,
    );
    if n.connections.len() > PAGE {
        let step = label_button_width(app, ui::text("Previous"))
            .max(label_button_width(app, ui::text("Next")));
        b.push(
            Control::ConnectionsPrev,
            Rect::new(width - 2 * step - row_gap(), b.y, step, control_height()),
            ui::text("Previous"),
        );
        b.push(
            Control::ConnectionsNext,
            Rect::new(width - step, b.y, step, control_height()),
            ui::text("Next"),
        );
    }
    b.y += control_height() + row_gap();
    if n.connections.is_empty() {
        b.detail(ui::text("No saved locations yet."), row_gap());
    }
    for (i, c) in n
        .connections
        .iter()
        .enumerate()
        .skip(n.page * PAGE)
        .take(PAGE)
    {
        let label = format!(
            "{} — {}",
            c.location.name,
            if n.connection_enabled(i) {
                c.state.label()
            } else {
                ui::text("Unavailable")
            }
        );
        b.full_row(Control::Connection(i), label, row_gap() / 2);
    }
    b.y += row_gap();
    b.section(ui::text("What to do with the chosen location"));
    // The buttons are as wide as the words on them and wrap where they run
    // out of room, rather than being forced into a grid of four whose cells
    // cut the longer labels in half.
    let mut x = 0;
    for &(action, key) in &Control::ACTIONS {
        let label = ui::text(key);
        let button_width = label_button_width(app, label).min(width);
        if x > 0 && x + button_width > width {
            x = 0;
            b.y += control_height() + row_gap() / 2;
        }
        b.push(
            action,
            Rect::new(x, b.y, button_width, control_height()),
            label,
        );
        x += button_width + row_gap() / 2;
    }
    b.y += control_height() + row_gap();
    b.finish(true)
}

/// How wide a button carrying one label is: the words, with room around them,
/// and never narrower than a button a person can aim at.
fn label_button_width(app: &App, label: &str) -> i32 {
    theme::button_width(&app.text, label).max(seeddesk_ui::appearance::metric(76))
}

pub fn controls(app: &App) -> Vec<(usize, Rect, String)> {
    PanelLayout::compute(app)
        .placed_controls(app)
        .into_iter()
        .map(|(control, area, label)| (control.id(), area, label))
        .collect()
}

pub(crate) fn activate_control(app: &mut App, control: usize) {
    match Control::from_id(control) {
        Some(Control::ScrollUp) => {
            scroll(app, -6);
        }
        Some(Control::ScrollDown) => {
            scroll(app, 6);
        }
        Some(control) => app.network.click_control(control),
        None => {}
    }
}

fn detail(app: &App) -> String {
    let n = &app.network;
    if let Some(reason) = &n.save_error {
        return reason.clone();
    }
    if n.saving() {
        return ui::text("Saving the submitted settings… The fields remain editable.").into();
    }
    let question = n
        .current()
        .and_then(|c| c.question.as_ref())
        .filter(|_| n.editor.is_none());
    if let Some(question) = question {
        return if n.error.is_empty() {
            question.text.clone()
        } else {
            format!("{}\n\n{}", n.error, question.text)
        };
    }
    if !n.error.is_empty() {
        return n.error.clone();
    }
    if n.editor.is_some() {
        let help = ui::text("SSH: enter an alias or user@host. SMB/NAS: smb://server/share[/path]. WebDAV: https://server[:port]/dav/path. NFS: nfs://server/export[/path]. A blank folder opens the SSH home or the address's selected root; other folders open inside that root. Do not put credentials in addresses. Session-start connections try without prompting.");
        return if !n.notes.is_empty() {
            format!("{help}\n\n{}", n.notes)
        } else if n.hosts.is_empty() {
            format!(
                "{help}\n\n{}",
                ui::text("No configured SSH hosts found. You can type a host or address.")
            )
        } else {
            help.into()
        };
    }
    n.current().map_or_else(
        || ui::text("Saved locations remain here while disconnected. Forget never deletes remote files.").into(),
        |c| if owns_mount(c) {
            ui::detail("network.disconnect.before.editing", &c.detail)
        } else { c.detail.clone() },
    )
}

fn wrapped_detail(app: &App, width: i32) -> Vec<String> {
    crate::text::wrap(
        &app.text,
        &detail(app),
        width.max(8),
        theme::small_text_size(),
    )
}

#[cfg(test)]
fn body(app: &App) -> Rect {
    PanelLayout::compute(app).body
}

#[cfg(test)]
fn content(app: &App) -> Content {
    PanelLayout::compute(app).content
}

#[cfg(test)]
fn detail_lines(app: &App) -> Vec<String> {
    wrapped_detail(app, body(app).width)
}

#[cfg(test)]
fn scroll_extent(app: &App) -> (Rect, Extent) {
    let layout = PanelLayout::compute(app);
    (layout.clip, layout.extent)
}

#[cfg(test)]
fn scroll_layout(app: &App) -> (Rect, i32, i32) {
    let layout = PanelLayout::compute(app);
    (layout.clip, layout.maximum, layout.offset)
}

/// Move the panel's body by `rows` lines of its detail. Answers whether it
/// moved.
pub fn scroll(app: &mut App, rows: isize) -> bool {
    let extent = PanelLayout::compute(app).extent;
    let step = isize::try_from(detail_line_height().max(1)).unwrap_or(1);
    app.network
        .scroll
        .scroll_by(rows.saturating_mul(step), extent)
}

pub fn wheel(app: &mut App, wheel: crate::scroll_view::Wheel) -> bool {
    let extent = PanelLayout::compute(app).extent;
    let step = usize::try_from(detail_line_height().max(1)).unwrap_or(1);
    app.network.scroll.wheel(wheel, 3 * step, 1.0, extent)
}

pub fn reveal_field(app: &mut App) {
    let control = if let Some(editor) = app.network.editor.as_ref().filter(|e| !e.choosing()) {
        Control::EditorField(editor.focus)
    } else if let Some(auth) = app
        .network
        .native_auth
        .as_ref()
        .filter(|_| app.network.native_asking())
    {
        Control::NativeField(auth.focus)
    } else {
        return;
    };
    let layout = PanelLayout::compute(app);
    let Some((_, area, _)) = layout
        .content
        .controls
        .into_iter()
        .find(|(placed, _, _)| *placed == control)
    else {
        return;
    };
    // The field and the label above it, brought into the clip as little as
    // the clip has to move.
    let start = usize::try_from(area.y - label_height()).unwrap_or(0);
    let length = usize::try_from(label_height() + control_height()).unwrap_or(0);
    app.network.scroll.reveal(start, length, layout.extent);
}

pub fn draw(canvas: &mut Canvas, app: &App) {
    let n = &app.network;
    let layout = PanelLayout::compute(app);
    canvas.fill_blended(app.area(), theme::role_scrim(), theme::role_scrim_alpha());
    // The panel stands over the whole window: a press on what it dims is the
    // panel's, never a selection of the words under it.
    canvas.cover(app.area());
    canvas.fill_outlined(
        layout.card,
        theme::role_dialog_radius(),
        1,
        theme::role_dialog_edge(),
        theme::role_dialog(),
    );
    let head = layout.header;
    app.text.heading().draw_in(
        canvas,
        Rect::new(
            head.x + card_padding(),
            head.y,
            head.width - 2 * card_padding() - label_button_width(app, ui::text("Close")),
            head.height,
        ),
        Align::Left,
        n.panel_title(),
        theme::heading_text_size(),
        theme::role_text_strong(),
    );
    canvas.fill(
        Rect::new(head.x + 1, head.bottom(), head.width - 2, 1),
        theme::role_dialog_edge(),
    );

    canvas.clipped(layout.clip, |canvas| {
        for line in &layout.content.lines {
            let row = line
                .area
                .offset(layout.body.x, layout.body.y - layout.offset);
            if row.bottom() <= layout.clip.y || row.y >= layout.clip.bottom() {
                continue;
            }
            let colour = if line.size == LineSize::Detail && !n.error.is_empty() {
                theme::role_text_error()
            } else {
                theme::role_text_muted()
            };
            app.text.draw_in(
                canvas,
                row,
                Align::Left,
                &line.text,
                theme::small_text_size(),
                colour,
            );
            if line.size == LineSize::Section {
                canvas.fill(
                    Rect::new(row.x, row.bottom() - 6, row.width, 1),
                    theme::role_divider(),
                );
            }
        }
    });

    let hovered = app.hovered();
    let armed = app.press.armed().copied();
    for (control, r, label) in layout.placed_controls(app) {
        let target = Some(crate::layout::Target::Network(control.id()));
        let enabled = n.control_enabled(control);
        let clip = if matches!(
            control,
            Control::Close | Control::ScrollUp | Control::ScrollDown
        ) {
            layout.card
        } else {
            layout.clip
        };
        canvas.clipped(clip, |canvas| {
            if let Some(state) = n.field_for(control) {
                let (edge, fill) = if enabled {
                    (theme::role_field_edge(), theme::role_field())
                } else {
                    (theme::role_button_disabled(), theme::role_button_disabled())
                };
                canvas.fill_outlined(r, theme::role_radius(), 1, edge, fill);
                crate::controls::field(
                    canvas,
                    &app.text,
                    r.inset_xy(8, 0),
                    state,
                    n.control_field_focused(control)
                        .expect("a network field has focus state"),
                );
            } else if let Some(checked) = control.checked(n) {
                crate::controls::check_box(canvas, &app.text, r, &label, checked, enabled);
            } else if matches!(
                control,
                Control::Connection(_) | Control::Host(_) | Control::Found(_)
            ) {
                // A saved location and a configured host are rows of a list,
                // not buttons: their names read down the left edge, and the
                // one being acted on is the one that is filled in.
                let _control = crate::shown_text::control();
                let chosen = n.control_row_selected(control).unwrap_or(false);
                if chosen {
                    canvas.fill_rounded(r, theme::role_radius(), theme::row_selected());
                } else if hovered == target || armed == target {
                    canvas.fill_rounded(r, theme::role_radius(), theme::role_row_hovered());
                }
                app.text.draw_in(
                    canvas,
                    r.inset_xy(10, 0),
                    Align::Left,
                    &label,
                    theme::text_size(),
                    if !enabled {
                        theme::role_text_disabled()
                    } else if chosen {
                        theme::role_text_strong()
                    } else {
                        theme::role_text()
                    },
                );
            } else {
                paint::button(
                    canvas,
                    &app.text,
                    r,
                    &label,
                    if control == Control::SaveAndConnect {
                        Look::Primary
                    } else {
                        Look::Plain
                    },
                    enabled,
                    hovered == target,
                    armed == target,
                );
            }
        });
    }
}

pub(crate) fn text_field(app: &App) -> Option<crate::field_input::View<'_>> {
    let (control, area, _) = PanelLayout::compute(app)
        .placed_controls(app)
        .into_iter()
        .find(|(control, _, _)| app.network.control_field_focused(*control) == Some(true))?;
    Some(crate::field_input::View {
        field: app.network.field_for(control)?,
        text: &app.text,
        area: area.inset_xy(8, 0),
        size: theme::text_size(),
    })
}
impl Network {
    fn field_for(&self, control: Control) -> Option<&Field> {
        match control {
            Control::QuestionAnswer => Some(&self.answer),
            Control::NativeField(index) => self.native_auth.as_ref().map(|a| &a.fields[index]),
            Control::EditorField(index) => self.editor.as_ref().map(|e| &e.fields[index]),
            _ => None,
        }
    }
    fn active_field_mut(&mut self) -> &mut Field {
        if let Some(editor) = &mut self.editor {
            &mut editor.fields[editor.focus]
        } else if let Some(auth) = &mut self.native_auth {
            &mut auth.fields[auth.focus]
        } else {
            &mut self.answer
        }
    }
    pub(crate) fn text_field_mut(&mut self) -> Option<&mut Field> {
        if !self.panel_open() {
            return None;
        }
        let control = self.editor.as_ref().map_or_else(
            || {
                self.native_auth
                    .as_ref()
                    .map_or(Control::QuestionAnswer, |auth| {
                        Control::NativeField(auth.focus)
                    })
            },
            |editor| Control::EditorField(editor.focus),
        );
        if self.control_field_focused(control) != Some(true) {
            return None;
        }
        Some(self.active_field_mut())
    }
}

pub(crate) fn focus_text_field_at(app: &mut App, x: f64, y: f64) -> bool {
    if let Some((control, _, _)) = PanelLayout::compute(app)
        .placed_controls(app)
        .into_iter()
        .find(|(control, area, _)| {
            app.network.field_for(*control).is_some()
                && app.network.control_enabled(*control)
                && area.holds(x, y)
        })
    {
        app.network.click_control(control);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::WindowClipboard;
    use crate::test_helpers::{
        connection as base_connection, control, dir_app, german_preferences, network_reply, plain,
        raw_app, Directory,
    };
    use std::sync::atomic::Ordering;

    #[track_caller]
    fn raw_dir_app(category: &str) -> (Directory, App) {
        let dir = Directory::new(category);
        let app = raw_app(&dir.path, &dir.path);
        (dir, app)
    }

    fn fixture_connection(id: impl Into<String>, state: State) -> Connection {
        Connection {
            mount_identity: Some(1),
            ..base_connection(id, "Fixture", state)
        }
    }

    fn draft() -> Network {
        let mut network = Network::default();
        network.edit(false);
        let editor = network.editor.as_mut().unwrap();
        editor.id = "0123456789abcdef0123456789abcdef".into();
        editor.fields[0].insert("person@server");
        editor.fields[1].insert("/folder with spaces");
        editor.fields[2].insert("My location");
        editor.read_only = true;
        editor.on_session_start = true;
        editor.focus = 1;
        network.edited();
        network.requests.clear();
        network
    }
    fn submitted(network: &mut Network, connect: bool) -> Command {
        network.save(connect);
        let commands = std::mem::take(&mut network.owned_requests);
        assert_eq!(commands.len(), 1);
        let command = commands.into_iter().next().unwrap();
        assert!(matches!(
            &command.request,
            Request::Save { connect: false, .. }
        ));
        command
    }

    #[test]
    fn network_search_fills_the_form_and_an_smb_server_offers_its_own_shares() {
        let mut network = Network::default();
        network.edit(false);
        network.requests.clear();
        network.click(34);
        assert_eq!(
            network.panel_title(),
            "Choose a file server on this network"
        );
        assert_eq!(network.requests, vec![Request::Servers]);
        network.requests.clear();
        network.received(Ok(Reply {
            found: Some(vec![
                Found {
                    name: "Media".into(),
                    server: "nfs://nas/volume1/media".into(),
                    folder: String::new(),
                },
                Found {
                    name: "NAS".into(),
                    server: "smb://nas/".into(),
                    folder: String::new(),
                },
            ]),
            ..Reply::default()
        }));
        assert_eq!(network.found_rows(), ["Media — NFS", "NAS — SMB"]);
        // An NFS export is a complete address: choosing it returns to the form.
        network.click(300);
        let editor = network.editor.as_ref().unwrap();
        assert!(!editor.found_open);
        assert_eq!(editor.fields[0].text(), "nfs://nas/volume1/media");
        assert_eq!(editor.fields[2].text(), "Media");
        assert!(network.requests.is_empty());
        // The earlier search is reused; an SMB server is asked for its shares.
        network.click(34);
        assert!(network.requests.is_empty());
        network.click(301);
        assert_eq!(
            network.requests,
            vec![Request::Shares {
                server: "smb://nas/".into()
            }]
        );
        assert!(!network.enabled(300), "nothing is offered while listing");
        let editor = network.editor.as_ref().unwrap();
        assert!(editor.found_open);
        assert_eq!(
            editor.fields[2].text(),
            "Media",
            "a name already given is kept"
        );
        network.received(Ok(Reply {
            shares: Some(Shares {
                server: "smb://nas/".into(),
                names: vec!["music".into(), "photos".into()],
                note: None,
            }),
            ..Reply::default()
        }));
        assert_eq!(network.found_rows(), ["music", "photos"]);
        network.click(301);
        let location = network.editor.as_ref().unwrap().location();
        assert!(!network.editor.as_ref().unwrap().found_open);
        assert_eq!(location.server, "smb://nas/photos");
        assert_eq!(location.transport(), Transport::Smb);
        assert!(!location.read_only);
        location.validate().unwrap();
    }

    fn native_draft(server: &str) -> Network {
        let mut network = draft();
        let editor = network.editor.as_mut().unwrap();
        editor.fields[0].set(server);
        editor.fields[1].set("/photos");
        editor.read_only = false;
        editor.focus = 0;
        network.edited();
        network
    }

    fn type_server(network: &mut Network, server: &str) {
        network.click(10);
        network.key(Key::Character, control(), Some("a"));
        network.key(Key::Character, plain(), Some(server));
    }

    #[test]
    fn native_endpoints_save_writable_and_connect_only_after_their_save_receipt() {
        for (server, transport) in [
            ("smb://nas/shared", Transport::Smb),
            ("https://files.example:8443/dav/root", Transport::WebDav),
            ("nfs://nas/exports/home", Transport::Nfs),
        ] {
            for connect in [false, true] {
                let mut network = native_draft(server);
                let revision = network.editor.as_ref().unwrap().revision;
                assert!(!network.enabled(13));
                network.click(13);
                assert_eq!(network.editor.as_ref().unwrap().revision, revision);
                assert!(!network.editor.as_ref().unwrap().read_only);
                if connect {
                    network.key(Key::Enter, TextFieldModifiers::default(), None);
                } else {
                    network.click(16);
                }
                let command = network.owned_requests.pop().unwrap();
                let Request::Save {
                    location,
                    connect: false,
                } = &command.request
                else {
                    panic!("the editor must first save without connecting");
                };
                assert_eq!(location.server, server);
                assert_eq!(location.folder, "/photos");
                assert_eq!(location.transport(), transport);
                assert!(!location.read_only && location.on_session_start);
                assert_eq!(
                    location.native_uri().unwrap(),
                    Some(format!("{server}/photos"))
                );
                assert!(!network.navigation_authorized());
                assert!(network.editor.is_some());
                network.received(Ok(Reply::default()));
                assert!(network.saving(), "polling cannot authorize a connection");
                network.received_owned(command.identity, Ok(Reply::default()));
                assert!(network.editor.is_none());
                if connect {
                    assert_eq!(network.owned_requests.len(), 1);
                    assert!(matches!(
                        &network.owned_requests[0].request,
                        Request::Connect { id } if id == &location.id
                    ));
                } else {
                    assert!(network.owned_requests.is_empty());
                    assert!(network.open_when_connected.is_none());
                }
            }
        }
    }

    #[test]
    fn native_save_failure_retains_the_draft_and_retry_ignores_an_older_receipt() {
        for server in ["smb://nas/shared", "https://files.example/dav/root"] {
            for lost_reply in [false, true] {
                let mut network = native_draft(server);
                let fields = network.editor.as_ref().unwrap().fields.clone();
                let opening = network.editor.as_ref().unwrap().opening;
                let command = submitted(&mut network, false);
                network.retain_editor();
                network.hide();
                let failure = if lost_reply {
                    Err("The helper stopped".into())
                } else {
                    Ok(Reply {
                        error: Some("The settings file is unwritable".into()),
                        ..Reply::default()
                    })
                };
                network.received_owned(command.identity, failure);
                assert!(!network.panel_open());
                assert!(network.hidden_failure().is_some());
                network.edit(false);
                let editor = network.editor.as_ref().unwrap();
                assert_eq!(editor.opening, opening);
                assert_eq!(editor.fields, fields, "field history belongs to the draft");
                assert!(!editor.read_only, "the SSH preference is retained too");
                assert!(!editor.location().read_only && editor.on_session_start);
                let reason = network.error.clone();
                assert!(reason.contains(if lost_reply {
                    "may or may not have been saved"
                } else {
                    "was not saved"
                }));
                network.received(Ok(Reply {
                    hosts_refreshed: true,
                    hosts: vec!["work".into()],
                    ..Reply::default()
                }));
                assert_eq!(network.error, reason);
                let retry = submitted(&mut network, false);
                assert_eq!(retry.request, command.request);
                network.received_owned(command.identity, Ok(Reply::default()));
                assert!(network.saving());
                network.received_owned(retry.identity, Ok(Reply::default()));
                assert!(network.editor.is_none() && network.retained.is_empty());
            }
        }
    }

    #[test]
    fn queued_native_save_keeps_later_typing_and_cancels_superseded_connect_intent() {
        let mut network = native_draft("smb://nas/shared");
        let first = submitted(&mut network, true);
        type_server(&mut network, "https://files.example/dav/root");
        network.click(16);
        network.click(11);
        network.key(
            Key::Character,
            TextFieldModifiers::default(),
            Some("/later"),
        );
        let fields = network.editor.as_ref().unwrap().fields.clone();
        network.received_owned(first.identity, Ok(Reply::default()));
        let latest = network.owned_requests.pop().unwrap();
        assert!(matches!(
            &latest.request,
            Request::Save { location, connect: false }
                if location.server == "https://files.example/dav/root"
                    && location.folder == "/photos" && !location.read_only
        ));
        network.received_owned(latest.identity, Ok(Reply::default()));
        assert_eq!(network.editor.as_ref().unwrap().fields, fields);
        assert!(network.owned_requests.is_empty());
        assert!(network.open_when_connected.is_none());
    }

    #[test]
    fn configured_ssh_hosts_restore_the_ssh_read_only_preference_after_native_entry() {
        for server in ["smb://nas/shared", "https://files.example/dav/root"] {
            for read_only in [false, true] {
                let mut network = native_draft(server);
                network.editor.as_mut().unwrap().read_only = read_only;
                network.click(13);
                assert_eq!(network.editor.as_ref().unwrap().read_only, read_only);
                network.click(14);
                assert!(!network.editor.as_ref().unwrap().location().on_session_start);
                network.click(14);
                network.hosts = vec!["first".into(), "work".into()];
                network.click(17);
                assert_eq!(network.panel_title(), "Choose a configured SSH host");
                network.click(201);
                let editor = network.editor.as_ref().unwrap();
                assert!(!editor.hosts_open);
                assert_eq!(editor.fields[0].text(), "work");
                assert_eq!(editor.location().read_only, read_only);
                assert!(network.enabled(13));
                network.click(13);
                assert_eq!(
                    network.editor.as_ref().unwrap().location().read_only,
                    !read_only
                );
                type_server(&mut network, "person@host");
                let command = submitted(&mut network, false);
                assert!(matches!(
                    command.request,
                    Request::Save { location, connect: false }
                        if location.server == "person@host" && location.read_only != read_only
                            && location.on_session_start
                            && location.transport() == Transport::Sshfs
                ));
            }
        }
    }

    #[test]
    fn failed_owned_network_save_keeps_fields_history_flags_and_reason_through_polls() {
        for transport in [false, true] {
            let mut network = draft();
            let fields = network.editor.as_ref().unwrap().fields.clone();
            let opening = network.editor.as_ref().unwrap().opening;
            let command = submitted(&mut network, false);
            assert!(network.saving());
            assert!(!network.enabled(15));
            assert!(network.enabled(10));
            network.received(Ok(Reply::default()));
            assert!(network.saving(), "an unrelated poll has no save authority");
            let failure = if transport {
                Err("lost transport".into())
            } else {
                Ok(Reply {
                    error: Some("The disk is full".into()),
                    ..Reply::default()
                })
            };
            network.received_owned(command.identity, failure);
            assert!(!network.saving());
            let editor = network.editor.as_ref().unwrap();
            assert_eq!(editor.fields, fields);
            assert_eq!(editor.opening, opening);
            assert_eq!(editor.focus, 1);
            assert!(editor.read_only && editor.on_session_start);
            let reason = network.error.clone();
            if transport {
                assert!(reason.contains("may or may not have been saved"));
            }
            network.received(Ok(Reply {
                hosts_refreshed: true,
                hosts: vec!["host".into()],
                ..Reply::default()
            }));
            assert_eq!(network.error, reason);
            let retry = submitted(&mut network, false);
            assert_eq!(
                retry.request, command.request,
                "Retry keeps the same saved location id"
            );
            assert_ne!(retry.identity, command.identity);
            network.received_owned(command.identity, Ok(Reply::default()));
            assert!(network.saving(), "the old receipt cannot settle Retry");
            network.received_owned(retry.identity, Ok(Reply::default()));
            assert!(network.editor.is_none());
        }
    }

    #[test]
    fn failed_existing_location_save_and_retained_reopen_preserve_the_edit() {
        let mut network = draft();
        let fields = network.editor.as_ref().unwrap().fields.clone();
        let opening = network.editor.as_ref().unwrap().opening;
        let mut saved = network.editor.as_ref().unwrap().location();
        saved.name = "Earlier saved name".into();
        let prior = Connection {
            location: saved,
            ..base_connection("", "", State::Disconnected)
        };
        network.connections.push(prior.clone());
        let command = submitted(&mut network, false);
        network.retain_editor();
        network.hide();
        network.received_owned(
            command.identity,
            Ok(Reply {
                connections: vec![prior],
                error: Some("Settings file is unwritable".into()),
                ..Reply::default()
            }),
        );
        assert!(!network.panel_open());
        assert_eq!(
            network.hidden_failure(),
            Some("The network location “My location” was not saved: Settings file is unwritable.")
        );
        network.show();
        let editor = network.editor.as_ref().unwrap();
        assert_eq!(editor.opening, opening);
        assert_eq!(editor.fields, fields);
        assert_eq!(
            network.error,
            "The network location “My location” was not saved: Settings file is unwritable."
        );
        network.received(Ok(Reply::default()));
        assert_eq!(
            network.error,
            "The network location “My location” was not saved: Settings file is unwritable."
        );
    }

    #[test]
    fn retired_network_writer_preserves_the_latest_queued_save_without_replaying_it() {
        let mut network = draft();
        let first = submitted(&mut network, true);
        network.key(
            Key::Character,
            TextFieldModifiers::default(),
            Some("/latest"),
        );
        let fields = network.editor.as_ref().unwrap().fields.clone();
        network.save(true);
        network.unconfirmed(None);
        assert!(!network.saving());
        assert!(network.queued_save.is_none());
        assert!(network.owned_requests.is_empty());
        assert_eq!(network.editor.as_ref().unwrap().fields, fields);
        assert!(network.error.contains("latest settings have not been sent"));
        let retry = submitted(&mut network, false);
        network.unconfirmed(Some(first.identity));
        assert!(
            network.saving(),
            "a stale undelivered command cannot retire Retry"
        );
        assert_eq!(
            network.active_save.as_ref().unwrap().identity,
            retry.identity
        );
    }

    #[test]
    fn untouched_add_forms_are_clean_and_busy_enter_submits_nothing_twice() {
        let mut network = Network::default();
        network.edit(false);
        assert!(!network.unsaved());
        let mut network = draft();
        let command = submitted(&mut network, false);
        assert!(!network.enabled(15) && !network.enabled(16));
        network.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(network.queued_save.is_none() && network.owned_requests.is_empty());
        assert_eq!(
            network.active_save.as_ref().unwrap().identity,
            command.identity
        );
        assert!(!network.active_save.as_ref().unwrap().connect);
    }

    #[test]
    fn opening_another_connection_retains_the_draft_and_add_resumes_it() {
        let mut network = draft();
        let draft_id = network.editor.as_ref().unwrap().id.clone();
        let fields = network.editor.as_ref().unwrap().fields.clone();
        let saving = submitted(&mut network, false);
        network.hide();
        let mut other = network.editor.as_ref().unwrap().location();
        other.id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into();
        other.name = "Other".into();
        network.connections.push(Connection {
            location: other.clone(),
            local_path: PathBuf::from("/other"),
            detail: "Other connection".into(),
            ..base_connection("", "", State::Disconnected)
        });
        network.open(0);
        assert!(network.editor.is_none());
        assert_eq!(network.retained[&draft_id].fields, fields);
        assert_eq!(network.selected.as_deref(), Some(other.id.as_str()));
        network.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(network.queued_save.is_none(), "B's keys never save draft A");
        network.edit(false);
        assert_eq!(network.editor.as_ref().unwrap().id, draft_id);
        assert_eq!(network.editor.as_ref().unwrap().fields, fields);
        network.received_owned(saving.identity, Err("save refused".into()));
        assert!(network.error.contains("Save disconnected or Connect"));
        assert!(!network.error.contains(".."));
    }

    #[test]
    fn network_save_coalesces_the_latest_explicit_submission_and_never_saves_later_typing() {
        let mut network = draft();
        let first = submitted(&mut network, true);
        network.editor.as_mut().unwrap().fields[2].insert(" second");
        network.edited();
        network.save(false);
        network.editor.as_mut().unwrap().fields[2].insert(" latest");
        network.edited();
        network.save(false);
        assert!(network.owned_requests.is_empty());
        network.received_owned(first.identity, Ok(Reply::default()));
        assert!(network.editor.is_some());
        let commands = std::mem::take(&mut network.owned_requests);
        assert_eq!(commands.len(), 1);
        let latest = &commands[0];
        assert!(
            matches!(&latest.request,Request::Save {location,connect:false} if location.name == "My location second latest")
        );
        network.editor.as_mut().unwrap().fields[1].insert("/later");
        network.edited();
        network.received_owned(latest.identity, Ok(Reply::default()));
        assert!(
            network.editor.is_some(),
            "successful earlier bytes leave later typing unsaved"
        );
        assert!(
            network.owned_requests.is_empty(),
            "superseded connect intent never starts a connection"
        );
    }

    #[test]
    fn network_connect_starts_only_after_its_confirmed_current_save_and_hide_cancels_it() {
        let mut network = draft();
        let save = submitted(&mut network, true);
        network.received_owned(save.identity, Ok(Reply::default()));
        assert!(network.editor.is_none());
        assert_eq!(network.owned_requests.len(), 1);
        assert!(
            matches!(&network.owned_requests[0].request,Request::Connect {id} if id == "0123456789abcdef0123456789abcdef")
        );
        assert!(!network.navigation_authorized());
        let connect = network.owned_requests.pop().unwrap();
        network.received_owned(connect.identity, Ok(Reply::default()));
        assert!(network.navigation_authorized());
        network.hide();
        assert!(!network.navigation_authorized());

        let mut network = draft();
        let save = submitted(&mut network, true);
        let opening = network.editor.as_ref().unwrap().opening;
        network.hide();
        assert!(!network.panel_open());
        assert_eq!(network.editor.as_ref().unwrap().opening, opening);
        network.received_owned(save.identity, Err("helper stopped".into()));
        assert!(
            !network.panel_open(),
            "a late failure never reopens the panel"
        );
        network.show();
        assert_eq!(network.editor.as_ref().unwrap().opening, opening);
        assert!(network.error.contains("may or may not"));
        assert!(network.owned_requests.is_empty());
        network.hide();
        assert!(
            network.editor.is_none(),
            "Close after a displayed failed save is explicit discard"
        );
    }

    #[test]
    fn network_close_waits_for_owned_save_and_cancel_restores_the_same_editor() {
        let (_directory, mut app) = raw_dir_app("network-close");
        app.network = draft();
        let panel = app.network.panel_identity();
        let fields = app.network.editor.as_ref().unwrap().fields.clone();
        let save = submitted(&mut app.network, false);
        assert!(!app.request_network_close());
        assert!(
            app.dialog.is_none(),
            "close waits without a blocking prompt or join"
        );
        app.worker_event(crate::worker::Event::NetworkOwned {
            identity: save.identity,
            reply: Err("helper stopped".into()),
        });
        assert!(!app.exit);
        assert!(!app.network.panel_open());
        assert_eq!(
            app.dialog.as_ref().unwrap().buttons(),
            ["Don't save", "Cancel", "Save"]
        );
        app.cancel_dialog();
        assert_eq!(app.network.panel_identity(), panel);
        assert_eq!(app.network.editor.as_ref().unwrap().fields, fields);
        assert!(!app.network.closing);
        assert!(!app.request_network_close());
        app.take_alternative();
        assert!(app.exit);
        assert!(app.network.editor.is_none());
    }

    #[test]
    fn the_close_questions_complaint_follows_a_later_language_change() {
        use crate::regional;
        let (_directory, mut app) = raw_dir_app("network-close-language");
        app.network = draft();
        let save = submitted(&mut app.network, false);
        assert!(!app.request_network_close());
        app.worker_event(crate::worker::Event::NetworkOwned {
            identity: save.identity,
            reply: Err("helper stopped".into()),
        });
        let english = app.dialog.as_ref().unwrap().complaint.clone().unwrap();
        assert_eq!(english, app.network.error);
        let german = german_preferences();
        regional::with_preferences(&german, || {
            app.appearance_changed();
            let complaint = app.dialog.as_ref().unwrap().complaint.clone().unwrap();
            assert_ne!(complaint, english, "the complaint is reworded");
            assert_eq!(complaint, app.network.error, "in the window's own words");
            assert!(complaint.contains("helper stopped"), "{complaint}");
        });
        app.appearance_changed();
        assert_eq!(
            app.dialog.as_ref().unwrap().complaint.as_ref(),
            Some(&english)
        );
    }

    #[test]
    fn chooser_cancel_suspends_the_network_editor_and_restores_it_on_close_cancel() {
        let (_directory, mut app) = raw_dir_app("chooser-network-close");
        app.network = draft();
        let panel = app.network.panel_identity();
        let fields = app.network.editor.as_ref().unwrap().fields.clone();
        let mut chooser = crate::chooser::Chooser::in_window(app, crate::chooser::Purpose::Open);
        assert_eq!(chooser.request_close(), crate::chooser::Outcome::Nothing);
        assert!(!chooser.browser.network.panel_open());
        assert_eq!(
            chooser.browser.dialog.as_ref().unwrap().buttons(),
            ["Don't save", "Cancel", "Save"]
        );
        assert_eq!(
            chooser.browser.dialog.as_ref().unwrap().title,
            "Save changes?"
        );
        assert_eq!(
            crate::layout::dialog_answers(chooser.browser.dialog.as_ref().unwrap())
                .iter()
                .map(|answer| answer.look)
                .collect::<Vec<_>>(),
            [
                crate::controls::Look::Danger,
                crate::controls::Look::Plain,
                crate::controls::Look::Primary
            ]
        );
        chooser
            .browser
            .window_key(Key::Tab, TextFieldModifiers::default(), None);
        chooser
            .browser
            .window_key(Key::Tab, TextFieldModifiers::default(), None);
        chooser
            .browser
            .window_key(Key::Enter, TextFieldModifiers::default(), None);
        chooser.poll();
        assert!(!chooser.browser.exit);
        assert!(chooser.take_outcome().is_none());
        assert_eq!(chooser.browser.network.panel_identity(), panel);
        assert_eq!(
            chooser.browser.network.editor.as_ref().unwrap().fields,
            fields
        );
        assert_eq!(chooser.request_close(), crate::chooser::Outcome::Nothing);
        chooser.browser.take_alternative();
        chooser.poll();
        assert_eq!(
            chooser.take_outcome(),
            Some(crate::chooser::Outcome::Cancelled)
        );
    }

    #[test]
    fn network_close_save_keeps_cancel_available_and_closes_only_on_confirmation() {
        let (_directory, mut app) = raw_dir_app("network-close-save");
        app.network = draft();
        assert!(!app.request_network_close());
        let panel = app.network.suspended_panel;
        app.confirm_dialog();
        let commands = std::mem::take(&mut app.network.owned_requests);
        assert_eq!(commands.len(), 1);
        assert!(app.dialog.as_ref().unwrap().busy());
        let answers = crate::layout::dialog_answers(app.dialog.as_ref().unwrap());
        assert!(answers[1].enabled);
        assert!(!answers[0].enabled && !answers[2].enabled);
        app.cancel_dialog();
        assert_eq!(app.network.panel_identity(), panel);
        assert!(!app.exit);
        app.worker_event(crate::worker::Event::NetworkOwned {
            identity: commands[0].identity,
            reply: Ok(Reply::default()),
        });
        assert!(!app.exit, "a cancelled close never finishes later");
        assert!(app.network.editor.is_none());

        app.network = draft();
        assert!(!app.request_network_close());
        app.confirm_dialog();
        let save = app.network.owned_requests.pop().unwrap();
        app.worker_event(crate::worker::Event::Network(Ok(Reply::default())));
        assert!(!app.exit, "a poll cannot complete close's save");
        app.worker_event(crate::worker::Event::NetworkOwned {
            identity: save.identity,
            reply: Ok(Reply::default()),
        });
        assert!(app.exit);
    }

    #[test]
    fn an_older_network_failure_is_reported_without_overwriting_newer_typing() {
        let mut network = draft();
        let old = submitted(&mut network, false);
        network.key(
            Key::Character,
            TextFieldModifiers::default(),
            Some("/later edit"),
        );
        let fields = network.editor.as_ref().unwrap().fields.clone();
        network.received_owned(old.identity, Err("old failure".into()));
        assert_eq!(network.editor.as_ref().unwrap().fields, fields);
        assert!(network.error.contains("old failure"));
        assert!(network.error.contains("still need to be saved"));
        assert_eq!(
            network.editor.as_ref().unwrap().failure.as_deref(),
            Some(network.error.as_str())
        );
        assert!(!network.saving());
        network.key(Key::Character, TextFieldModifiers::default(), Some(" next"));
        assert!(network.error.is_empty());
        assert!(network.editor.as_ref().unwrap().failure.is_none());
    }

    #[test]
    fn a_hidden_older_failure_keeps_later_unsaved_fields_reachable_without_reopening() {
        let mut network = draft();
        let old = submitted(&mut network, false);
        network.key(
            Key::Character,
            TextFieldModifiers::default(),
            Some("/later edit"),
        );
        let opening = network.editor.as_ref().unwrap().opening;
        let fields = network.editor.as_ref().unwrap().fields.clone();
        network.hide();
        network.received_owned(old.identity, Err("lost reply".into()));
        assert!(!network.panel_open());
        assert!(!network.saving());
        let reason = network.hidden_failure().unwrap().to_owned();
        assert!(reason.contains("may or may not have been saved"));
        assert!(reason.contains("still need to be saved"));
        assert_eq!(network.editor.as_ref().unwrap().fields, fields);
        network.show();
        assert_eq!(network.editor.as_ref().unwrap().opening, opening);
        assert_eq!(network.editor.as_ref().unwrap().fields, fields);
        network.received(Ok(Reply::default()));
        assert_eq!(network.error, reason);
        assert!(network.owned_requests.is_empty());
    }

    #[test]
    fn undelivered_network_command_and_worker_retirement_keep_the_draft_retryable() {
        let (_directory, mut app) = raw_dir_app("network-undelivered");
        app.network = draft();
        let command = submitted(&mut app.network, false);
        app.worker_event(crate::worker::Event::RequestUndelivered(Box::new(
            crate::app::Request::NetworkOwned(command),
        )));
        assert!(!app.network.saving());
        assert!(app.network.editor.is_some());
        assert!(app.network.error.contains("may or may not"));
        let _ = submitted(&mut app.network, false);
        app.worker_event(crate::worker::Event::WorkerStopped(
            crate::worker::WorkerSource::Network,
        ));
        assert!(!app.network.saving());
        assert!(app.network.editor.is_some());
        assert!(app.network.owned_requests.is_empty());
    }

    #[test]
    fn a_hidden_save_failure_offers_guarded_status_retry_without_reopening_itself() {
        let (directory, mut app) = dir_app("network-hidden-retry");
        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        assert!(matches!(
            app.window_command(102),
            (true, Some(crate::app::WindowClipboard::WantedFiles))
        ));
        assert!(app.paste_files_from_window(crate::app::Clip {
            paths: vec![directory.join("source.txt")],
            cut: false,
        }));
        let operation = app.take_file_op();
        let cancellation = operation.cancellation();
        let (identity, request) = operation.into_parts();
        assert!(matches!(request, crate::app::Request::Copy { .. }));
        assert!(
            app.cancel_transfer_enabled(),
            "the admitted copy can initially stop"
        );
        assert!(!cancellation.load(Ordering::Acquire));
        let old_stop = crate::layout::compute(&app).status.cancel;
        app.network = draft();
        let opening = app.network.editor.as_ref().unwrap().opening;
        let save = submitted(&mut app.network, false);
        app.network.hide();
        app.worker_event(crate::worker::Event::NetworkOwned {
            identity: save.identity,
            reply: Err("lost reply".into()),
        });
        assert!(!app.network.panel_open());
        assert!(crate::paint::status_message(&app)
            .text
            .contains("may or may not have been saved"));
        let status = crate::layout::compute(&app).status;
        assert_ne!(status.cancel, old_stop, "Retry moves the transfer control");
        assert!(
            !app.cancel_transfer_enabled(),
            "the moved Stop copy is visibly inactive"
        );
        assert!(!status.retry.is_empty());
        assert!(!app.network_retry_enabled());
        app.activate(crate::layout::Target::NetworkRetry, false);
        assert!(
            !app.network.panel_open(),
            "a newly appeared Retry is inactive for the shared interval"
        );
        app.expire_status_controls(now + seeddesk_ui::appearance::TARGET_SETTLE);
        assert!(app.cancel_transfer_enabled());
        assert_eq!(
            app.foreground_work_state().map(|(id, _)| id),
            Some(identity)
        );
        assert!(app.network_retry_enabled());
        assert_eq!(
            app.target_at(Some((status.retry.x + 2, status.retry.y + 2))),
            Some(crate::layout::Target::NetworkRetry)
        );
        app.window_command(116);
        assert!(app.network.panel_open());
        assert_eq!(app.network.editor.as_ref().unwrap().opening, opening);
        assert!(
            app.network.owned_requests.is_empty(),
            "Retry reopens the retained edit; it never replays an uncertain save automatically"
        );
        app.activate(crate::layout::Target::CancelTransfer, false);
        assert!(cancellation.load(Ordering::Acquire));
        assert!(
            app.file_operation_pending(),
            "Stop is not a completion receipt"
        );
        assert_eq!(
            app.foreground_work_state().map(|(id, _)| id),
            Some(identity)
        );
    }

    #[test]
    fn refreshed_hosts_hold_their_slots_and_presses_until_pointer_leave() {
        let mut network = Network::default();
        network.received(Ok(Reply {
            hosts_refreshed: true,
            hosts: vec!["alpha".into(), "beta".into()],
            ..Reply::default()
        }));
        network.edit(false);
        network.click(17);
        network.pointer(true);
        network.press(200);
        network.received(Ok(Reply {
            hosts_refreshed: true,
            hosts: vec!["beta".into(), "alpha".into(), "gamma".into()],
            ..Reply::default()
        }));
        assert_eq!(network.hosts, ["alpha", "beta"]);
        assert!(network.enabled(200), "existing rows need no settling timer");
        assert!(network.release(Some(200)));
        network.click(200);
        assert_eq!(network.editor.as_ref().unwrap().fields[0].text(), "alpha");
        assert_eq!(network.hosts, ["alpha", "beta"]);
        network.pointer(false);
        assert_eq!(network.hosts, ["beta", "alpha", "gamma"]);
    }

    #[test]
    fn a_removed_pressed_host_keeps_its_slot_and_cannot_be_chosen() {
        let mut network = Network::default();
        network.received(Ok(Reply {
            hosts_refreshed: true,
            hosts: vec!["alpha".into(), "beta".into()],
            ..Reply::default()
        }));
        network.edit(false);
        network.click(17);
        network.pointer(true);
        network.press(200);
        network.received(Ok(Reply {
            hosts_refreshed: true,
            hosts: vec!["beta".into()],
            ..Reply::default()
        }));
        assert_eq!(network.hosts, ["alpha", "beta"]);
        assert!(!network.enabled(200));
        network.pointer(false);
        assert_eq!(
            network.hosts,
            ["alpha", "beta"],
            "a held press protects even outside the list"
        );
        assert!(!network.release(Some(200)));
        network.pointer(false);
        assert_eq!(network.hosts, ["beta"]);
    }

    #[test]
    fn browser_pointer_events_keep_the_pressed_host_identity_through_refresh() {
        let (_directory, mut app) = raw_dir_app("network-stable-pointer");
        app.resized(1000, 800);
        app.network_received(Ok(Reply {
            hosts_refreshed: true,
            hosts: vec!["alpha".into(), "beta".into()],
            ..Reply::default()
        }));
        app.network.edit(false);
        app.network.click(17);
        let area = controls(&app)
            .into_iter()
            .find(|(id, _, _)| *id == 200)
            .unwrap()
            .1;
        app.move_pointer(f64::from(area.centre_x()), f64::from(area.centre_y()));
        app.press();
        app.network_received(Ok(Reply {
            hosts_refreshed: true,
            hosts: vec!["beta".into(), "alpha".into()],
            ..Reply::default()
        }));
        assert_eq!(
            controls(&app)
                .into_iter()
                .find(|(id, _, _)| *id == 200)
                .unwrap()
                .1,
            area
        );
        app.release(1);
        assert_eq!(
            app.network.editor.as_ref().unwrap().fields[0].text(),
            "alpha"
        );
        assert_eq!(app.network.hosts, ["alpha", "beta"]);
        app.pointer_left();
        assert_eq!(app.network.hosts, ["beta", "alpha"]);
    }

    #[test]
    fn question_answers_bind_to_the_displayed_serial_until_pointer_leave() {
        let mut network = Network::default();
        let mut connection = Connection {
            question: Some(crate::network_locations_protocol::Question {
                serial: 1,
                text: "First question".into(),
                confirmation: true,
            }),
            ..base_connection("a".repeat(32), "Fixture", State::NeedsAuthentication)
        };
        network.selected = Some(connection.location.id.clone());
        network.received(Ok(network_reply(vec![connection.clone()])));
        network.pointer(true);
        network.press(19);
        connection.question.as_mut().unwrap().serial = 2;
        network.received(Ok(network_reply(vec![connection])));
        assert_eq!(
            network.current().unwrap().question.as_ref().unwrap().serial,
            1
        );
        assert!(!network.enabled(19));
        assert!(!network.release(Some(19)));
        assert!(network.requests.is_empty());
        network.pointer(false);
        assert_eq!(
            network.current().unwrap().question.as_ref().unwrap().serial,
            2
        );
        assert!(network.enabled(19));
    }

    #[test]
    fn scrolling_footer_is_not_covered_by_clipped_body_controls() {
        let (_directory, mut app) = raw_dir_app("network-scroll-footer");
        app.resized(480, 320);
        app.network.edit(false);
        app.network.assume_settled();
        let body = body(&app);
        let (_, area, _) = content(&app)
            .controls
            .into_iter()
            .find(|(control, _, _)| *control == Control::SaveAndConnect)
            .unwrap();
        let offset = area.bottom() - body.height;
        assert!(offset > 0);
        let (_, extent) = scroll_extent(&app);
        assert!(app.network.scroll.scroll_by(offset as isize, extent));
        let (clip, _, actual_offset) = scroll_layout(&app);
        assert_eq!(actual_offset, offset);
        let clipped = area.offset(body.x, body.y - offset);
        assert_eq!(clipped.bottom(), body.bottom());
        assert!(clipped.bottom() > clip.bottom());
        let reported = controls(&app);
        assert!(!reported.iter().any(|(id, _, _)| *id == 15));
        for (id, area, _) in &reported {
            if ![0, 26, 27].contains(id) {
                assert_eq!(area.intersect(clip), *area, "control {id}");
            }
        }
        for (id, area, _) in reported.iter().filter(|(id, _, _)| [26, 27].contains(id)) {
            let hit = reported
                .iter()
                .find(|(_, target, _)| {
                    target.holds(f64::from(area.centre_x()), f64::from(area.centre_y()))
                })
                .unwrap();
            assert_eq!(hit.0, *id);
        }
        assert!(reported.iter().any(|(id, _, _)| *id == 26));
    }

    #[test]
    fn native_editor_controls_stay_put_while_typing_and_are_reachable_in_small_windows() {
        let (_directory, mut app) = raw_dir_app("network-native-layout");
        for (width, height) in [(420, 300), (480, 320), (640, 480)] {
            app.resized(width, height);
            app.network = native_draft("smb://nas/shared");
            let targets = controls(&app);
            let layout = content(&app).controls;
            for server in [
                "https://files.example:8443/dav/root",
                "work",
                "smb://nas/shared/path",
            ] {
                type_server(&mut app.network, server);
                assert_eq!(content(&app).controls, layout);
                assert_eq!(controls(&app), targets, "typing must not move a target");
            }
            let help = detail(&app);
            assert!(help.contains("selected root"));
            assert!(help.contains("nfs://server/export"));
            assert!(!help.contains("remote saving"));
            assert!(help.contains("without prompting"));
            for id in [10, 11, 12, 13, 14, 15, 16, 17, 18] {
                app.network.scroll.reset();
                let steps = content(&app).height / detail_line_height() + 1;
                let mut reached = None;
                for _ in 0..steps {
                    if let Some((_, area, _)) = controls(&app)
                        .into_iter()
                        .find(|(control, _, _)| *control == id)
                    {
                        reached = Some(area);
                        break;
                    }
                    app.scroll_by(1);
                }
                let area = reached.unwrap_or_else(|| {
                    panic!("control {id} cannot be reached at {width}x{height}")
                });
                assert_eq!(area.intersect(panel(&app)), area);
                assert_eq!(
                    app.target_at(Some((area.centre_x(), area.centre_y()))),
                    Some(crate::layout::Target::Network(id))
                );
                if id == 13 {
                    assert!(!app.network.enabled(id));
                    assert!(!app.network.editor.as_ref().unwrap().read_only);
                    let mut actual = vec![0; (width * height * 4) as usize];
                    draw(&mut Canvas::new(&mut actual, width, height, 1), &app);
                    app.network.editor.as_mut().unwrap().read_only = true;
                    let mut checked = vec![0; actual.len()];
                    draw(&mut Canvas::new(&mut checked, width, height, 1), &app);
                    app.network.editor.as_mut().unwrap().read_only = false;
                    for y in area.y..area.bottom() {
                        let start = ((y * width + area.x) * 4) as usize;
                        let end = start + (area.width * 4) as usize;
                        assert!(
                            actual[start..end] == checked[start..end],
                            "a share must paint the same, never read-only, whatever the SSH preference"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn inventory_focus_tracks_the_network_editors_actual_input_target() {
        let (_directory, mut app) = raw_dir_app("network-inventory-focus");
        app.resized(1000, 700);
        app.network.edit(false);
        let focused = |app: &App| {
            crate::inspect::inventory(app, 512)
                .nodes
                .into_iter()
                .filter(|node| node.role == "text-field")
                .map(|node| (node.label, node.interaction.focused))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            focused(&app),
            vec![
                ("Server or address".into(), Some(true)),
                ("Remote folder (optional)".into(), Some(false)),
                ("Saved name".into(), Some(false)),
            ]
        );
        app.network.click(11);
        assert_eq!(
            focused(&app),
            vec![
                ("Server or address".into(), Some(false)),
                ("Remote folder (optional)".into(), Some(true)),
                ("Saved name".into(), Some(false)),
            ]
        );
    }
    #[test]
    fn inventory_selection_follows_the_saved_connection_across_reordering_and_state_changes() {
        let (_directory, mut app) = raw_dir_app("network-inventory-selection");
        app.resized(1000, 900);
        app.network.open_panel();
        let connection = |id: &str, name: &str, state| Connection {
            mount_identity: Some(1),
            ..base_connection(id.repeat(32), name, state)
        };
        let projects = connection("a", "Fixture projects", State::Connected);
        let logs = connection("b", "Fixture logs", State::Connected);
        let rows = |app: &App| {
            let inventory = crate::inspect::inventory(app, 512);
            assert!(inventory.nodes_complete);
            let mut rows = std::collections::BTreeMap::new();
            for node in &inventory.nodes {
                if node.label.starts_with("Fixture ") {
                    assert_eq!(node.role, "button");
                    let parent = &inventory.nodes[node.parent.expect("a row belongs to the panel")];
                    assert_eq!(parent.role, "dialog");
                    assert_eq!(parent.label, "Network Locations");
                    assert!(rows.insert(node.label.clone(), node.interaction).is_none());
                }
            }
            for label in ["Close", "Disconnect"] {
                let button = inventory
                    .nodes
                    .iter()
                    .find(|node| node.label == label)
                    .unwrap();
                assert_eq!(button.interaction.selected, None);
            }
            rows
        };
        app.deliver_network_settled(vec![projects.clone(), logs.clone()]);
        let before = rows(&app);
        assert_eq!(before.len(), 2);
        assert!(before.values().all(|row| row.selected == Some(false)));
        assert!(!app.network.enabled(3));

        app.activate(crate::layout::Target::Network(101), false);
        assert_eq!(app.network.current().unwrap().location.id, logs.location.id);
        let selected = rows(&app);
        assert_eq!(
            selected["Fixture projects — Connected"].selected,
            Some(false)
        );
        assert_eq!(selected["Fixture logs — Connected"].selected, Some(true));
        assert!(app.network.enabled(3));

        let mut unavailable_logs = logs.clone();
        unavailable_logs.state = State::Unavailable;
        app.network.received(Ok(Reply {
            connections: vec![unavailable_logs.clone(), projects.clone()],
            ..Reply::default()
        }));
        let moving = rows(&app);
        assert_eq!(moving["Fixture logs — Unavailable"].selected, Some(true));
        assert_eq!(moving["Fixture projects — Connected"].selected, Some(false));
        assert!(app.network.enabled(3));
        app.network.assume_settled();
        let settled = rows(&app);
        assert_eq!(settled["Fixture logs — Unavailable"].selected, Some(true));
        assert!(settled
            .values()
            .all(|row| row.enabled && row.supports_press));

        // The same positional control now names projects. Selection follows
        // that actual activation, rather than the row index used before it.
        app.activate(crate::layout::Target::Network(101), false);
        assert_eq!(
            app.network.current().unwrap().location.id,
            projects.location.id
        );
        let changed = rows(&app);
        assert_eq!(changed["Fixture logs — Unavailable"].selected, Some(false));
        assert_eq!(changed["Fixture projects — Connected"].selected, Some(true));

        app.network.received(Ok(Reply {
            connections: vec![unavailable_logs],
            ..Reply::default()
        }));
        let removed = rows(&app);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed["Fixture logs — Unavailable"].selected, Some(false));
        assert!(app.network.current().is_none());
        assert!(!app.network.enabled(3));
        assert_eq!(app.network.row_selected(3), None);
        assert_eq!(app.network.row_selected(200), None);
        assert_eq!(app.network.row_selected(199), None);
    }
    /// Ensures all reported controls stay inside the card bounds rather than spilling across the
    /// window via hand-counted offsets.
    #[test]
    fn every_control_the_panel_reports_stands_inside_its_card() {
        let (_scratch, mut app) = raw_dir_app("network-card");
        for (width, height) in [(1600, 1000), (900, 700), (520, 420)] {
            app.resized(width, height);
            for state in 0..2 {
                app.network.editor = None;
                if state == 1 {
                    app.network.edit(false);
                }
                app.network.assume_settled();
                let card = panel(&app);
                assert!(
                    card.width <= CARD_WIDTH && card.width > 0,
                    "the card grew past the width a form reads at: {card:?}"
                );
                assert!(
                    card.height <= height - 24,
                    "the card grew past the window: {card:?}"
                );
                let reported = controls(&app);
                assert!(
                    reported.iter().any(|(id, _, _)| *id == 0),
                    "the panel reported no way out"
                );
                for (id, area, label) in &reported {
                    assert!(
                        area.x >= card.x
                            && area.right() <= card.right()
                            && area.y >= card.y
                            && area.bottom() <= card.bottom(),
                        "control {id} ({label}) at {area:?} left the card {card:?}"
                    );
                    assert!(
                        area.width > 0 && area.height > 0,
                        "control {id} ({label}) has nothing to press"
                    );
                }
                let mut pixels = vec![0; (width * height * 4) as usize];
                draw(&mut Canvas::new(&mut pixels, width, height, 1), &app);
            }
        }
    }

    /// The words the panel is driven by, in the fixture and by hand, are the
    /// words it still uses.
    #[test]
    fn the_panels_controls_keep_the_names_they_are_asked_for_by() {
        let (_scratch, mut app) = raw_dir_app("network-names");
        app.resized(1024, 768);
        app.network.open_panel();
        app.network.assume_settled();
        let named = |app: &App| {
            controls(app)
                .into_iter()
                .map(|(_, _, label)| label)
                .collect::<Vec<_>>()
        };
        for expected in [
            "Close",
            "Add network location…",
            "Open / Connect",
            "Disconnect",
            "Edit",
            "Forget",
            "Copy local path",
            "Copy remote address",
            "Open terminal here",
        ] {
            assert!(
                named(&app).iter().any(|label| label == expected),
                "the list lost {expected}: {:?}",
                named(&app)
            );
        }
        app.network.edit(false);
        app.network.assume_settled();
        for expected in [
            "Server or address",
            "Remote folder (optional)",
            "Saved name",
            "Choose configured host",
            "Refresh SSH hosts",
            "Connect",
            "Save disconnected",
        ] {
            assert!(
                named(&app).iter().any(|label| label == expected),
                "the editor lost {expected}: {:?}",
                named(&app)
            );
        }
        app.network.click(17);
        app.network.assume_settled();
        assert!(named(&app).iter().any(|label| label == "Back to location"));
    }

    #[test]
    fn service_recovery_clears_transport_errors_but_polling_retains_action_errors() {
        let mut network = Network::default();
        network.received(Err("The service is unavailable".into()));
        assert!(network.stable_rows.pending().is_none());
        network.received(Ok(Reply::default()));
        assert!(network.error.is_empty());
        network.received(Ok(Reply {
            error: Some("Disconnect the location before editing it".into()),
            ..Reply::default()
        }));
        network.received(Ok(Reply::default()));
        assert_eq!(network.error, "Disconnect the location before editing it");
    }

    #[test]
    fn small_windows_can_reach_connection_actions_and_long_questions() {
        let (_scratch, mut app) = raw_dir_app("network-ui");
        app.resized(480, 320);
        app.network.edit(false);
        assert!(!controls(&app).iter().any(|(id, _, _)| *id == 15));
        let connect = content(&app)
            .controls
            .into_iter()
            .find(|(control, _, _)| *control == Control::SaveAndConnect)
            .unwrap()
            .1;
        app.scroll_by((connect.y / detail_line_height()) as isize);
        assert!(controls(&app).iter().any(|(id, _, _)| *id == 15));
        app.network.editor.as_mut().unwrap().focus = 0;
        reveal_field(&mut app);
        assert!(controls(&app).iter().any(|(id, _, _)| *id == 10));
        let id = "a".repeat(32);
        let prompt = format!(
            "Host key question\n{}\nSHA256:fixture-fingerprint",
            "long-host-label".repeat(80)
        );
        app.network.editor = None;
        app.network.selected = Some(id.clone());
        app.network.received(Ok(network_reply(vec![Connection {
            question: Some(crate::network_locations_protocol::Question {
                serial: 1,
                text: prompt,
                confirmation: true,
            }),
            ..fixture_connection(id, State::NeedsAuthentication)
        }])));
        let lines = detail_lines(&app);
        assert!(lines.last().unwrap().contains("SHA256:fixture-fingerprint"));
        assert!(
            lines.iter().all(|line| line.chars().count() <= 80),
            "long host labels must wrap without losing their suffix"
        );
        assert!(!controls(&app).iter().any(|(id, _, _)| *id == 19));
        app.scroll_by(1000);
        assert!(controls(&app).iter().any(|(id, _, _)| *id == 19));
        // The fingerprint is the line a person is being asked to check, so
        // the scroll that reaches Continue has to have reached it too.
        let (clip, _, offset) = scroll_layout(&app);
        let body = body(&app);
        let fingerprint = content(&app)
            .lines
            .into_iter()
            .filter(|line| line.text.contains("SHA256:fixture-fingerprint"))
            .map(|line| body.y + line.area.y - offset)
            .next()
            .expect("the fingerprint is drawn");
        assert!(fingerprint >= clip.y && fingerprint + detail_line_height() <= clip.bottom());
        let mut pixels = vec![0; 480 * 320 * 4];
        draw(&mut Canvas::new(&mut pixels, 480, 320, 1), &app);
    }

    /// Detail text must wrap at detail font size, not body size; body-size wrapping inflates scroll
    /// extent and pushes Disconnect out of reported controls at 1024x768.
    #[test]
    fn a_mounted_location_reports_disconnect_at_the_fixtures_window_size() {
        let (_scratch, mut app) = raw_dir_app("network-disconnect");
        app.resized(1024, 768);
        let id = "b".repeat(32);
        app.network.selected = Some(id.clone());
        let mut conn = fixture_connection(id, State::Connected);
        conn.location.server = "seedtest@10.0.2.100".into();
        conn.location.folder = "/srv/fixture".into();
        conn.detail = "Transferring. The server stopped answering, so this \
                       location is waiting for it to come back before the \
                       copy can finish."
            .into();
        // The rows a later list can move are held for 500ms after each
        // observation; this states the settled panel so the assertion below is
        // about what `controls` reports and nothing else.
        app.deliver_network_settled(vec![conn]);
        let reported = controls(&app);
        let disconnect = reported
            .iter()
            .find(|(id, _, label)| *id == 3 && label == "Disconnect");
        assert!(
            disconnect.is_some(),
            "Disconnect was not reported at all; the panel reported {:?}",
            reported.iter().map(|(id, _, _)| *id).collect::<Vec<_>>()
        );
        assert!(
            app.network.enabled(3),
            "a mounted location must offer an enabled Disconnect"
        );
        assert_eq!(
            detail_lines(&app),
            crate::text::wrap(
                &app.text,
                &detail(&app),
                body(&app).width.max(8),
                theme::small_text_size(),
            )
        );
    }

    /// Async detail text (refusal, then health check) must keep the card top-anchored and grow
    /// downward so Close and action buttons do not shift under an aimed press.
    #[test]
    fn a_growing_detail_extends_the_card_downward_without_moving_its_controls() {
        let (_scratch, mut app) = raw_dir_app("network-anchor");
        app.resized(1280, 800);
        let id = "c".repeat(32);
        let reply = |detail: &str| {
            network_reply(vec![Connection {
                detail: detail.into(),
                ..fixture_connection(id.clone(), State::Connected)
            }])
        };
        app.network.received(Ok(reply("Connected.")));
        app.network.selected = Some(id.clone());
        app.network.show();
        app.network.assume_settled();
        let card = panel(&app);
        let close = controls(&app)
            .into_iter()
            .find(|(control, _, _)| *control == 0)
            .unwrap()
            .1;
        let disconnect = controls(&app)
            .into_iter()
            .find(|(control, _, _)| *control == 3)
            .unwrap()
            .1;

        let refusal = "Could not disconnect. Close files and terminals using this folder, then try again: \
                       disconnect the filesystem: Device or resource busy (os error 16) The server is not \
                       responding. SSHFS is trying to reconnect. Reopen affected files; check interrupted \
                       writes before retrying them. Disconnect before editing or forgetting this location.";
        app.network.received(Ok(reply(refusal)));
        app.network.assume_settled();
        let grown = panel(&app);
        assert_eq!(
            grown.y, card.y,
            "the card moved when its detail text grew: {card:?} -> {grown:?}"
        );
        assert_eq!(grown.x, card.x);
        assert!(
            grown.height > card.height,
            "the detail text did not extend the card: {card:?} -> {grown:?}"
        );
        assert!(
            grown.bottom() <= app.area().bottom() - 12,
            "the card grew out of the window: {grown:?}"
        );
        let close_after = controls(&app)
            .into_iter()
            .find(|(control, _, _)| *control == 0)
            .unwrap()
            .1;
        let disconnect_after = controls(&app)
            .into_iter()
            .find(|(control, _, _)| *control == 3)
            .unwrap()
            .1;
        assert_eq!(close_after, close, "Close moved under the pointer");
        assert_eq!(
            disconnect_after, disconnect,
            "Disconnect moved under the pointer"
        );
    }

    /// The 500ms post-observation holdback guards moving rows only; stationary ID-addressed
    /// Disconnect must stay clickable even while a server stalls.
    #[test]
    fn an_observation_withholds_moving_rows_but_never_the_selected_connections_actions() {
        let id = "c".repeat(32);
        let mut network = Network {
            selected: Some(id.clone()),
            ..Network::default()
        };
        network.open_panel();
        let connection = |state, detail: &str| Connection {
            detail: detail.into(),
            ..fixture_connection(id.clone(), state)
        };
        network.received(Ok(network_reply(vec![connection(
            State::Connected,
            "Connected.",
        )])));
        network.assume_settled();
        network.received(Ok(network_reply(vec![connection(
            State::Unavailable,
            "The server is not responding.",
        )])));
        assert!(network.stable_rows.pending().is_none());
        assert!(
            network.enabled(100),
            "the newly observed row is immediately usable without a timer"
        );
        assert!(network.enabled(0), "Close must never strand the panel");
        assert!(
            network.enabled(3),
            "the selected connection's Disconnect must survive its own change"
        );
        assert!(
            !network.enabled(5),
            "the state each action needs is still read from the observation"
        );
        network.click(3);
        assert!(
            network.requests.iter().any(
                |request| matches!(request, Request::Disconnect { id: asked } if *asked == id)
            ),
            "pressing Disconnect while the connection changed asked for nothing; \
             {} request(s) were queued",
            network.requests.len()
        );
    }

    #[test]
    fn add_location_accepts_typing_host_selection_and_a_bound_paste() {
        let mut network = Network::default();
        network.edit(false);
        network.key(Key::Character, TextFieldModifiers::default(), Some("work"));
        assert_eq!(network.editor.as_ref().unwrap().fields[0].text(), "work");
        assert_eq!(
            network.key(Key::Character, control(), Some("v")),
            Some(WindowClipboard::Wanted)
        );
        assert!(network.paste("-server"));
        network.click(11);
        network.key(
            Key::Character,
            TextFieldModifiers::default(),
            Some("/srv/projects"),
        );
        network.click(12);
        network.key(
            Key::Character,
            TextFieldModifiers::default(),
            Some("Work projects"),
        );
        network.click(15);
        assert!(network.owned_requests.iter().any(|command| matches!(&command.request, Request::Save { location, connect: false } if location.server == "work-server" && location.folder == "/srv/projects" && location.name == "Work projects")));
        assert!(
            network.editor.is_some(),
            "a queued save retains the typed form until confirmation"
        );
        network.edit(false);
        network.hosts = vec!["first".into(), "second".into()];
        network.click(17);
        network.click(201);
        assert_eq!(network.editor.as_ref().unwrap().fields[0].text(), "second");
    }
    #[test]
    fn authentication_is_immediately_usable_and_never_offers_a_secret_to_the_clipboard() {
        let id = "a".repeat(32);
        let mut network = Network {
            selected: Some(id.clone()),
            ..Network::default()
        };
        network.open_panel();
        let secret = "fixture-secret-730";
        network.received(Ok(network_reply(vec![Connection {
            question: Some(crate::network_locations_protocol::Question {
                serial: 7,
                text: "Passphrase".into(),
                confirmation: false,
            }),
            ..fixture_connection(id, State::NeedsAuthentication)
        }])));
        assert!(network.enabled(0));
        assert_eq!(network.field_focused(23), Some(true));
        assert!(network.enabled(19));
        assert!(network.enabled(20));
        network.click(0);
        assert!(!network.panel_open());
        assert_eq!(network.field_focused(23), Some(false));
        assert!(network.requests.is_empty());
        network.open_panel();
        assert_eq!(network.field_focused(23), Some(true));
        network.key(Key::Character, plain(), Some(secret));
        assert_eq!(network.answer.text(), secret);
        network.key(Key::Character, control(), Some("a"));
        assert_eq!(network.key(Key::Character, control(), Some("c")), None);
        assert!(!network.answer.display().contains(secret));
        network.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(network.answer.is_empty());
        assert!(matches!(
            network.requests.as_slice(),
            [Request::Answer { id, serial: 7, answer: Some(answer) }]
                if id == &"a".repeat(32) && answer == secret
        ));
        assert_eq!(network.field_focused(23), Some(false));
        assert!(!format!("{:?}", network.requests).contains(secret));
        let count = network.requests.len();
        network.key(Key::Enter, TextFieldModifiers::default(), None);
        assert_eq!(network.requests.len(), count);
    }
    #[test]
    fn a_panel_opening_keeps_one_identity_until_it_closes() {
        let mut network = Network::default();
        assert!(!network.panel_open());
        assert_eq!(network.panel_identity(), None);
        assert_eq!(network.panel_control_id(), None);
        network.show();
        let first = network.panel_identity().expect("show opens the panel");
        assert!(network.panel_open());
        assert_eq!(
            network.panel_control_id().as_deref(),
            Some(format!("network-{first}").as_str())
        );
        assert_eq!(network.panel_title(), "Network Locations");
        network.edit(false);
        assert_eq!(
            network.panel_identity(),
            Some(first),
            "the form is a page of the same opening"
        );
        assert_eq!(network.panel_title(), "Add / edit network location");
        network.click(17);
        assert_eq!(network.panel_identity(), Some(first));
        assert_eq!(network.panel_title(), "Choose a configured SSH host");
        network.click(17);
        assert_eq!(network.panel_title(), "Add / edit network location");
        network.key(Key::Escape, TextFieldModifiers::default(), None);
        assert!(!network.panel_open());
        assert_eq!(network.panel_identity(), None);
        assert_eq!(network.panel_control_id(), None);
        network.edit(false);
        let second = network.panel_identity().expect("Add opens the panel");
        assert!(second > first, "{second} is not an opening after {first}");
        network.click(0);
        assert_eq!(network.panel_identity(), None, "Close ends the opening");

        let connection = |state| base_connection("d".repeat(32), "Fixture", state);
        network.received(Ok(network_reply(vec![connection(State::Disconnected)])));
        network.assume_settled();
        network.open(0);
        let third = network
            .panel_identity()
            .expect("a location that has to connect first opens the panel");
        assert!(third > second);
        network.close_panel();
        assert_eq!(network.panel_identity(), None);
        network.received(Ok(network_reply(vec![connection(State::Connected)])));
        network.assume_settled();
        network.open(0);
        assert_eq!(
            network.panel_identity(),
            None,
            "a connected location opens in the browser, not in the panel"
        );
    }

    #[test]
    fn control_identities_name_the_control_the_location_or_the_host() {
        let mut network = Network::default();
        assert_eq!(network.control_id(0).as_deref(), Some("network-control-0"));
        for control in [19, 20, 23] {
            assert_eq!(network.control_id(control), None, "no question, no control");
        }
        assert_eq!(network.control_id(100), None, "no saved location, no row");
        assert_eq!(network.control_id(200), None, "no host, no row");
        network.received(Ok(Reply {
            connections: vec![base_connection(
                "e".repeat(32),
                "Fixture",
                State::Disconnected,
            )],
            hosts: vec!["alpha".into(), "x".repeat(200), "tab\there".into()],
            hosts_refreshed: true,
            ..Reply::default()
        }));
        assert_eq!(
            network.control_id(100).as_deref(),
            Some(format!("network-connection-{}", "e".repeat(32)).as_str())
        );
        assert_eq!(network.control_id(101), None);
        assert_eq!(
            network.control_id(200).as_deref(),
            Some("network-host-alpha")
        );
        assert_eq!(
            network.control_id(201),
            None,
            "an alias too long to be a bounded identity gets none"
        );
        assert_eq!(
            network.control_id(202),
            None,
            "an alias with a control character gets none"
        );
        network.selected = Some("e".repeat(32));
        network.connections[0].question = Some(crate::network_locations_protocol::Question {
            serial: 7,
            text: "Passphrase".into(),
            confirmation: false,
        });
        for control in [19, 20, 23] {
            assert_eq!(
                network.control_id(control).as_deref(),
                Some(format!("network-question-{}-7-{control}", "e".repeat(32)).as_str())
            );
        }
    }

    #[test]
    fn a_connected_location_opens_on_the_press_without_waiting_for_the_next_look() {
        let (directory, mut app) = raw_dir_app("network-open-now");
        app.resized(1000, 900);
        let shared = directory.path.join("shared");
        std::fs::create_dir(&shared).unwrap();
        app.deliver_network_settled(vec![Connection {
            local_path: shared.clone(),
            mount_identity: Some(1),
            ..base_connection("f".repeat(32), "Fixture", State::Connected)
        }]);
        app.take_requests();
        app.activate(crate::layout::Target::NetworkLocation(0), false);
        let asked = app.take_request_matching("the folder's check", |request| match request {
            crate::app::Request::InspectNavigation { path, .. } => Some(path),
            _ => None,
        });
        assert_eq!(asked, shared);
        assert!(!app.network.panel_open());
        assert_eq!(
            app.network.open_when_connected, None,
            "nothing is left waiting"
        );
    }

    #[test]
    fn connecting_through_the_panel_closes_it_and_ends_its_identity() {
        let (directory, mut app) = raw_dir_app("network-connect-closes");
        app.resized(1000, 900);
        let id = "f".repeat(32);
        let connection = |state, mount_identity| Connection {
            local_path: directory.path.clone(),
            mount_identity,
            ..base_connection(id.clone(), "Fixture", state)
        };
        app.deliver_network_settled(vec![connection(State::Disconnected, None)]);
        app.activate(crate::layout::Target::NetworkLocation(0), false);
        assert!(
            app.network.panel_open(),
            "a location that has to connect first opens the panel"
        );
        assert_eq!(
            app.network.open_when_connected.as_deref(),
            Some(id.as_str())
        );
        let command = app.take_request_matching("Connect command", |request| match request {
            crate::app::Request::NetworkOwned(command)
                if matches!(command.request, Request::Connect { .. }) =>
            {
                Some(command)
            }
            _ => None,
        });
        app.network_received(Ok(network_reply(vec![connection(
            State::Connected,
            Some(1),
        )])));
        assert!(
            app.network.panel_open(),
            "a poll cannot confirm an unacknowledged Connect"
        );
        app.worker_event(crate::worker::Event::NetworkOwned {
            identity: command.identity,
            reply: Ok(network_reply(vec![connection(State::Connected, Some(1))])),
        });
        assert!(!app.network.panel_open());
        assert_eq!(app.network.panel_identity(), None);
        assert_eq!(app.network.open_when_connected, None);
    }
}

#[cfg(test)]
#[path = "network/native_tests.rs"]
mod native_tests;
