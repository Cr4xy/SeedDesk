//! In-session archive metadata; owns no presentation, policy, auth, launch recipes, or dispatch,
//! relying on caller-supplied scopes, bindings, and routes. Serialized shape grants no authority:
//! restored records stay inert until explicitly revalidated by the accepting generation.

use std::{collections::BTreeSet, fmt, io, rc::Rc};

use anyhow::{ensure, Result};
use seeddesk_core::{launch_image::ImageRevision, process_facts::ProcessReference};
use serde::{Deserialize, Deserializer, Serialize};

use super::{Action, Actions, MAX_ID_BYTES};
use crate::notifications::NotificationKey;

pub const MAX_RECORDS: usize = 32;
pub const MAX_TOTAL_TARGET_BYTES: usize = 256 * 1024;
const MAX_APPLICATION_ID_BYTES: usize = 256;

/// Stable application identity, supplied exclusively by parent admission.
/// This is deliberately distinct from a persistent notification policy key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum RetainedScope {
    Registered(String),
    Installed(String),
}

impl RetainedScope {
    pub fn application_id(&self) -> &str {
        match self {
            Self::Registered(id) | Self::Installed(id) => id,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_application_id(self.application_id()),
            "invalid retained application scope"
        );
        Ok(())
    }
}

/// A generation-approved recipe identity, never a recipe or an activation right
/// inferred from a client claim. Only the parent knows how to compute/check it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActivationBinding {
    Registered {
        application_id: String,
        recipe_fingerprint: String,
        image_revision: ImageRevision,
    },
    Installed {
        desktop_id: String,
        recipe_fingerprint: String,
        image_revision: ImageRevision,
    },
}

impl ActivationBinding {
    /// A later launch must require these exact bytes in addition to the
    /// generation's current installation and recipe checks. This descriptive
    /// revision grants neither a launch nor a current input token.
    pub fn image_revision(&self) -> &ImageRevision {
        match self {
            Self::Registered { image_revision, .. } | Self::Installed { image_revision, .. } => {
                image_revision
            }
        }
    }

    pub fn recipe_fingerprint(&self) -> &str {
        match self {
            Self::Registered {
                recipe_fingerprint, ..
            }
            | Self::Installed {
                recipe_fingerprint, ..
            } => recipe_fingerprint,
        }
    }

    pub fn matches_scope(&self, scope: &RetainedScope) -> bool {
        match (self, scope) {
            (Self::Registered { application_id, .. }, RetainedScope::Registered(id)) => {
                application_id == id
            }
            (Self::Installed { desktop_id, .. }, RetainedScope::Installed(id)) => desktop_id == id,
            _ => false,
        }
    }

    pub fn validate(&self) -> Result<()> {
        let id = match self {
            Self::Registered { application_id, .. } => application_id,
            Self::Installed { desktop_id, .. } => desktop_id,
        };
        ensure!(
            valid_application_id(id),
            "invalid retained activation identity"
        );
        let fingerprint = self.recipe_fingerprint();
        ensure!(
            fingerprint.len() == 64
                && fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "invalid retained recipe fingerprint"
        );
        Ok(())
    }
}

/// Facts authenticated by the parent's service admission. Reused unique names
/// and PIDs alone are insufficient to identify a route or a disconnect event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveRoute {
    pub bus_instance: String,
    pub service_instance: String,
    pub sender: String,
    pub caller: ProcessReference,
    pub helper_instance: String,
    pub helper: ProcessReference,
}

impl LiveRoute {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_incarnation(&self.bus_instance)
                && valid_incarnation(&self.service_instance)
                && valid_incarnation(&self.helper_instance),
            "invalid retained route incarnation"
        );
        ensure!(valid_sender(&self.sender), "invalid retained route sender");
        ensure!(
            self.caller.pid != 0
                && self.caller.start_ticks != 0
                && self.helper.pid != 0
                && self.helper.start_ticks != 0,
            "invalid retained route process birth"
        );
        Ok(())
    }
}

