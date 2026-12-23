//! Ready widget metadata. No rendering, parsing, credentials policy or I/O.

use super::configuration_locale::Catalog;
use super::{
    configuration as c,
    configuration_app::{
        Action, CloseState, Configuration, Form, HotspotEdit, NewKind, PeerEdit, WireGuardEdit,
    },
    profile_client::Operation,
    profile_state::{self, FieldId, FieldValue},
    proxy_preferences as proxy,
};

const OPERATIONS: [Operation; 5] = [
    Operation::Load,
    Operation::Save,
    Operation::Delete,
    Operation::Activate,
    Operation::Deactivate,
];

#[derive(Clone, Debug)]
pub enum InputValue {
    Text(String),
    Secret(super::enterprise::Secret),
    Toggle(bool),
    Choice(usize),
}

#[derive(Clone, Debug)]
pub enum InputTarget {
    Profile(c::ProfileIdentity, u64, profile_state::Field),
    Basic(String, BasicField),
    WireGuard(String, u64, WireGuardField),
    Hotspot(String, HotspotField),
    Proxy(proxy::ProxyField),
    ProxyMode,
}

#[derive(Clone, Copy, Debug)]
pub enum BasicField {
    Name,
    Interface,
    Ssid,
    Hidden,
    Security,
    Secret,
}

#[derive(Clone, Copy, Debug)]
pub enum WireGuardField {
    Name,
    Interface,
    PrivateKey,
    Addresses,
    Dns,
    ListenPort,
    Mtu,
    PublicKey(usize),
    PresharedKey(usize),
    Endpoint(usize),
    AllowedIps(usize),
    Keepalive(usize),
}

#[derive(Clone, Copy, Debug)]
pub enum HotspotField {
    Name,
    Ssid,
    Passphrase,
}

impl InputTarget {
    /// A widget returns its displayed value; the adapter decides the typed edit.
    pub fn action(&self, value: InputValue) -> Result<Action, c::Failure> {
        use super::profile_state::BasicEdit as B;
        use BasicField as Bf;
        use HotspotEdit as H;
        use HotspotField as Hf;
        use InputValue as V;
        use PeerEdit as P;
        use WireGuardEdit as W;
        use WireGuardField as Wf;
        let bad = || c::Failure::InvalidProfile;
        Ok(match (self, value) {
            (Self::Profile(p, rev, f), v) => Action::Field(
                p.clone(),
                *rev,
                f.id.clone(),
                match v {
                    V::Text(v) => FieldValue::Text(v),
                    V::Toggle(v) => FieldValue::Toggle(v),
                    V::Choice(n) => {
                        let FieldValue::Method { choices, .. } = &f.value else {
                            return Err(bad());
                        };
                        FieldValue::Method {
                            selected: choices.get(n).ok_or_else(bad)?.clone(),
                            choices: choices.clone(),
                        }
                    }
                    _ => return Err(bad()),
                },
            ),
            (Self::Basic(u, k), v) => Action::Basic(
                u.clone(),
                match (k, v) {
                    (Bf::Name, V::Text(v)) => B::Name(v),
                    (Bf::Interface, V::Text(v)) => B::Interface(v),
                    (Bf::Ssid, V::Text(v)) => B::Ssid(v),
                    (Bf::Hidden, V::Toggle(v)) => B::Hidden(v),
                    (Bf::Secret, V::Secret(v)) => B::Secret(v),
                    (Bf::Security, V::Choice(n)) => B::Security(*PERSONAL.get(n).ok_or_else(bad)?),
                    _ => return Err(bad()),
                },
            ),
            (Self::WireGuard(u, rev, k), v) => Action::WireGuard(
                u.clone(),
                *rev,
                match (k, v) {
                    (Wf::Name, V::Text(v)) => W::Name(v),
                    (Wf::Interface, V::Text(v)) => W::Interface(v),
                    (Wf::PrivateKey, V::Secret(v)) => W::PrivateKey(v),
                    (Wf::Addresses, V::Text(v)) => W::Addresses(v),
                    (Wf::Dns, V::Text(v)) => W::Dns(v),
                    (Wf::ListenPort, V::Text(v)) => W::ListenPort(v),
                    (Wf::Mtu, V::Text(v)) => W::Mtu(v),
                    (Wf::PublicKey(n), V::Text(v)) => W::Peer(*n, P::PublicKey(v)),
                    (Wf::PresharedKey(n), V::Secret(v)) => W::Peer(*n, P::PresharedKey(v)),
                    (Wf::Endpoint(n), V::Text(v)) => W::Peer(*n, P::Endpoint(v)),
                    (Wf::AllowedIps(n), V::Text(v)) => W::Peer(*n, P::AllowedIps(v)),
                    (Wf::Keepalive(n), V::Text(v)) => W::Peer(*n, P::Keepalive(v)),
                    _ => return Err(bad()),
                },
            ),
            (Self::Hotspot(u, k), v) => Action::Hotspot(
                u.clone(),
                match (k, v) {
                    (Hf::Name, V::Text(v)) => H::Name(v),
                    (Hf::Ssid, V::Text(v)) => H::Ssid(v),
                    (Hf::Passphrase, V::Secret(v)) => H::Passphrase(v),
                    _ => return Err(bad()),
                },
            ),
            (Self::Proxy(k), V::Text(v)) => Action::ProxyEdit(*k, v),
            (Self::ProxyMode, V::Choice(n)) => {
                Action::ProxyMode(*proxy::ProxyMode::ALL.get(n).ok_or_else(bad)?)
            }
            _ => return Err(bad()),
        })
    }
}

