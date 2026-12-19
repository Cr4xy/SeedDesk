//! Pure form policy. GUI code renders Field values, forwards Edit/Action and
//! sends returned commands to Host. It never parses IPs or merges settings.
use super::{
    configuration::{
        ActiveIdentity, Draft, Edit, Event, Failure, Family, Inventory, IpField, Method,
        ProfileIdentity, ReadOnly, RouteField, Snapshot,
    },
    profile_client::{Command, Operation},
};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldId {
    Name,
    Autoconnect,
    Ip(Family, IpField),
    Address(Family, usize),
    Route(Family, usize, RouteField),
}
#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Text(String),
    Toggle(bool),
    Collection {
        length: usize,
    },
    Method {
        selected: Method,
        choices: Vec<Method>,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub id: FieldId,
    pub value: FieldValue,
    pub read_only: Option<ReadOnly>,
}
impl Field {
    pub fn edit(&self, value: FieldValue) -> Result<Edit, Failure> {
        if self.read_only.is_some() {
            return Err(Failure::Validation(
                "This field uses settings this editor cannot safely change.".into(),
            ));
        }
        match (&self.id, value) {
            (FieldId::Name, FieldValue::Text(v)) => Ok(Edit::Name(v)),
            (FieldId::Autoconnect, FieldValue::Toggle(v)) => Ok(Edit::Autoconnect(v)),
            (FieldId::Ip(f, IpField::Method), FieldValue::Method { selected, .. }) => {
                Ok(Edit::Method(*f, selected))
            }
            (FieldId::Ip(f, k), FieldValue::Text(v)) => Ok(Edit::Text(*f, *k, v)),
            (FieldId::Ip(f, k), FieldValue::Toggle(v)) => Ok(Edit::Toggle(*f, *k, v)),
            (FieldId::Address(f, n), FieldValue::Text(v)) => Ok(Edit::Address(*f, *n, v)),
            (FieldId::Route(f, n, k), FieldValue::Text(v)) => Ok(Edit::Route(*f, *n, *k, v)),
            _ => Err(Failure::Validation(
                "This field received an incompatible value.".into(),
            )),
        }
    }
}
impl Draft {
    pub fn fields(&self) -> Vec<Field> {
        let mut fields = Vec::new();
        let mut push = |id, value, read_only| {
            fields.push(Field {
                id,
                value,
                read_only,
            })
        };
        push(FieldId::Name, FieldValue::Text(self.name.clone()), None);
        push(
            FieldId::Autoconnect,
            FieldValue::Toggle(self.autoconnect),
            None,
        );
        for f in [Family::V4, Family::V6] {
            let d = self.ip(f);
            push(
                FieldId::Ip(f, IpField::Method),
                FieldValue::Method {
                    selected: d.method.clone(),
                    choices: vec![Method::Auto, Method::Manual, Method::Disabled],
                },
                d.read_only(IpField::Method),
            );
            for (k, value) in [
                (IpField::Gateway, FieldValue::Text(d.gateway.clone())),
                (IpField::Dns, FieldValue::Text(d.dns.clone())),
                (
                    IpField::SearchDomains,
                    FieldValue::Text(d.search_domains.clone()),
                ),
                (
                    IpField::IgnoreAutoDns,
                    FieldValue::Toggle(d.ignore_auto_dns),
                ),
                (IpField::NeverDefault, FieldValue::Toggle(d.never_default)),
                (
                    IpField::RouteMetric,
                    FieldValue::Text(d.route_metric.clone()),
                ),
                (
                    IpField::Addresses,
                    FieldValue::Collection {
                        length: d.addresses.len(),
                    },
                ),
                (
                    IpField::Routes,
                    FieldValue::Collection {
                        length: d.routes.len(),
                    },
                ),
            ] {
                push(FieldId::Ip(f, k), value, d.read_only(k));
            }
            let addr_ro = d.read_only(IpField::Addresses);
            for (n, a) in d.addresses.iter().enumerate() {
                push(
                    FieldId::Address(f, n),
                    FieldValue::Text(a.cidr.clone()),
                    addr_ro,
                );
            }
            let route_ro = d.read_only(IpField::Routes);
            for (n, r) in d.routes.iter().enumerate() {
                for (k, v) in [
                    (RouteField::Destination, &r.destination),
                    (RouteField::NextHop, &r.next_hop),
                    (RouteField::Metric, &r.metric),
                ] {
                    push(
                        FieldId::Route(f, n, k),
                        FieldValue::Text(v.clone()),
                        route_ro,
                    );
                }
            }
        }
        fields
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    Idle,
    Pending(u64),
    Succeeded,
    Failed(Failure),
    Requested(ActiveIdentity),
    Connected(ActiveIdentity),
    Disconnected(ActiveIdentity),
}
#[derive(Clone, Debug, PartialEq)]
pub struct Editor {
    pub snapshot: Snapshot,
    pub draft: Draft,
    baseline: Draft,
    pub needs_reload: bool,
    pub conflict: bool,
}
impl Editor {
    pub fn is_dirty(&self) -> bool {
        self.draft != self.baseline
    }
    pub fn validate(&self) -> Result<(), Failure> {
        self.draft
            .patched(&self.snapshot)
            .map(|_| ())
            .map_err(Failure::Validation)
    }
    pub fn fields(&self) -> Vec<Field> {
        self.draft.fields()
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
struct Request {
    token: u64,
    submitted: Option<Draft>,
    active: Option<ActiveIdentity>,
    reconcile_save_version: Option<u64>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseState {
    Clean,
    Unsaved,
    OperationsPending,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseChoice {
    KeepDraft,
    DiscardDraft,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Creation {
    pub uuid: String,
    pub owner: String,
    pub progress: Progress,
    pub receipt: Option<ProfileIdentity>,
    pub retry_requires_refresh: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Controller {
    pub inventory: Option<Inventory>,
    pub inventory_error: Option<Failure>,
    pub selected: Option<ProfileIdentity>,
    pub editors: BTreeMap<ProfileIdentity, Editor>,
    pub creations: BTreeMap<String, Creation>,
    statuses: BTreeMap<(ProfileIdentity, Operation), Progress>,
    requests: BTreeMap<(ProfileIdentity, Operation), Request>,
    create_tokens: BTreeMap<String, u64>,
    uncertain_save_versions: BTreeMap<ProfileIdentity, u64>,
    interrupted_active: BTreeMap<(ProfileIdentity, Operation), ActiveIdentity>,
    next_token: u64,
}
impl Controller {
    fn token(&mut self) -> u64 {
        self.next_token = self
            .next_token
            .checked_add(1)
            .expect("profile request token exhausted");
        self.next_token
    }
    pub fn operation(&self, p: &ProfileIdentity, op: Operation) -> Progress {
        self.statuses
            .get(&(p.clone(), op))
            .cloned()
            .unwrap_or(Progress::Idle)
    }
    pub fn editor(&self) -> Option<&Editor> {
        self.editors.get(self.selected.as_ref()?)
    }
    pub fn edit(&mut self, action: Edit) -> Result<(), Failure> {
        let p = self.selected.as_ref().ok_or(Failure::InvalidProfile)?;
        self.editors
            .get_mut(p)
            .ok_or(Failure::InvalidProfile)?
            .draft
            .edit(action)
            .map_err(Failure::Validation)
    }
    pub fn set_field(&mut self, id: &FieldId, value: FieldValue) -> Result<(), Failure> {
        let field = self
            .editor()
            .ok_or(Failure::InvalidProfile)?
            .fields()
            .into_iter()
            .find(|f| &f.id == id)
            .ok_or(Failure::InvalidProfile)?;
        self.edit(field.edit(value)?)
    }
    fn begin(
        &mut self,
        p: &ProfileIdentity,
        op: Operation,
        submitted: Option<Draft>,
    ) -> (u64, &mut Request) {
        let token = self.token();
        let key = (p.clone(), op);
        self.statuses.insert(key.clone(), Progress::Pending(token));
        let request = self.requests.entry(key).insert_entry(Request {
            token,
            submitted,
            ..Default::default()
        });
        (token, request.into_mut())
    }
    pub fn select(&mut self, p: ProfileIdentity) -> Option<Command> {
        self.selected = Some(p.clone());
        if self.editors.contains_key(&p) {
            return None;
        }
        let token = self.begin(&p, Operation::Load, None).0;
        Some(Command::Load { token, profile: p })
    }
    pub fn reload(&mut self, p: &ProfileIdentity, discard: bool) -> Result<Command, Failure> {
        if self.editors.get(p).is_some_and(|e| e.is_dirty()) && !discard {
            return Err(Failure::Validation(
                "Save or discard this draft before reloading it.".into(),
            ));
        }
        if self.mutation_pending(p) {
            return Err(Failure::Validation(
                "Wait for the current profile change before reloading.".into(),
            ));
        }
        let reconcile_save_version = if discard
            && matches!(
                self.operation(p, Operation::Save),
                Progress::Failed(Failure::Uncertain)
            ) {
            self.uncertain_save_versions
                .get(p)
                .copied()
                .or_else(|| self.editors.get(p).map(|e| e.snapshot.version))
                .or_else(|| {
                    self.requests
                        .get(&(p.clone(), Operation::Load))
                        .and_then(|r| r.reconcile_save_version)
                })
        } else {
            None
        };
        if discard {
            self.editors.remove(p);
        }
        let (token, request) = self.begin(p, Operation::Load, None);
        request.reconcile_save_version = reconcile_save_version;
        Ok(Command::Load {
            token,
            profile: p.clone(),
        })
    }
    fn mutation_pending(&self, p: &ProfileIdentity) -> bool {
        [Operation::Save, Operation::Delete]
            .iter()
            .any(|op| matches!(self.operation(p, *op), Progress::Pending(_)))
    }
    fn editor_for_mutation(&self, p: &ProfileIdentity) -> Result<&Editor, Failure> {
        if self.uncertain_mutation(p) {
            return Err(Failure::Uncertain);
        }
        if self.mutation_pending(p) {
            return Err(Failure::Validation(
                "A profile change is already pending.".into(),
            ));
        }
        self.editors.get(p).ok_or(Failure::InvalidProfile)
    }
    pub fn save(&mut self, p: &ProfileIdentity) -> Result<Command, Failure> {
        let e = self.editor_for_mutation(p)?;
        if e.needs_reload || e.conflict {
            return Err(Failure::Changed);
        }
        e.validate()?;
        let snapshot = e.snapshot.clone();
        let draft = e.draft.clone();
        // Retain the write guard even if the editor is closed before the worker replies.
        self.uncertain_save_versions
            .insert(p.clone(), snapshot.version);
        let token = self.begin(p, Operation::Save, Some(draft.clone())).0;
        Ok(Command::Save {
            token,
            snapshot: Box::new(snapshot),
            draft: Box::new(draft),
        })
    }
    pub fn delete(&mut self, p: &ProfileIdentity, discard: bool) -> Result<Command, Failure> {
        let e = self.editor_for_mutation(p)?;
        if e.is_dirty() && !discard {
            return Err(Failure::Validation(
                "Save or discard this draft before deleting its profile.".into(),
            ));
        }
        if e.conflict || e.needs_reload {
            return Err(Failure::Changed);
        }
        let snapshot = e.snapshot.clone();
        if discard {
            let e = self.editors.get_mut(p).unwrap();
            e.draft = e.baseline.clone();
        }
        let token = self.begin(p, Operation::Delete, None).0;
        Ok(Command::Delete {
            token,
            snapshot: Box::new(snapshot),
        })
    }
    fn uncertain_mutation(&self, p: &ProfileIdentity) -> bool {
        self.statuses.iter().any(|((profile, operation), status)| {
            profile == p
                && *operation != Operation::Load
                && matches!(status, Progress::Failed(Failure::Uncertain))
        })
    }
    pub fn activate(
        &mut self,
        p: &ProfileIdentity,
        device: String,
        specific_object: String,
    ) -> Result<Command, Failure> {
        if self.uncertain_mutation(p) {
            return Err(Failure::Uncertain);
        }
        if self
            .editors
            .get(p)
            .is_some_and(|e| e.needs_reload || e.conflict)
        {
            return Err(Failure::Changed);
        }
        if self.mutation_pending(p)
            || matches!(
                self.operation(p, Operation::Activate),
                Progress::Pending(_)
                    | Progress::Requested(_)
                    | Progress::Failed(Failure::Uncertain)
            )
        {
            return Err(Failure::Validation(
                "A profile operation is already pending.".into(),
            ));
        }
        if self.editors.get(p).is_some_and(|e| e.is_dirty()) {
            return Err(Failure::Validation(
                "Save or discard the draft before reconnecting this profile.".into(),
            ));
        }
        let token = self.begin(p, Operation::Activate, None).0;
        Ok(Command::Activate {
            token,
            profile: p.clone(),
            device,
            specific_object,
        })
    }
    pub fn deactivate(&mut self, active: &ActiveIdentity) -> Result<Command, Failure> {
        let p = ProfileIdentity {
            owner: active.owner.clone(),
            path: active.profile_path.clone(),
            uuid: active.uuid.clone(),
        };
        if self.uncertain_mutation(&p) {
            return Err(Failure::Uncertain);
        }
        if matches!(
            self.operation(&p, Operation::Deactivate),
            Progress::Pending(_) | Progress::Requested(_)
        ) {
            return Err(Failure::Validation(
                "Stopping this connection is already pending.".into(),
            ));
        }
        let (token, request) = self.begin(&p, Operation::Deactivate, None);
        request.active = Some(active.clone());
        Ok(Command::Deactivate {
            token,
            active: active.clone(),
        })
    }
    /// The caller's builder must fully validate its profile; transport also validates wire shape/identity.
    pub fn create_validated(
        &mut self,
        owner: String,
        settings: seeddesk_app_services::dbus::Value,
    ) -> Result<Command, Failure> {
        let uuid =
            super::configuration::validate_settings(&settings).map_err(Failure::Validation)?;
        if self.creations.get(&uuid).is_some_and(|c| {
            c.receipt.is_some()
                || c.retry_requires_refresh
                || matches!(c.progress, Progress::Pending(_))
        }) {
            return Err(Failure::Validation(
                "Check the existing creation result before submitting this profile again.".into(),
            ));
        }
        let token = self.token();
        self.create_tokens.insert(uuid.clone(), token);
        self.creations.insert(
            uuid.clone(),
            Creation {
                uuid,
                owner: owner.clone(),
                progress: Progress::Pending(token),
                receipt: None,
                retry_requires_refresh: false,
            },
        );
        Ok(Command::Create {
            token,
            owner,
            settings,
        })
    }
    pub fn has_pending_operations(&self) -> bool {
        self.statuses
            .values()
            .any(|s| matches!(s, Progress::Pending(_) | Progress::Requested(_)))
            || self
                .creations
                .values()
                .any(|c| matches!(c.progress, Progress::Pending(_)))
    }
    pub fn close_state(&self) -> CloseState {
        if self.has_pending_operations() {
            CloseState::OperationsPending
        } else if self.editors.values().any(Editor::is_dirty) {
            CloseState::Unsaved
        } else {
            CloseState::Clean
        }
    }
    /// Loss settles local pending state, never asserts that a dispatched mutation rolled back.
    /// Receipts and latest tokens remain available for late replies and exact observed recovery.
    pub fn service_lost(&mut self) {
        self.inventory_error = Some(Failure::Unavailable);
        for (key, status) in &mut self.statuses {
            match status {
                Progress::Requested(active) => {
                    self.interrupted_active.insert(key.clone(), active.clone());
                    *status = Progress::Failed(Failure::Uncertain);
                }
                Progress::Pending(_) => {
                    if key.1 == Operation::Save {
                        if let Some(editor) = self.editors.get(&key.0) {
                            self.uncertain_save_versions
                                .entry(key.0.clone())
                                .or_insert(editor.snapshot.version);
                        }
                    }
                    *status = Progress::Failed(if key.1 == Operation::Load {
                        Failure::Unavailable
                    } else {
                        Failure::Uncertain
                    });
                }
                _ => {}
            }
        }
        for editor in self.editors.values_mut() {
            editor.needs_reload = true;
        }
        for creation in self.creations.values_mut() {
            if matches!(creation.progress, Progress::Pending(_)) {
                creation.progress = Progress::Failed(Failure::Uncertain);
                creation.retry_requires_refresh = true;
            }
        }
    }
    /// Close is local and immediate. It does not wait for or cancel a bus request.
    pub fn close_editor(&mut self, choice: CloseChoice) {
        if let Some(p) = self.selected.take() {
            if choice == CloseChoice::DiscardDraft {
                if let Some(e) = self.editors.get_mut(&p) {
                    e.draft = e.baseline.clone();
                }
            } // invalidate a load without touching the running worker
            self.requests.remove(&(p.clone(), Operation::Load));
            self.statuses.remove(&(p, Operation::Load));
        }
    }
    pub fn discard_before_close(&mut self) {
        for e in self.editors.values_mut() {
            e.draft = e.baseline.clone();
        }
        self.close_editor(CloseChoice::KeepDraft);
    }
    pub fn save_before_close(&mut self) -> Result<Vec<Command>, Failure> {
        let profiles = self
            .editors
            .iter()
            .filter(|(_, e)| e.is_dirty())
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>();
        for p in &profiles {
            if self.uncertain_mutation(p) {
                return Err(Failure::Uncertain);
            }
            let e = &self.editors[p];
            if e.conflict || e.needs_reload {
                return Err(Failure::Changed);
            }
            e.validate()?;
            if self.mutation_pending(p) {
                return Err(Failure::Validation(
                    "A profile change is already pending.".into(),
                ));
            }
        }
        profiles.iter().map(|p| self.save(p)).collect()
    }
    fn accept(&mut self, token: u64, op: Operation) -> Option<(ProfileIdentity, Request)> {
        let key = self
            .requests
            .iter()
            .find(|((_, kind), r)| *kind == op && r.token == token)
            .map(|(k, _)| k.clone())?;
        let request = self.requests.remove(&key)?;
        Some((key.0, request))
    }
    fn finish(&mut self, p: &ProfileIdentity, op: Operation, result: Result<(), Failure>) {
        self.statuses.insert(
            (p.clone(), op),
            match result {
                Ok(()) => Progress::Succeeded,
                Err(e) => Progress::Failed(e),
            },
        );
    }
    /// Token/identity fencing and active confirmation happen here, never in GUI code.
    pub fn absorb(&mut self, event: Event) {
        match event {
            Event::Inventory(result) => match result {
                Err(e) => {
                    self.service_lost();
                    self.inventory_error = Some(e);
                }
                Ok(i) => {
                    self.inventory_error = None;
                    for (p, e) in &mut self.editors {
                        e.conflict = i.owner != p.owner
                            || !i.profiles.iter().any(|entry| {
                                entry.identity().as_ref() == Some(p)
                                    && entry.version == Some(e.snapshot.version)
                            });
                    }
                    let mut settled = Vec::new();
                    for (key, active) in &self.interrupted_active {
                        let Some(status) = self.statuses.get_mut(key) else {
                            continue;
                        };
                        if !matches!(status, Progress::Failed(Failure::Uncertain)) {
                            settled.push(key.clone());
                            continue;
                        }
                        if let Some(outcome) = reconcile_active(&i, key.1, active) {
                            *status = outcome;
                            settled.push(key.clone());
                        }
                    }
                    for key in settled {
                        self.interrupted_active.remove(&key);
                    }
                    for ((_, op), status) in &mut self.statuses {
                        if let Progress::Requested(active) = status {
                            // Worker publishes the activation receipt before this later complete inventory.
                            if let Some(outcome) = reconcile_active(&i, *op, active) {
                                *status = outcome;
                            }
                        }
                    }
                    // Reconcile an uncertain creation only against the same owner/UUID. Never repeat it automatically.
                    for c in self.creations.values_mut() {
                        if c.retry_requires_refresh
                            && i.owner == c.owner
                            && i.profiles.iter().all(|p| p.unreadable.is_none())
                        {
                            let matches = i
                                .profiles
                                .iter()
                                .filter_map(|p| p.identity())
                                .filter(|p| p.uuid == c.uuid && p.owner == c.owner)
                                .collect::<Vec<_>>();
                            if matches.len() == 1 {
                                c.receipt = Some(matches[0].clone());
                                c.progress = Progress::Succeeded;
                                c.retry_requires_refresh = false;
                            }
                        }
                    }
                    self.inventory = Some(i);
                }
            },
            Event::Loaded { token, result } => {
                let Some((p, request)) = self.accept(token, Operation::Load) else {
                    return;
                };
                match result {
                    Ok(s)
                        if s.identity == p
                            && s.version != 0
                            && request
                                .reconcile_save_version
                                .is_none_or(|minimum| s.version >= minimum) =>
                    {
                        let draft = Draft::from_snapshot(&s);
                        if !self.editors.get(&p).is_some_and(Editor::is_dirty) {
                            self.editors.insert(
                                p.clone(),
                                Editor {
                                    snapshot: s,
                                    draft: draft.clone(),
                                    baseline: draft,
                                    needs_reload: false,
                                    conflict: false,
                                },
                            );
                        }
                        if request.reconcile_save_version.is_some()
                            && matches!(
                                self.operation(&p, Operation::Save),
                                Progress::Failed(Failure::Uncertain)
                            )
                        {
                            // This authorizes a new deliberate version-guarded edit; it does not attest the earlier save.
                            self.statuses
                                .insert((p.clone(), Operation::Save), Progress::Idle);
                            self.uncertain_save_versions.remove(&p);
                        }
                        self.finish(&p, Operation::Load, Ok(()));
                    }
                    Ok(s) if s.version == 0 => {
                        self.finish(&p, Operation::Load, Err(Failure::UnsupportedVersion))
                    }
                    Ok(_) => self.finish(&p, Operation::Load, Err(Failure::Changed)),
                    Err(e) => self.finish(&p, Operation::Load, Err(e)),
                }
            }
            Event::Saved { token, result } => {
                let Some((p, r)) = self.accept(token, Operation::Save) else {
                    return;
                };
                match result {
                    Ok(receipt) if receipt.identity == p => {
                        if let Some(e) = self.editors.get_mut(&p) {
                            let submitted = r.submitted.expect("save draft");
                            let unchanged = e.draft == submitted;
                            if let Some(s) = receipt.snapshot {
                                if s.identity != p {
                                    self.finish(&p, Operation::Save, Err(Failure::Changed));
                                    return;
                                }
                                let baseline = Draft::from_snapshot(&s);
                                if unchanged {
                                    e.draft = baseline.clone();
                                }
                                e.baseline = baseline;
                                e.snapshot = s;
                                e.needs_reload = false;
                            } else {
                                e.baseline = submitted;
                                e.needs_reload = true;
                            }
                            e.conflict = false;
                        }
                        self.uncertain_save_versions.remove(&p);
                        self.finish(&p, Operation::Save, Ok(()));
                    }
                    Ok(_) => self.finish(&p, Operation::Save, Err(Failure::Changed)),
                    Err(e) => {
                        self.mark_needs_reload(&p, &e, true);
                        self.finish(&p, Operation::Save, Err(e));
                    }
                }
            }
            Event::Deleted { token, result } => {
                let Some((p, _)) = self.accept(token, Operation::Delete) else {
                    return;
                };
                match result {
                    Ok(id) if id == p => {
                        self.editors.remove(&p);
                        if self.selected.as_ref() == Some(&p) {
                            self.selected = None
                        }
                        self.finish(&p, Operation::Delete, Ok(()));
                    }
                    Ok(_) => self.finish(&p, Operation::Delete, Err(Failure::Changed)),
                    Err(e) => {
                        self.mark_needs_reload(&p, &e, false);
                        self.finish(&p, Operation::Delete, Err(e));
                    }
                }
            }
            Event::Created { token, result } => {
                let Some(uuid) = self
                    .create_tokens
                    .iter()
                    .find(|(_, t)| **t == token)
                    .map(|(u, _)| u.clone())
                else {
                    return;
                };
                self.create_tokens.remove(&uuid);
                let c = self.creations.get_mut(&uuid).unwrap();
                match result {
                    Ok(p) if p.uuid == uuid && p.owner == c.owner => {
                        c.receipt = Some(p);
                        c.progress = Progress::Succeeded;
                    }
                    Ok(_) => {
                        c.progress = Progress::Failed(Failure::Uncertain);
                        c.retry_requires_refresh = true;
                    }
                    Err(e) => {
                        c.retry_requires_refresh = matches!(e, Failure::Uncertain);
                        c.progress = Progress::Failed(e);
                    }
                }
            }
            Event::ActivationRequested { token, result } => {
                self.requested(token, Operation::Activate, result)
            }
            Event::DeactivationRequested { token, result } => {
                self.requested(token, Operation::Deactivate, result)
            }
        }
    }
    fn mark_needs_reload(&mut self, p: &ProfileIdentity, e: &Failure, track_save_version: bool) {
        if matches!(e, Failure::Uncertain | Failure::Changed) {
            if let Some(editor) = self.editors.get_mut(p) {
                if track_save_version && *e == Failure::Uncertain {
                    self.uncertain_save_versions
                        .entry(p.clone())
                        .or_insert(editor.snapshot.version);
                }
                editor.needs_reload = true;
            }
        }
    }
    fn requested(&mut self, token: u64, op: Operation, result: Result<ActiveIdentity, Failure>) {
        let Some((p, r)) = self.accept(token, op) else {
            return;
        };
        let status = match result {
            Ok(a)
                if a.owner == p.owner
                    && a.profile_path == p.path
                    && a.uuid == p.uuid
                    && r.active.as_ref().is_none_or(|expected| expected == &a) =>
            {
                Progress::Requested(a)
            }
            Ok(_) => Progress::Failed(Failure::Changed),
            Err(e) => Progress::Failed(e),
        };
        self.statuses.insert((p, op), status);
    }
}

fn reconcile_active(
    inventory: &Inventory,
    op: Operation,
    active: &ActiveIdentity,
) -> Option<Progress> {
    if inventory.owner != active.owner {
        return Some(Progress::Failed(Failure::Changed));
    }
    let observed = inventory.active.iter().find(|a| a.identity == *active);
    match op {
        Operation::Activate => match observed {
            Some(a) if a.state == 2 => Some(Progress::Connected(active.clone())),
            Some(a) if a.state == 4 => Some(Progress::Failed(Failure::Refused)),
            None => Some(Progress::Failed(Failure::Refused)),
            _ => None,
        },
        Operation::Deactivate if observed.is_none() => Some(Progress::Disconnected(active.clone())),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewKind {
    Ethernet,
    Wifi,
}
#[derive(Clone, Debug, PartialEq)]
pub struct BasicForm {
    pub kind: NewKind,
    pub name: String,
    pub uuid: String,
    pub interface: String,
    pub ssid: String,
    pub hidden: bool,
    pub security: super::model::Security,
    pub secret: super::enterprise::Secret,
    pub error: Option<Failure>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum BasicEdit {
    Name(String),
    Interface(String),
    Ssid(String),
    Hidden(bool),
    Security(super::model::Security),
    Secret(super::enterprise::Secret),
}
impl BasicForm {
    pub fn new(kind: NewKind, uuid: String) -> Self {
        Self {
            kind,
            uuid,
            name: String::new(),
            interface: String::new(),
            ssid: String::new(),
            hidden: false,
            security: super::model::Security::Wpa2,
            secret: Default::default(),
            error: None,
        }
    }
    pub fn edit(&mut self, edit: BasicEdit) {
        match edit {
            BasicEdit::Name(s) => self.name = s,
            BasicEdit::Interface(s) => self.interface = s,
            BasicEdit::Ssid(s) => self.ssid = s,
            BasicEdit::Hidden(b) => self.hidden = b,
            BasicEdit::Security(s) => self.security = s,
            BasicEdit::Secret(s) => self.secret = s,
        }
        self.error = None;
    }
    pub fn settings(&self) -> Result<seeddesk_app_services::dbus::Value, Failure> {
        match self.kind {
            NewKind::Ethernet => {
                super::configuration::ethernet(&self.name, &self.uuid, &self.interface)
            }
            NewKind::Wifi => super::configuration::personal_wifi(
                &self.name,
                &self.uuid,
                self.ssid.as_bytes(),
                self.hidden,
                self.security,
                &self.secret,
            ),
        }
        .map_err(Failure::Validation)
    }
}