/// These answers come from current generation policy and authentication, never
/// from deserialization. A false binding answer disables all dispatch for a
/// record with that binding, including its historical live route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Approval {
    pub source_allowed: bool,
    pub binding_current: bool,
    pub route_current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actionability {
    Inactive,
    Live,
    Activatable,
    LiveAndActivatable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedRecord {
    scope: RetainedScope,
    id: String,
    key: NotificationKey,
    actions: Actions,
    binding: Option<ActivationBinding>,
    route: Option<LiveRoute>,
    revision: u64,
    withdrawn: bool,
    #[serde(skip)]
    approval: Approval,
}

impl RetainedRecord {
    pub fn scope(&self) -> &RetainedScope {
        &self.scope
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn key(&self) -> &NotificationKey {
        &self.key
    }
    pub fn actions(&self) -> &Actions {
        &self.actions
    }
    pub fn binding(&self) -> Option<&ActivationBinding> {
        self.binding.as_ref()
    }
    pub fn route(&self) -> Option<&LiveRoute> {
        self.route.as_ref()
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn withdrawn(&self) -> bool {
        self.withdrawn
    }

    pub fn actionability(&self) -> Actionability {
        if self.withdrawn
            || !self.approval.source_allowed
            || (self.binding.is_some() && !self.approval.binding_current)
        {
            return Actionability::Inactive;
        }
        match (
            self.binding.is_some() && self.approval.binding_current,
            self.route.is_some() && self.approval.route_current,
        ) {
            (true, true) => Actionability::LiveAndActivatable,
            (true, false) => Actionability::Activatable,
            (false, true) => Actionability::Live,
            (false, false) => Actionability::Inactive,
        }
    }

    fn validate(&self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.id.len() <= MAX_ID_BYTES && !self.id.contains('\0'),
            "invalid retained notification ID"
        );
        ensure!(
            valid_key(&self.key) && self.revision != 0,
            "invalid retained notification key or revision"
        );
        self.actions.validate()?;
        if let Some(binding) = &self.binding {
            binding.validate()?;
            ensure!(
                binding.matches_scope(&self.scope),
                "retained binding belongs to another application"
            );
        }
        if let Some(route) = &self.route {
            route.validate()?;
        }
        ensure!(
            !self.withdrawn || self.route.is_none(),
            "withdrawn notification has a live route"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Default,
    Button(usize),
}

/// Borrowed current metadata for one current user click. `None` action means
/// plain application activation. The dispatcher mints a focus token only now.
#[derive(Clone, Copy, Debug)]
pub struct Invocation<'a> {
    pub action: Option<&'a Action>,
    pub binding: Option<&'a ActivationBinding>,
    pub route: Option<&'a LiveRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upsert {
    pub key: NotificationKey,
    pub revision: u64,
    pub replaced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpsertError {
    InvalidMetadata,
    Capacity,
    TargetBudget,
    ArchiveKey,
    SerialExhausted,
    RevisionExhausted,
}

impl fmt::Display for UpsertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidMetadata => "invalid retained notification metadata",
            Self::Capacity => "retained notification metadata is full",
            Self::TargetBudget => "retained notification action targets exceed their shared limit",
            Self::ArchiveKey => "retained notification archive key is replaced or reused",
            Self::SerialExhausted => "retained notification identifiers are exhausted",
            Self::RevisionExhausted => "retained notification revisions are exhausted",
        })
    }
}

impl std::error::Error for UpsertError {}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedData {
    last_serial: u32,
    last_revision: u64,
    records: Vec<RetainedRecord>,
}

/// Cheap clones share action targets just as the existing archive shares its
/// text/icons. Idle pruning and disconnect/revalidation misses never copy it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct RetainedNotifications(Rc<RetainedData>);

impl<'de> Deserialize<'de> for RetainedNotifications {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let retained = Self(Rc::new(RetainedData::deserialize(deserializer)?));
        retained.validate().map_err(serde::de::Error::custom)?;
        Ok(retained)
    }
}

impl RetainedNotifications {
    pub fn records(&self) -> &[RetainedRecord] {
        &self.0.records
    }
    pub fn is_empty(&self) -> bool {
        self.0.records.is_empty()
    }
    pub fn len(&self) -> usize {
        self.0.records.len()
    }

    pub fn lookup(&self, key: &NotificationKey) -> Option<&RetainedRecord> {
        self.records().iter().find(|record| &record.key == key)
    }

    pub fn lookup_id(&self, scope: &RetainedScope, id: &str) -> Option<&RetainedRecord> {
        self.records()
            .iter()
            .find(|record| &record.scope == scope && record.id == id)
    }

    /// Propose a key for the parent's presentation archive. A successful new
    /// upsert consumes it; failures and this read alone consume nothing. The
    /// shared serial never wraps or reuses an ID, even after every record left.
    pub fn next_key(&self, instance: &str) -> std::result::Result<NotificationKey, UpsertError> {
        let id = self
            .0
            .last_serial
            .checked_add(1)
            .ok_or(UpsertError::SerialExhausted)?;
        let key = NotificationKey {
            instance: instance.into(),
            id,
        };
        if !valid_key(&key) {
            return Err(UpsertError::InvalidMetadata);
        }
        Ok(key)
    }