const PERSONAL: [super::model::Security; 4] = [
    super::model::Security::Open,
    super::model::Security::Wpa,
    super::model::Security::Wpa2,
    super::model::Security::Wpa3,
];

pub struct Field {
    pub label: String,
    pub target: InputTarget,
    pub value: InputValue,
    pub choices: Vec<String>,
    pub read_only: Option<String>,
}

pub struct Control {
    pub label: String,
    pub action: Action,
    pub enabled: bool,
    pub reason: Option<String>,
}

pub struct ProfileRow {
    pub label: String,
    pub kind: String,
    pub identity: Option<c::ProfileIdentity>,
    pub select: Option<Control>,
    pub unavailable: Option<String>,
}

pub enum FileTarget {
    WireGuard(String, u64),
}

impl FileTarget {
    pub fn select(&self, path: std::path::PathBuf) -> Action {
        match self {
            Self::WireGuard(uuid, revision) => Action::LoadWireGuard {
                uuid: uuid.clone(),
                revision: *revision,
                path,
            },
        }
    }
}

pub struct FileSelection {
    pub label: String,
    pub target: FileTarget,
    pub current: std::path::PathBuf,
    pub enabled: bool,
}

pub struct DraftView {
    pub file: Option<FileSelection>,
    pub uuid: String,
    pub title: String,
    pub fields: Vec<Field>,
    pub controls: Vec<Control>,
    pub message: Option<String>,
    pub receipt: Option<c::ProfileIdentity>,
}

pub struct ProfileView {
    pub identity: c::ProfileIdentity,
    pub fields: Vec<Field>,
    pub controls: Vec<Control>,
    pub statuses: Vec<String>,
    pub feedback: Option<String>,
    pub dirty: bool,
    /// Asked beside the controls it is about.
    pub confirmation: Option<Confirmation>,
}

pub struct ProxyView {
    pub fields: Vec<Field>,
    pub controls: Vec<Control>,
    pub notices: Vec<String>,
    pub message: Option<String>,
}

pub struct Confirmation {
    pub message: String,
    pub confirm: Control,
    pub cancel: Control,
}

pub struct View {
    pub confirmation: Option<Confirmation>,
    pub profiles: Vec<ProfileRow>,
    pub selected: Option<ProfileView>,
    pub active: Vec<(c::ActiveConnection, Control)>,
    pub drafts: Vec<DraftView>,
    pub proxy: ProxyView,
    pub controls: Vec<Control>,
    pub message: Option<String>,
}

fn btn(cat: Catalog, label: &str, action: Action, reason: Option<String>) -> Control {
    Control {
        label: cat.text(label),
        action,
        enabled: reason.is_none(),
        reason,
    }
}

fn plain_btn(cat: Catalog, label: &str, action: Action) -> Control {
    btn(cat, label, action, None)
}

struct FieldList<'a> {
    cat: Catalog,
    ro: &'a Option<String>,
    out: Vec<Field>,
}

impl<'a> FieldList<'a> {
    fn new(cat: Catalog, ro: &'a Option<String>) -> Self {
        Self {
            cat,
            ro,
            out: vec![],
        }
    }

