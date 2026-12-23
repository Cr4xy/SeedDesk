//! UI-facing Network business owner. Widgets forward Actions and render view();
//! IDs, parsing, receipts, retry rules and workers stay here. Construction is inert.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use seeddesk_app_storage::owned_work::{Completion, OwnedWorkLane, RunWorkers, WorkerReply};
use seeddesk_locale::Language;

use super::{
    configuration::{self as c, Failure as F},
    configuration_locale::Catalog,
    nm::{self, hotspot, vpn},
    profile_client::Command,
    profile_state as profiles, proxy_preferences as proxy,
    vpn_client::{self, Guard},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewKind {
    Ethernet,
    Wifi,
    WireGuard,
    Hotspot { device: String },
}

#[derive(Clone, Debug)]
pub enum Action {
    Select(c::ProfileIdentity),
    Edit(c::ProfileIdentity, u64, c::Edit),
    Field(
        c::ProfileIdentity,
        u64,
        profiles::FieldId,
        profiles::FieldValue,
    ),
    Reload {
        profile: c::ProfileIdentity,
        discard: bool,
    },
    Save(c::ProfileIdentity),
    Delete {
        profile: c::ProfileIdentity,
        discard: bool,
        /// Whether the question the first press asks was answered.
        confirmed: bool,
    },
    Reconnect {
        profile: c::ProfileIdentity,
        device: String,
    },
    StartTunnel(c::ProfileIdentity),
    Stop(c::ActiveIdentity),
    StartHotspot {
        profile: c::ProfileIdentity,
        device: String,
        disruption_confirmed: bool,
    },
    Open(NewKind),
    Basic(String, profiles::BasicEdit),
    WireGuard(String, u64, WireGuardEdit),
    Hotspot(String, HotspotEdit),
    Submit(String),
    Cancel(String),
    LoadWireGuard {
        uuid: String,
        revision: u64,
        path: PathBuf,
    },
    ProxyLoad,
    ProxyReload,
    ProxyMode(proxy::ProxyMode),
    ProxyEdit(proxy::ProxyField, String),
    ProxySave,
    ProxyDiscard,
    SaveAll,
    DiscardAll,
    KeepEditing,
    Refresh,
}

#[derive(Clone, Debug)]
pub enum WireGuardEdit {
    Name(String),
    Interface(String),
    PrivateKey(super::enterprise::Secret),
    Addresses(String),
    Dns(String),
    ListenPort(String),
    Mtu(String),
    AddPeer,
    RemovePeer(usize),
    Peer(usize, PeerEdit),
}

#[derive(Clone, Debug)]
pub enum PeerEdit {
    PublicKey(String),
    PresharedKey(super::enterprise::Secret),
    Endpoint(String),
    AllowedIps(String),
    Keepalive(String),
}

#[derive(Clone, Debug)]
pub enum HotspotEdit {
    Name(String),
    Ssid(String),
    Passphrase(super::enterprise::Secret),
}

pub enum Form {
    Basic(profiles::BasicForm),
    WireGuard(vpn::Form<vpn::WireGuardTextDraft>),
    Hotspot {
        form: vpn::Form<hotspot::Draft>,
        capabilities: hotspot::Capabilities,
    },
}

pub struct NewDraft {
    pub uuid: String,
    pub form: Form,
    pub cancelled: bool,
    pub(super) revision: u64,
    pub(super) pending: Option<u64>,
    pub error: Option<F>,
}

impl NewDraft {
    pub(super) fn settings(&self) -> Result<seeddesk_app_services::dbus::Value, F> {
        match &self.form {
            Form::Basic(f) => f.settings(),
            Form::WireGuard(f) => f
                .draft()
                .parse()
                .and_then(|d| d.settings(&self.uuid))
                .map_err(F::Validation),
            Form::Hotspot { form, capabilities } => form
                .draft()
                .settings(&self.uuid, capabilities)
                .map_err(F::Validation),
        }
    }

    /// Whether the form still stands as it was opened, which is nothing to lose.
    fn untouched(&self) -> bool {
        match &self.form {
            Form::Basic(f) => {
                let opened = profiles::BasicForm {
                    error: f.error.clone(),
                    ..profiles::BasicForm::new(f.kind, f.uuid.clone())
                };
                *f == opened
            }
            Form::WireGuard(f) => *f.draft() == vpn::WireGuardTextDraft::default(),
            Form::Hotspot { form, capabilities } => {
                *form.draft() == hotspot::Draft::for_device(capabilities)
            }
        }
    }

    fn cancel(&mut self) {
        match &mut self.form {
            Form::Basic(f) => f.secret.0.clear(),
            Form::WireGuard(f) => f.cancel(),
            Form::Hotspot { form, .. } => form.cancel(),
        }
        self.cancelled = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseState {
    Clean,
    Unsaved,
    Pending,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dispatch {
    pub command: Command,
    pub guard: Option<Guard>,
}

enum Reply {
    Open {
        kind: NewKind,
        result: Result<(String, Option<(String, hotspot::Capabilities)>), F>,
    },
    WireGuard {
        uuid: String,
        revision: u64,
        result: Result<vpn::WireGuardTextDraft, F>,
    },
}

pub struct Configuration {
    pub profiles: profiles::Controller,
    pub forms: BTreeMap<String, NewDraft>,
    pub proxy: proxy::ProxyWorker,
    pub error: Option<F>,
    pub proxy_error: Option<proxy::ProxyWorkerError>,
    pub last_proxy: Option<proxy::ProxyOutcome>,
    pub language: Language,
    close_name: String,
    pub devices: Vec<(String, String)>,
    pub start_confirmation: Option<(c::ProfileIdentity, String)>,
    /// The saved profile the person is being asked about before it is deleted. Anything else they
    /// do withdraws the question.
    pub delete_confirmation: Option<c::ProfileIdentity>,
    outbox: Vec<Dispatch>,
    workers: RunWorkers,
    lane: OwnedWorkLane<Reply>,
    busy: bool,
    pub(super) profile_revision: u64,
    proxy_request: Option<proxy::ProxyRequest>,
}

impl Default for Configuration {
    fn default() -> Self {
        let language = seeddesk_app_services::regional::preferences().language;
        Self {
            profiles: Default::default(),
            forms: BTreeMap::new(),
            proxy: Default::default(),
            error: None,
            proxy_error: None,
            last_proxy: None,
            language,
            close_name: Catalog(language).text("the network settings"),
            devices: vec![],
            start_confirmation: None,
            delete_confirmation: None,
            outbox: vec![],
            workers: Default::default(),
            lane: Default::default(),
            busy: false,
            profile_revision: 0,
            proxy_request: None,
        }
    }
}

impl Configuration {
    /// Call once before admitting work. The run owner is joined after shell exit.
    pub fn with_runtime(workers: RunWorkers, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let mut model = Self {
            workers: workers.clone(),
            proxy: proxy::ProxyWorker::with_workers(workers),
            ..Self::default()
        };
        model.lane.wake_with(wake.clone());
        model.proxy.wake_with(wake);
        model
    }

    /// A language refresh changes presentation only, including pending/error text.
    pub fn set_language(&mut self, language: Language) {
        self.language = language;
        self.close_name = self.catalog().text("the network settings");
    }

    pub fn close_name(&self) -> &str {
        &self.close_name
    }

    pub fn take_commands(&mut self) -> Vec<Dispatch> {
        std::mem::take(&mut self.outbox)
    }

    fn queue(&mut self, command: Command, guard: Option<Guard>) {
        self.outbox.push(Dispatch { command, guard });
    }

    #[cfg(test)]
    pub fn dispatch_failed(&mut self, command: &Command) {
        self.absorb(command.failed(F::Unavailable));
    }

    pub fn absorb(&mut self, event: c::Event) {
        if matches!(
            &event,
            c::Event::Loaded { .. } | c::Event::Saved { .. } | c::Event::Deleted { .. }
        ) {
            self.profile_revision += 1;
        }
        self.profiles.absorb(event);
        // Controller owns token/owner/UUID fencing. Forms consume only its
        // accepted receipt or status, never a raw foreign service event.
        for (uuid, draft) in &mut self.forms {
            let (Some(creation), Some(token)) = (self.profiles.creations.get(uuid), draft.pending)
            else {
                continue;
            };
            let result = if let Some(p) = &creation.receipt {
                draft.error = None;
                vpn::CreationResult::Saved {
                    path: p.path.clone(),
                    uuid: p.uuid.clone(),
                }
            } else {
                match &creation.progress {
                    profiles::Progress::Failed(F::Uncertain) => vpn::CreationResult::Uncertain,
                    profiles::Progress::Failed(e) => {
                        draft.error = Some(e.clone());
                        vpn::CreationResult::Failed(e.message().into())
                    }
                    _ => continue,
                }
            };
            let definite = !matches!(result, vpn::CreationResult::Uncertain);
            match &mut draft.form {
                Form::Basic(form) => {
                    if matches!(result, vpn::CreationResult::Saved { .. }) {
                        form.secret.0.clear();
                    }
                }
                Form::WireGuard(form) => {
                    form.complete(token, result);
                }
                Form::Hotspot { form, .. } => {
                    form.complete(token, result);
                }
            }
            if definite {
                draft.pending = None;
            }
        }
        // A cancelled draft stays only while its save may still turn out to have gone through,
        // and then only if it did.
        let creations = &self.profiles.creations;
        self.forms.retain(|uuid, draft| {
            !draft.cancelled
                || draft.pending.is_some()
                || creations.get(uuid).is_some_and(|c| c.receipt.is_some())
        });
    }

    fn draft_unsaved(&self, uuid: &str, f: &NewDraft) -> bool {
        !f.cancelled
            && match self.profiles.creations.get(uuid) {
                Some(creation) => creation.receipt.is_none(),
                None => !f.untouched(),
            }
    }

    pub(super) fn proxy_dirty(&self) -> bool {
        self.proxy
            .model()
            .is_some_and(proxy::ProxyPreferences::is_dirty)
    }

    /// Whether anything typed here is not saved, whatever else is still running.
    pub(super) fn unsaved(&self) -> bool {
        self.profiles
            .editors
            .values()
            .any(profiles::Editor::is_dirty)
            || self.forms.iter().any(|(u, f)| self.draft_unsaved(u, f))
            || self.proxy_dirty()
    }

    /// Stop saving or stop showing one new-profile draft. A save already handed to NetworkManager
    /// is not taken back, so its card stays until the answer is there.
    fn cancel_draft(&mut self, uuid: &str) -> Result<(), F> {
        let saved = self
            .profiles
            .creations
            .get(uuid)
            .is_some_and(|c| c.receipt.is_some());
        let draft = self.forms.get_mut(uuid).ok_or(F::InvalidProfile)?;
        let dismissed = saved || draft.cancelled;
        draft.cancel();
        if dismissed || draft.pending.is_none() {
            self.forms.remove(uuid);
        }
        Ok(())
    }

    pub fn close_state(&self) -> CloseState {
        // Pending side effects take precedence over unsaved input. Neither
        // Don't save nor navigation may abandon an accepted save receipt.
        let profile_close = self.profiles.close_state();
        if profile_close == profiles::CloseState::OperationsPending
            || self.busy
            || self.proxy_request == Some(proxy::ProxyRequest::Save)
        {
            return CloseState::Pending;
        }
        if self.unsaved() {
            CloseState::Unsaved
        } else {
            CloseState::Clean
        }
    }

    pub fn leaving(&mut self) {
        let _ = self.proxy.discard_read();
    }

    fn start(&mut self, job: impl FnOnce() -> Reply + Send + 'static) -> Result<(), F> {
        if self.busy {
            return Err(F::Validation(
                "Wait for the current network operation to finish.".into(),
            ));
        }
        if !self.lane.start_owned(false, &self.workers, job) {
            return Err(F::Unavailable);
        }
        self.busy = true;
        Ok(())
    }

    fn owner(&self) -> Result<String, F> {
        if self.profiles.inventory_error.is_some() {
            return Err(F::Unavailable);
        }
        self.profiles
            .inventory
            .as_ref()
            .map(|i| i.owner.clone())
            .ok_or(F::Unavailable)
    }

    /// Deterministic service completion seam. Production generates the UUID on
    /// its finite worker; tests inject the service answer without host entropy.
    pub fn opened(
        &mut self,
        kind: NewKind,
        uuid: String,
        capabilities: Option<(String, hotspot::Capabilities)>,
    ) -> Result<(), F> {
        if self.forms.contains_key(&uuid) || self.profiles.creations.contains_key(&uuid) {
            return Err(F::InvalidProfile);
        }
        let form = match kind {
            NewKind::Ethernet => Form::Basic(profiles::BasicForm::new(
                profiles::NewKind::Ethernet,
                uuid.clone(),
            )),
            NewKind::Wifi => Form::Basic(profiles::BasicForm::new(
                profiles::NewKind::Wifi,
                uuid.clone(),
            )),
            NewKind::WireGuard => Form::WireGuard(Default::default()),
            NewKind::Hotspot { .. } => {
                let (owner, caps) = capabilities.ok_or(F::Unavailable)?;
                if owner != self.owner()? {
                    return Err(F::Changed);
                }
                caps.validate(&caps.interface).map_err(F::Validation)?;
                Form::Hotspot {
                    form: vpn::Form::new(hotspot::Draft::for_device(&caps)),
                    capabilities: caps,
                }
            }
        };
        self.forms.insert(
            uuid.clone(),
            NewDraft {
                uuid,
                form,
                cancelled: false,
                revision: 0,
                pending: None,
                error: None,
            },
        );
        Ok(())
    }

    fn editable(&mut self, uuid: &str) -> Result<&mut NewDraft, F> {
        let locked = self
            .profiles
            .creations
            .get(uuid)
            .is_some_and(|c| c.receipt.is_some() || c.retry_requires_refresh);
        let f = self.forms.get_mut(uuid).ok_or(F::InvalidProfile)?;
        if f.cancelled || f.pending.is_some() || locked {
            return Err(F::Changed);
        }
        f.revision += 1;
        f.error = None;
        Ok(f)
    }

    fn editable_at(&mut self, uuid: &str, revision: u64) -> Result<&mut NewDraft, F> {
        if self.forms.get(uuid).is_none_or(|f| f.revision != revision) {
            return Err(F::Changed);
        }
        self.editable(uuid)
    }

    fn submit(&mut self, uuid: &str) -> Result<(), F> {
        let owner = self.owner()?;
        let settings = {
            let f = self.forms.get(uuid).ok_or(F::InvalidProfile)?;
            if f.cancelled || f.pending.is_some() {
                return Err(F::Changed);
            }
            f.settings()?
        };
        let command = self.profiles.create_validated(owner, settings)?;
        let token = command.token();
        let draft = self.forms.get_mut(uuid).unwrap();
        let begin = match &mut draft.form {
            Form::Basic(_) => Ok(()),
            Form::WireGuard(f) => f.submit(token, uuid).map(|_| ()),
            Form::Hotspot { form, capabilities } => {
                form.submit(token, uuid, capabilities).map(|_| ())
            }
        };
        if let Err(e) = begin {
            self.profiles
                .absorb(command.failed(F::Validation(e.clone())));
            return Err(F::Validation(e));
        }
        draft.pending = Some(token);
        draft.error = None;
        let guard = match &draft.form {
            Form::Hotspot { capabilities, .. } => Some(Guard::HotspotCreate {
                device: capabilities.device.clone(),
            }),
            _ => None,
        };
        self.queue(command, guard);
        Ok(())
    }

    fn proxy_request(&mut self, request: proxy::ProxyRequest) {
        match self.proxy.submit(request) {
            Ok(_) => {
                self.proxy_request = Some(request);
                self.proxy_error = None;
            }
            Err(e) => self.proxy_error = Some(e),
        }
    }

    fn check_profile_target(&self, profile: &c::ProfileIdentity, revision: u64) -> Result<(), F> {
        if self.profiles.selected.as_ref() != Some(profile) || self.profile_revision != revision {
            Err(F::Changed)
        } else {
            Ok(())
        }
    }

    pub fn act(&mut self, action: Action) {
        self.error = None;
        if !matches!(action, Action::Delete { .. }) {
            self.delete_confirmation = None;
        }
        if let Err(e) = self.try_act(action) {
            self.error = Some(e);
        }
    }

    fn try_act(&mut self, action: Action) -> Result<(), F> {
        match action {
            Action::Select(p) => {
                self.profile_revision += 1;
                if let Some(cmd) = self.profiles.select(p) {
                    self.queue(cmd, None);
                }
            }
            Action::Edit(profile, rev, edit) => {
                self.check_profile_target(&profile, rev)?;
                self.profiles.edit(edit)?;
                self.profile_revision += 1;
            }
            Action::Field(profile, rev, id, value) => {
                self.check_profile_target(&profile, rev)?;
                self.profiles.set_field(&id, value)?;
                self.profile_revision += 1;
            }
            Action::Reload { profile, discard } => {
                let cmd = self.profiles.reload(&profile, discard)?;
                self.profile_revision += 1;
                self.queue(cmd, None);
            }
            Action::Save(p) => {
                let cmd = self.profiles.save(&p)?;
                self.queue(cmd, None);
            }
            Action::Delete {
                profile,
                discard,
                confirmed,
            } => {
                let asked = self.delete_confirmation.take();
                if !confirmed {
                    self.start_confirmation = None;
                    self.delete_confirmation = Some(profile);
                    return Ok(());
                }
                if asked.as_ref() != Some(&profile) {
                    return Err(F::Changed);
                }
                let cmd = self.profiles.delete(&profile, discard)?;
                self.queue(cmd, None);
            }
            Action::Reconnect { profile, device } => {
                let settings = &self
                    .profiles
                    .editors
                    .get(&profile)
                    .ok_or(F::InvalidProfile)?
                    .snapshot
                    .settings;
                let kind = settings
                    .entry("connection")
                    .map(|v| nm::text(v, "type"))
                    .unwrap_or_default();
                if kind == "vpn" || kind == "wireguard" {
                    return self.try_act(Action::StartTunnel(profile));
                }
                if settings
                    .entry("802-11-wireless")
                    .map(|v| nm::text(v, "mode"))
                    .as_deref()
                    == Some("ap")
                {
                    return self.try_act(Action::StartHotspot {
                        profile,
                        device,
                        disruption_confirmed: false,
                    });
                }
                let cmd = self
                    .profiles
                    .activate(&profile, device, nm::NO_OBJECT.into())?;
                self.queue(cmd, None);
            }
            Action::StartTunnel(p) => {
                let kind = self
                    .profiles
                    .inventory
                    .as_ref()
                    .and_then(|i| {
                        i.profiles
                            .iter()
                            .find(|e| e.identity().as_ref() == Some(&p))
                    })
                    .and_then(|e| match e.kind.as_deref() {
                        Some("wireguard") => Some(vpn::TunnelKind::WireGuard),
                        Some("vpn")
                            if e.vpn_service_type.as_deref().is_some_and(|s| !s.is_empty()) =>
                        {
                            Some(vpn::TunnelKind::Vpn)
                        }
                        _ => None,
                    })
                    .ok_or(F::InvalidProfile)?;
                let cmd = self
                    .profiles
                    .activate(&p, nm::NO_OBJECT.into(), nm::NO_OBJECT.into())?;
                self.queue(cmd, Some(Guard::Tunnel(kind)));
            }
            Action::Stop(a) => {
                let cmd = self.profiles.deactivate(&a)?;
                self.queue(cmd, None);
            }
            Action::StartHotspot {
                profile,
                device,
                disruption_confirmed,
            } => {
                if !disruption_confirmed {
                    self.start_confirmation = Some((profile, device));
                    return Ok(());
                }
                if self.start_confirmation.take() != Some((profile.clone(), device.clone())) {
                    return Err(F::Changed);
                }
                let cmd = self
                    .profiles
                    .activate(&profile, device.clone(), nm::NO_OBJECT.into())?;
                self.queue(
                    cmd,
                    Some(Guard::HotspotStart {
                        device,
                        disruption_confirmed,
                    }),
                );
            }
            Action::Open(kind) => self.start(move || {
                let result = vpn_client::new_uuid().and_then(|uuid| {
                    let caps = if let NewKind::Hotspot { device } = &kind {
                        let mut client =
                            super::client::Client::open().map_err(|_| F::Unavailable)?;
                        Some(vpn_client::capabilities(&mut client, device)?)
                    } else {
                        None
                    };
                    Ok((uuid, caps))
                });
                Reply::Open { kind, result }
            })?,
            Action::Basic(uuid, edit) => {
                let Form::Basic(form) = &mut self.editable(&uuid)?.form else {
                    return Err(F::InvalidProfile);
                };
                form.edit(edit);
            }
            Action::WireGuard(uuid, revision, edit) => {
                let Form::WireGuard(form) = &mut self.editable_at(&uuid, revision)?.form else {
                    return Err(F::InvalidProfile);
                };
                match edit {
                    WireGuardEdit::AddPeer => {
                        if !form.add_peer() {
                            return Err(F::InvalidProfile);
                        }
                    }
                    WireGuardEdit::RemovePeer(n) => {
                        if !form.remove_peer(n) {
                            return Err(F::InvalidProfile);
                        }
                    }
                    edit => {
                        let d = form.edit().ok_or(F::Changed)?;
                        match edit {
                            WireGuardEdit::Name(v) => d.name = v,
                            WireGuardEdit::Interface(v) => d.interface = v,
                            WireGuardEdit::PrivateKey(v) => d.private_key = v,
                            WireGuardEdit::Addresses(v) => d.addresses = v,
                            WireGuardEdit::Dns(v) => d.dns = v,
                            WireGuardEdit::ListenPort(v) => d.listen_port = v,
                            WireGuardEdit::Mtu(v) => d.mtu = v,
                            WireGuardEdit::Peer(n, edit) => {
                                let p = d.peers.get_mut(n).ok_or(F::InvalidProfile)?;
                                match edit {
                                    PeerEdit::PublicKey(v) => p.public_key = v,
                                    PeerEdit::PresharedKey(v) => p.preshared_key = v,
                                    PeerEdit::Endpoint(v) => p.endpoint = v,
                                    PeerEdit::AllowedIps(v) => p.allowed_ips = v,
                                    PeerEdit::Keepalive(v) => p.persistent_keepalive = v,
                                }
                            }
                            WireGuardEdit::AddPeer | WireGuardEdit::RemovePeer(_) => unreachable!(),
                        }
                    }
                }
            }
            Action::Hotspot(uuid, edit) => {
                let Form::Hotspot { form, .. } = &mut self.editable(&uuid)?.form else {
                    return Err(F::InvalidProfile);
                };
                let d = form.edit().ok_or(F::Changed)?;
                match edit {
                    HotspotEdit::Name(v) => d.name = v,
                    HotspotEdit::Ssid(v) => d.ssid = v,
                    HotspotEdit::Passphrase(v) => d.passphrase = v,
                }
            }
            Action::Submit(uuid) => {
                if let Err(e) = self.submit(&uuid) {
                    if let Some(f) = self.forms.get_mut(&uuid) {
                        f.error = Some(e.clone());
                    }
                    return Err(e);
                }
            }
            Action::Cancel(uuid) => {
                self.cancel_draft(&uuid)?;
            }
            Action::LoadWireGuard {
                uuid,
                revision,
                path,
            } => {
                let f = self.editable_at(&uuid, revision)?;
                let Form::WireGuard(form) = &f.form else {
                    return Err(F::InvalidProfile);
                };
                let (name, interface, revision) = (
                    form.draft().name.clone(),
                    form.draft().interface.clone(),
                    f.revision,
                );
                self.start(move || Reply::WireGuard {
                    uuid,
                    revision,
                    result: vpn_client::wireguard_file(&path, &name, &interface),
                })?;
            }
            Action::ProxyLoad => self.proxy_request(proxy::ProxyRequest::Load),
            Action::ProxyReload => self.proxy_request(proxy::ProxyRequest::Reload),
            Action::ProxySave => self.proxy_request(proxy::ProxyRequest::Save),
            Action::ProxyMode(mode) => self.proxy_error = self.proxy.set_mode(mode).err(),
            Action::ProxyEdit(field, text) => self.proxy_error = self.proxy.edit(field, text).err(),
            Action::ProxyDiscard => self.proxy_error = self.proxy.cancel().err(),
            Action::SaveAll => {
                // Validate retained forms before starting any new writes.
                let uuids: Vec<_> = self
                    .forms
                    .iter()
                    .filter(|(u, f)| f.pending.is_none() && self.draft_unsaved(u, f))
                    .map(|(u, _)| u.clone())
                    .collect();
                for u in &uuids {
                    self.forms[u].settings()?;
                }
                let proxy_dirty = self.proxy_dirty();
                if proxy_dirty {
                    self.proxy.model().unwrap().validate().map_err(|_| {
                        F::Validation("Check the proxy fields before saving.".into())
                    })?;
                }
                for cmd in self.profiles.save_before_close()? {
                    self.queue(cmd, None);
                }
                for u in uuids {
                    self.submit(&u)?;
                }
                if proxy_dirty {
                    self.proxy_request(proxy::ProxyRequest::Save);
                }
            }
            Action::DiscardAll => {
                if self.close_state() == CloseState::Pending {
                    return Err(F::Validation(
                        "Wait for the current network operation to finish.".into(),
                    ));
                }
                self.profiles.discard_before_close();
                self.profile_revision += 1;
                let drafts: Vec<_> = self
                    .forms
                    .iter()
                    .filter(|(uuid, draft)| {
                        !draft.cancelled
                            && self
                                .profiles
                                .creations
                                .get(*uuid)
                                .is_none_or(|c| c.receipt.is_none())
                    })
                    .map(|(uuid, _)| uuid.clone())
                    .collect();
                for uuid in drafts {
                    self.cancel_draft(&uuid)?;
                }
                if self.proxy.is_busy() {
                    let _ = self.proxy.discard_read();
                } else if self.proxy.model().is_some() {
                    self.proxy_error = self.proxy.cancel().err();
                }
            }
            Action::KeepEditing => self.start_confirmation = None,
            Action::Refresh => {} // App translates this to the existing host Reread.
        }
        Ok(())
    }

    /// Poll on the independent worker wake, even when NetworkManager is absent.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(event) = self.proxy.poll() {
            self.proxy_request = None;
            self.proxy_error = event.result.as_ref().err().copied();
            self.last_proxy = event.result.ok();
            changed = true;
        }
        let Some(received) = self.lane.work.try_receive() else {
            return changed;
        };
        self.busy = false;
        let completion = if matches!(&received.reply, WorkerReply::Disconnected) {
            Completion::Failed
        } else {
            Completion::Succeeded
        };
        match received.reply {
            WorkerReply::Answer(Reply::Open { kind, result }) => {
                if let Err(e) = result.and_then(|(uuid, caps)| self.opened(kind, uuid, caps)) {
                    self.error = Some(e);
                }
            }
            WorkerReply::Answer(Reply::WireGuard {
                uuid,
                revision,
                result,
            }) => {
                if let Some(f) = self
                    .forms
                    .get_mut(&uuid)
                    .filter(|f| !f.cancelled && f.pending.is_none() && f.revision == revision)
                {
                    match result {
                        Ok(draft) => {
                            if let Form::WireGuard(form) = &mut f.form {
                                *form = vpn::Form::new(draft);
                                f.revision += 1;
                            }
                        }
                        Err(e) => f.error = Some(e),
                    }
                }
            }
            WorkerReply::Disconnected => {
                self.error = Some(F::Unavailable);
            }
        }
        let _ = self.lane.work.accept(&received.token, completion);
        true
    }

    pub fn catalog(&self) -> Catalog {
        Catalog(self.language)
    }
}