    /// Admission authenticates `scope`, `binding` and `route` before this call.
    /// Replacements preserve the archive key but always get a fresh revision.
    /// Capacity is answered explicitly; only the parent/archive chooses eviction.
    pub fn upsert(
        &mut self,
        scope: RetainedScope,
        id: String,
        key: NotificationKey,
        actions: Actions,
        binding: Option<ActivationBinding>,
        route: Option<LiveRoute>,
    ) -> std::result::Result<Upsert, UpsertError> {
        let previous = self
            .records()
            .iter()
            .position(|record| record.scope == scope && record.id == id);
        if previous.is_none() && self.len() >= MAX_RECORDS {
            return Err(UpsertError::Capacity);
        }
        if let Some(index) = previous {
            if self.records()[index].key != key {
                return Err(UpsertError::ArchiveKey);
            }
        } else if key.id <= self.0.last_serial || self.lookup(&key).is_some() {
            return Err(UpsertError::ArchiveKey);
        }
        let revision = self
            .0
            .last_revision
            .checked_add(1)
            .ok_or(UpsertError::RevisionExhausted)?;
        let record = RetainedRecord {
            scope,
            id,
            key,
            actions,
            approval: Approval {
                source_allowed: true,
                binding_current: binding.is_some(),
                route_current: route.is_some(),
            },
            binding,
            route,
            revision,
            withdrawn: false,
        };
        record
            .validate()
            .map_err(|_| UpsertError::InvalidMetadata)?;
        let mut targets = TargetBudget::default();
        for (index, retained) in self.records().iter().enumerate() {
            if Some(index) != previous {
                targets
                    .count(&retained.actions)
                    .map_err(|_| UpsertError::TargetBudget)?;
            }
        }
        targets
            .count(&record.actions)
            .map_err(|_| UpsertError::TargetBudget)?;
        let result = Upsert {
            key: record.key.clone(),
            revision,
            replaced: previous.is_some(),
        };
        let data = Rc::make_mut(&mut self.0);
        data.last_serial = data.last_serial.max(record.key.id);
        data.last_revision = revision;
        match previous {
            Some(index) => data.records[index] = record,
            None => data.records.push(record),
        }
        Ok(result)
    }

    /// Explicit application withdrawal ends all actionability. Retain the
    /// metadata while its display history remains; re-add gets a new revision.
    pub fn withdraw(&mut self, scope: &RetainedScope, id: &str) -> Option<NotificationKey> {
        let index = self
            .records()
            .iter()
            .position(|record| &record.scope == scope && record.id == id && !record.withdrawn)?;
        let record = &mut Rc::make_mut(&mut self.0).records[index];
        record.withdrawn = true;
        record.route = None;
        record.approval = Approval::default();
        Some(record.key.clone())
    }

    /// Apply a sender-death fact fenced by its bus, unique name and process
    /// birth. A later sender reusing either name or PID is untouched.
    /// Production sender death is fenced by the adapter's exact live Route.
    #[cfg(test)]
    pub fn sender_disconnected(
        &mut self,
        bus_instance: &str,
        sender: &str,
        caller: ProcessReference,
    ) -> usize {
        self.clear_routes(|route| {
            route.bus_instance == bus_instance && route.sender == sender && route.caller == caller
        })
    }

    pub fn helper_disconnected(
        &mut self,
        helper_instance: &str,
        helper: ProcessReference,
    ) -> usize {
        self.clear_routes(|route| {
            route.helper_instance == helper_instance && route.helper == helper
        })
    }

    pub fn service_disconnected(&mut self, bus_instance: &str, service_instance: &str) -> usize {
        self.clear_routes(|route| {
            route.bus_instance == bus_instance && route.service_instance == service_instance
        })
    }

    fn clear_routes(&mut self, mut matches: impl FnMut(&LiveRoute) -> bool) -> usize {
        let mut clear = [false; MAX_RECORDS];
        for (index, record) in self.records().iter().enumerate() {
            clear[index] = record.route.as_ref().is_some_and(&mut matches);
        }
        let count = clear.iter().filter(|matched| **matched).count();
        if count != 0 {
            for (index, record) in Rc::make_mut(&mut self.0).records.iter_mut().enumerate() {
                if clear[index] {
                    record.route = None;
                    record.approval.route_current = false;
                }
            }
        }
        count
    }