    fn push(&mut self, label: &str, target: InputTarget, value: InputValue, choices: Vec<String>) {
        self.out.push(Field {
            label: self.cat.text(label),
            target,
            value,
            choices,
            read_only: self.ro.clone(),
        });
    }

    fn text(&mut self, label: &str, target: InputTarget, value: &str) {
        self.push(label, target, InputValue::Text(value.into()), vec![]);
    }

    fn secret(&mut self, label: &str, target: InputTarget, value: &super::enterprise::Secret) {
        self.push(label, target, InputValue::Secret(value.clone()), vec![]);
    }
}

fn profile_statuses(
    cat: Catalog,
    ctl: &profile_state::Controller,
    p: &c::ProfileIdentity,
) -> Vec<String> {
    OPERATIONS
        .into_iter()
        .filter_map(|op| cat.progress(&ctl.operation(p, op)))
        .collect()
}

/// Keep a refusal visible even when a separate earlier connection succeeded.
fn profile_feedback(
    cat: Catalog,
    ctl: &profile_state::Controller,
    p: &c::ProfileIdentity,
) -> Option<String> {
    use profile_state::Progress as P;
    let states = OPERATIONS.map(|op| ctl.operation(p, op));
    let state = states
        .iter()
        .find(|s| matches!(s, P::Failed(_)))
        .or_else(|| {
            states
                .iter()
                .find(|s| matches!(s, P::Pending(_) | P::Requested(_)))
        })
        .or_else(|| states.iter().rev().find(|s| !matches!(s, P::Idle)))?;
    cat.progress(state)
}

fn readonly(cat: Catalog, reason: c::ReadOnly) -> String {
    cat.text(match reason {
        c::ReadOnly::UnsupportedMethod => "This addressing method is read-only.",
        c::ReadOnly::UnsupportedValue => "This value cannot safely be edited here.",
        c::ReadOnly::LegacyRepresentation => "This profile uses a legacy representation.",
        c::ReadOnly::DisabledMethod => "Enable addressing to edit this field.",
    })
}

fn profile_label(id: &FieldId) -> &'static str {
    use c::IpField as I;
    match id {
        FieldId::Name => "Profile name",
        FieldId::Autoconnect => "Connect automatically",
        FieldId::Address(..) => "Address (CIDR)",
        FieldId::Route(_, _, c::RouteField::Destination) => "Route destination (CIDR)",
        FieldId::Route(_, _, c::RouteField::NextHop) => "Next hop",
        FieldId::Route(_, _, c::RouteField::Metric) => "Route metric",
        FieldId::Ip(_, k) => match k {
            I::Method => "Addressing",
            I::Addresses => "Addresses",
            I::Gateway => "Gateway",
            I::Dns => "DNS servers",
            I::SearchDomains => "DNS search domains",
            I::IgnoreAutoDns => "Ignore automatic DNS",
            I::Routes => "Routes",
            I::NeverDefault => "Never use as default route",
            I::RouteMetric => "Route metric",
        },
    }
}

fn method_label(method: &c::Method) -> &str {
    match method {
        c::Method::Auto => "Automatic",
        c::Method::Manual => "Manual",
        c::Method::Disabled => "Disabled",
        c::Method::Unsupported(_) => "Unsupported",
    }
}

fn setting_text(settings: &seeddesk_app_services::dbus::Value, section: &str, key: &str) -> String {
    settings
        .entry(section)
        .map(|v| super::nm::text(v, key))
        .unwrap_or_default()
}

impl Configuration {
    pub fn view(&self) -> View {
        let cat = self.catalog();
        let wait = cat.text("Wait for the current network operation to finish.");
        let no_service = self
            .profiles
            .inventory_error
            .as_ref()
            .map(|e| cat.failure(e))
            .or_else(|| {
                self.profiles
                    .inventory
                    .is_none()
                    .then(|| cat.text("Waiting for saved profiles…"))
            });
        let inv = self.profiles.inventory.as_ref();

        let profiles = inv
            .map(|i| {
                i.profiles
                    .iter()
                    .map(|p| {
                        let id = p.identity();
                        let reason = p.unreadable.as_ref().map(|e| cat.failure(e));
                        let why = reason.clone().or_else(|| no_service.clone());
                        ProfileRow {
                            label: p
                                .name
                                .clone()
                                .unwrap_or_else(|| cat.text("Restricted profile")),
                            kind: p.kind.clone().unwrap_or_default(),
                            identity: id.clone(),
                            select: id
                                .map(|id| btn(cat, "Edit saved profile", Action::Select(id), why)),
                            unavailable: reason,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let active = inv
            .map(|i| {
                i.active
                    .iter()
                    .map(|a| {
                        let stop = Action::Stop(a.identity.clone());
                        (
                            a.clone(),
                            btn(cat, "Disconnect this connection", stop, no_service.clone()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut controls = vec![
            plain_btn(cat, "New Ethernet profile", Action::Open(NewKind::Ethernet)),
            plain_btn(cat, "New Wi-Fi profile", Action::Open(NewKind::Wifi)),
            plain_btn(
                cat,
                "New WireGuard profile",
                Action::Open(NewKind::WireGuard),
            ),
        ];
        for (device, _) in &self.devices {
            let open = Action::Open(NewKind::Hotspot {
                device: device.clone(),
            });
            controls.push(btn(cat, "New hotspot", open, no_service.clone()));
        }
        let clean = (!self.unsaved()).then(|| cat.text("No unsaved changes."));
        let undiscardable = clean
            .clone()
            .or_else(|| (self.close_state() == CloseState::Pending).then(|| wait.clone()));
        controls.extend([
            plain_btn(cat, "Refresh profiles", Action::Refresh),
            btn(cat, "Save all drafts", Action::SaveAll, clean.clone()),
            btn(cat, "Discard all drafts", Action::DiscardAll, undiscardable),
        ]);

        let confirmation = self.start_confirmation.as_ref().map(|(profile, device)| Confirmation {
            message: cat.text("Starting this hotspot may disconnect the Wi-Fi connection on the same radio. Use another connection for internet sharing."),
            confirm: plain_btn(
                cat,
                "Start hotspot",
                Action::StartHotspot {
                    profile: profile.clone(),
                    device: device.clone(),
                    disruption_confirmed: true,
                },
            ),
            cancel: plain_btn(cat, "Keep editing", Action::KeepEditing),
        });

        View {
            confirmation,
            profiles,
            selected: self
                .profiles
                .selected
                .as_ref()
                .map(|p| self.profile_view(cat, p, &wait, &no_service)),
            active,
            drafts: self
                .forms
                .iter()
                .map(|(u, d)| self.draft_view(cat, u, d, &wait, &no_service))
                .collect(),
            proxy: self.proxy_view(cat, &wait),
            controls,
            message: self.error.as_ref().map(|e| cat.failure(e)).or(no_service),
        }
    }

    fn profile_view(
        &self,
        cat: Catalog,
        p: &c::ProfileIdentity,
        wait: &str,
        no_service: &Option<String>,
    ) -> ProfileView {
        let statuses = profile_statuses(cat, &self.profiles, p);
        let feedback = profile_feedback(cat, &self.profiles, p);
        let reload = Action::Reload {
            profile: p.clone(),
            discard: true,
        };
        let Some(e) = self.profiles.editors.get(p) else {
            return ProfileView {
                identity: p.clone(),
                feedback,
                fields: vec![],
                dirty: false,
                confirmation: None,
                controls: vec![plain_btn(cat, "Reload and discard draft", reload)],
                statuses,
            };
        };

        let blocked = if e.conflict || e.needs_reload {
            Some(cat.text("Reload this profile before changing it."))
        } else {
            no_service.clone()
        };
        let op_busy = OPERATIONS[1..].iter().any(|&op| {
            matches!(
                self.profiles.operation(p, op),
                profile_state::Progress::Pending(_) | profile_state::Progress::Requested(_)
            )
        });
        let edit_act = |edit| Action::Edit(p.clone(), self.profile_revision, edit);
        let (mut fields, mut controls) = (vec![], vec![]);

        for f in e.fields() {
            let reason = f
                .read_only
                .map(|r| readonly(cat, r))
                .or_else(|| blocked.clone());
            if let FieldValue::Collection { length } = f.value {
                let FieldId::Ip(fam, kind) = f.id else {
                    continue;
                };
                let addr = kind == c::IpField::Addresses;
                let (add_lbl, rm_lbl) = if addr {
                    ("Add address", "Remove address")
                } else {
                    ("Add route", "Remove route")
                };
                let add_edit = if addr {
                    c::Edit::AddAddress(fam)
                } else {
                    c::Edit::AddRoute(fam)
                };
                controls.push(btn(cat, add_lbl, edit_act(add_edit), reason.clone()));
                for n in 0..length {
                    let rm = if addr {
                        c::Edit::RemoveAddress(fam, n)
                    } else {
                        c::Edit::RemoveRoute(fam, n)
                    };
                    controls.push(btn(cat, rm_lbl, edit_act(rm), reason.clone()));
                }
                continue;
            }
            let (value, choices) = match &f.value {
                FieldValue::Text(v) => (InputValue::Text(v.clone()), vec![]),
                FieldValue::Toggle(v) => (InputValue::Toggle(*v), vec![]),
                FieldValue::Method { selected, choices } => (
                    InputValue::Choice(
                        choices
                            .iter()
                            .position(|v| v == selected)
                            .unwrap_or(choices.len()),
                    ),
                    choices.iter().map(|m| cat.text(method_label(m))).collect(),
                ),
                FieldValue::Collection { .. } => unreachable!(),
            };
            let base = cat.text(profile_label(&f.id));
            let label = match &f.id {
                FieldId::Ip(fam, _) | FieldId::Address(fam, _) | FieldId::Route(fam, _, _) => {
                    format!(
                        "{} · {base}",
                        if *fam == c::Family::V4 {
                            "IPv4"
                        } else {
                            "IPv6"
                        }
                    )
                }
                _ => base,
            };
            fields.push(Field {
                label,
                target: InputTarget::Profile(p.clone(), self.profile_revision, f.clone()),
                value,
                choices,
                read_only: reason,
            });
        }

        let dirty_reason = || {
            e.is_dirty()
                .then(|| cat.text("Save or discard the draft first."))
        };
        let save_reason = op_busy
            .then(|| wait.to_owned())
            .or_else(|| blocked.clone())
            .or_else(|| e.validate().err().map(|err| cat.failure(&err)))
            .or_else(|| (!e.is_dirty()).then(|| cat.text("No unsaved changes.")));
        let delete = Action::Delete {
            profile: p.clone(),
            discard: false,
            confirmed: false,
        };
        let undeletable = blocked.clone().or_else(dirty_reason);
        let confirmation = (self.delete_confirmation.as_ref() == Some(p)).then(|| Confirmation {
            message: cat.format(
                "Delete “{name}” from this computer? Its addresses and any passwords and keys saved with it go too, and this cannot be undone.",
                &[("name", &setting_text(&e.snapshot.settings, "connection", "id"))],
            ),
            confirm: btn(
                cat,
                "Delete saved profile",
                Action::Delete {
                    profile: p.clone(),
                    discard: false,
                    confirmed: true,
                },
                undeletable.clone(),
            ),
            cancel: plain_btn(cat, "Cancel", Action::KeepEditing),
        });
        let mut delete = btn(cat, "Delete saved profile", delete, undeletable);
        // The question has that button too, and one at a time is enough.
        delete.enabled &= confirmation.is_none();
        controls.extend([
            btn(cat, "Save profile", Action::Save(p.clone()), save_reason),
            btn(cat, "Reload and discard draft", reload, no_service.clone()),
            delete,
        ]);

        let kind = setting_text(&e.snapshot.settings, "connection", "type");
        if setting_text(&e.snapshot.settings, "802-11-wireless", "mode") == "ap" {
            for (device, _) in &self.devices {
                let start = Action::StartHotspot {
                    profile: p.clone(),
                    device: device.clone(),
                    disruption_confirmed: false,
                };
                controls.push(btn(cat, "Start hotspot", start, blocked.clone()));
            }
        } else {
            let action = if kind == "vpn" || kind == "wireguard" {
                Action::StartTunnel(p.clone())
            } else {
                Action::Reconnect {
                    profile: p.clone(),
                    device: super::nm::NO_OBJECT.into(),
                }
            };
            let tunnel_bad = (kind == "vpn"
                && setting_text(&e.snapshot.settings, "vpn", "service-type").is_empty())
            .then(|| cat.failure(&c::Failure::InvalidProfile));
            let reason = tunnel_bad.or_else(|| blocked.clone()).or_else(dirty_reason);
            controls.push(btn(cat, "Reconnect selected profile", action, reason));
        }

        ProfileView {
            identity: p.clone(),
            fields,
            controls,
            statuses,
            feedback,
            dirty: e.is_dirty(),
            confirmation,
        }
    }

    fn draft_view(
        &self,
        cat: Catalog,
        uuid: &str,
        draft: &super::configuration_app::NewDraft,
        wait: &str,
        no_service: &Option<String>,
    ) -> DraftView {
        let creation = self.profiles.creations.get(uuid);
        let form_pending = match &draft.form {
            Form::Basic(_) => draft.pending.is_some(),
            Form::WireGuard(form) => form.pending().is_some(),
            Form::Hotspot { form, .. } => form.pending().is_some(),
        };
        let locked = draft.cancelled
            || form_pending
            || creation.is_some_and(|c| c.receipt.is_some() || c.retry_requires_refresh);
        let saved = creation.is_some_and(|c| c.receipt.is_some());
        // Nothing is left to type into a draft that was saved or given up.
        let finished = saved || draft.cancelled;
        let ro = locked.then(|| wait.to_owned());
        let mut fl = FieldList::new(cat, &ro);
        let mut controls = vec![];

        let title = match &draft.form {
            Form::Basic(f) => {
                use BasicField as Bf;
                let t = |k| InputTarget::Basic(uuid.to_owned(), k);
                fl.text("Profile name", t(Bf::Name), &f.name);
                if f.kind == profile_state::NewKind::Ethernet {
                    fl.text("Interface", t(Bf::Interface), &f.interface);
                    "New Ethernet profile"
                } else {
                    let sec = PERSONAL.iter().position(|v| v == &f.security).unwrap_or(0);
                    let choices = ["Open network", "WPA", "WPA2", "WPA3"]
                        .map(|v| cat.text(v))
                        .to_vec();
                    fl.text("Wi-Fi name", t(Bf::Ssid), &f.ssid);
                    fl.push(
                        "Hidden network",
                        t(Bf::Hidden),
                        InputValue::Toggle(f.hidden),
                        vec![],
                    );
                    fl.push(
                        "Security",
                        t(Bf::Security),
                        InputValue::Choice(sec),
                        choices,
                    );
                    fl.secret("Passphrase", t(Bf::Secret), &f.secret);
                    "New Wi-Fi profile"
                }
            }
            Form::WireGuard(f) => {
                use WireGuardField as Wf;
                let d = f.draft();
                let t = |k| InputTarget::WireGuard(uuid.to_owned(), draft.revision, k);
                for (label, k, v) in [
                    ("Profile name", Wf::Name, &d.name),
                    ("Interface", Wf::Interface, &d.interface),
                    ("Addresses", Wf::Addresses, &d.addresses),
                    ("DNS servers", Wf::Dns, &d.dns),
                    ("Listen port", Wf::ListenPort, &d.listen_port),
                    ("MTU", Wf::Mtu, &d.mtu),
                ] {
                    fl.text(label, t(k), v);
                }
                fl.secret("Private key", t(Wf::PrivateKey), &d.private_key);
                let wg = |edit| Action::WireGuard(uuid.to_owned(), draft.revision, edit);
                controls.push(btn(cat, "Add peer", wg(WireGuardEdit::AddPeer), ro.clone()));
                for (n, p) in d.peers.iter().enumerate() {
                    for (label, k, v) in [
                        ("Public key", Wf::PublicKey(n), &p.public_key),
                        ("Endpoint", Wf::Endpoint(n), &p.endpoint),
                        ("Allowed IPs", Wf::AllowedIps(n), &p.allowed_ips),
                        (
                            "Persistent keepalive",
                            Wf::Keepalive(n),
                            &p.persistent_keepalive,
                        ),
                    ] {
                        fl.text(label, t(k), v);
                    }
                    fl.secret("Preshared key", t(Wf::PresharedKey(n)), &p.preshared_key);
                    let rm = wg(WireGuardEdit::RemovePeer(n));
                    controls.push(btn(cat, "Remove peer", rm, ro.clone()));
                }
                "New WireGuard profile"
            }
            Form::Hotspot { form, .. } => {
                let d = form.draft();
                let t = |k| InputTarget::Hotspot(uuid.to_owned(), k);
                fl.text("Profile name", t(HotspotField::Name), &d.name);
                fl.text("Wi-Fi name", t(HotspotField::Ssid), &d.ssid);
                fl.secret("Passphrase", t(HotspotField::Passphrase), &d.passphrase);
                "New hotspot"
            }
        };

        let fields = if finished { vec![] } else { fl.out };
        let validation = (!finished).then(|| draft.settings().err()).flatten();
        let save_reason = ro
            .or_else(|| no_service.clone())
            .or_else(|| validation.as_ref().map(|e| cat.failure(e)));
        let cancel = Action::Cancel(uuid.to_owned());
        if finished {
            // While the save is still running its answer decides what this card says.
            let answered = saved || creation.is_some_and(|c| c.retry_requires_refresh);
            let running = (!answered).then(|| wait.to_owned());
            controls = vec![btn(cat, "Dismiss", cancel, running)];
        } else {
            controls.extend([
                btn(
                    cat,
                    "Save new profile",
                    Action::Submit(uuid.to_owned()),
                    save_reason,
                ),
                plain_btn(cat, "Cancel and clear credentials", cancel),
            ]);
        }

        let form_status = match &draft.form {
            Form::Basic(_) => None,
            Form::WireGuard(f) => f.status.as_deref(),
            Form::Hotspot { form, .. } => form.status.as_deref(),
        };
        let message = if draft.cancelled && saved {
            Some(cat.text("The profile was saved before cancellation. It remains in saved profiles; it has not been started."))
        } else {
            form_status.map(|s| cat.text(s))
        }
        .or_else(|| {
            draft
                .error
                .as_ref()
                .or(validation.as_ref())
                .map(|e| cat.failure(e))
                .or_else(|| creation.and_then(|c| cat.progress(&c.progress)))
        });

        DraftView {
            file: (!finished && matches!(draft.form, Form::WireGuard(_))).then(|| FileSelection {
                label: cat.text("Load WireGuard configuration file"),
                target: FileTarget::WireGuard(uuid.to_owned(), draft.revision),
                current: Default::default(),
                enabled: !locked,
            }),
            uuid: uuid.to_owned(),
            title: cat.text(title),
            fields,
            controls,
            message,
            receipt: creation.and_then(|c| c.receipt.clone()),
        }
    }

    fn proxy_view(&self, cat: Catalog, wait: &str) -> ProxyView {
        let busy = self.proxy.is_busy().then(|| wait.to_owned());
        let mut fields = vec![];
        if let Some(m) = self.proxy.model() {
            let mode = proxy::ProxyMode::ALL
                .iter()
                .position(|v| v == &m.draft.mode)
                .unwrap_or(0);
            let choices = ["Use environment", "Direct connection", "Manual proxies"]
                .map(|v| cat.text(v))
                .to_vec();
            fields.push(Field {
                label: cat.text("Proxy mode"),
                target: InputTarget::ProxyMode,
                value: InputValue::Choice(mode),
                choices,
                read_only: busy.clone(),
            });
            let ro = busy.clone().or_else(|| {
                (!m.draft.fields_enabled())
                    .then(|| cat.text("Choose manual mode to edit endpoints."))
            });
            let mut fl = FieldList::new(cat, &ro);
            for (k, label) in [
                (proxy::ProxyField::Http, "HTTP proxy"),
                (proxy::ProxyField::Https, "HTTPS proxy"),
                (proxy::ProxyField::Bypass, "Bypass hosts"),
            ] {
                fl.text(label, InputTarget::Proxy(k), m.draft.value(k));
            }
            fields.extend(fl.out);
        }
        // Network reads the preferences as it opens. Until that has worked once, reading them
        // again is that same first reading.
        let reload = if self.proxy.model().is_some() {
            Action::ProxyReload
        } else {
            Action::ProxyLoad
        };
        let discard_reason = busy
            .clone()
            .or_else(|| (!self.proxy_dirty()).then(|| cat.text("No unsaved changes.")));
        let save_reason = (!self.proxy.can_save())
            .then(|| cat.text("Check or change the proxy fields before saving."));
        ProxyView {
            fields,
            controls: vec![
                btn(cat, "Reload proxy preferences", reload, busy),
                btn(cat, "Save proxy preferences", Action::ProxySave, save_reason),
                btn(cat, "Discard proxy draft", Action::ProxyDiscard, discard_reason),
            ],
            notices: [
                "Supported SeedDesk apps use these proxy settings. Reopen an app to apply changes to existing connections. Browsers and system services have their own proxy settings.",
                proxy::LOOPBACK_NOTICE,
                proxy::ENDPOINT_NOTICE,
                proxy::EMPTY_ENDPOINT_NOTICE,
            ]
            .map(|s| cat.text(s))
            .to_vec(),
            message: self.proxy_error.map(|e| cat.text(&e.to_string())),
        }
    }
}