    /// The parent supplies current archive membership and source policy. This
    /// model has no independent history eviction or permission database.
    pub fn prune(&mut self, mut retain: impl FnMut(&RetainedRecord) -> bool) -> usize {
        let mut keep = [false; MAX_RECORDS];
        for (index, record) in self.records().iter().enumerate() {
            keep[index] = retain(record);
        }
        let removed = self.len() - keep[..self.len()].iter().filter(|keep| **keep).count();
        if removed != 0 {
            let mut index = 0;
            Rc::make_mut(&mut self.0).records.retain(|_| {
                let retained = keep[index];
                index += 1;
                retained
            });
        }
        removed
    }

    /// Only an accepted generation calls this with its current admission/install
    /// facts. A rejected candidate changes nothing in the old model. Approval
    /// never rewrites historical binding fingerprints or clears display data.
    pub fn revalidate(&mut self, mut approve: impl FnMut(&RetainedRecord) -> Approval) -> usize {
        let mut approvals = [Approval::default(); MAX_RECORDS];
        let mut changed = 0;
        for (index, record) in self.records().iter().enumerate() {
            let mut approval = approve(record);
            approval.binding_current &= record.binding.is_some();
            approval.route_current &= record.route.is_some();
            if record.withdrawn {
                approval = Approval::default();
            }
            approvals[index] = approval;
            changed += usize::from(approval != record.approval);
        }
        if changed != 0 {
            for (index, record) in Rc::make_mut(&mut self.0).records.iter_mut().enumerate() {
                record.approval = approvals[index];
            }
        }
        changed
    }

    pub fn invoke(
        &self,
        key: &NotificationKey,
        revision: u64,
        selection: Selection,
    ) -> Option<Invocation<'_>> {
        let record = self.lookup(key)?;
        if record.revision != revision || record.actionability() == Actionability::Inactive {
            return None;
        }
        let action = match selection {
            Selection::Default => record.actions.default_action(),
            Selection::Button(index) => Some(record.actions.buttons().get(index)?.action()),
        };
        Some(Invocation {
            action,
            binding: record
                .binding
                .as_ref()
                .filter(|_| record.approval.binding_current),
            route: record
                .route
                .as_ref()
                .filter(|_| record.approval.route_current),
        })
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.len() <= MAX_RECORDS,
            "too many retained notification records"
        );
        let mut keys = BTreeSet::new();
        let mut serials = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut revisions = BTreeSet::new();
        let mut targets = TargetBudget::default();
        for record in self.records() {
            record.validate()?;
            ensure!(
                record.key.id <= self.0.last_serial && record.revision <= self.0.last_revision,
                "retained notification counters precede their records"
            );
            ensure!(
                keys.insert(&record.key)
                    && serials.insert(record.key.id)
                    && ids.insert((&record.scope, &record.id))
                    && revisions.insert(record.revision),
                "duplicate retained notification identity"
            );
            targets.count(&record.actions)?;
        }
        Ok(())
    }
}

fn valid_application_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_APPLICATION_ID_BYTES && !id.chars().any(char::is_control)
}

fn valid_key(key: &NotificationKey) -> bool {
    key.id != 0
        && key.instance.len() == 32
        && key.instance.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_incarnation(instance: &str) -> bool {
    matches!(instance.len(), 32 | 36)
        && uuid::Uuid::parse_str(instance).is_ok_and(|id| !id.is_nil())
}

fn valid_sender(sender: &str) -> bool {
    let Some(name) = sender.strip_prefix(':') else {
        return false;
    };
    sender.len() <= 255
        && name.contains('.')
        && name.split('.').all(|component| {
            !component.is_empty()
                && component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
}

/// Count the shared codec's JSON representation without allocating a second
/// copy of any target. Per-target wire/shape bounds belong to Actions::validate.
#[derive(Default)]
struct TargetBudget {
    bytes: usize,
}

impl TargetBudget {
    fn count(&mut self, actions: &Actions) -> Result<()> {
        for action in actions
            .default_action()
            .into_iter()
            .chain(actions.buttons().iter().map(|button| button.action()))
        {
            if let Some(target) = action.target() {
                serde_json::to_writer(&mut *self, target)?;
            }
        }
        Ok(())
    }
}

impl io::Write for TargetBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_TOTAL_TARGET_BYTES.saturating_sub(self.bytes) {
            return Err(io::Error::other(
                "retained notification target budget exceeded",
            ));
        }
        self.bytes += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "lifetime_tests.rs"]
mod tests;
