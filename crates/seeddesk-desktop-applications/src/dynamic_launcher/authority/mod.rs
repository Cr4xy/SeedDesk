//! Transient DynamicLauncher consent policy, with no IO or caller discovery.
//!
//! Every constructor checks **shape only**. The integration must obtain fresh
//! `AuthenticatedCaller` facts from the broker, and validated immutable icon
//! receipts from its blob owner. A caller-supplied application ID, name, icon,
//! PID or receipt is never an attestation. In particular, constructing a value
//! here does not make it authenticated. Persistent ownership, mutable source
//! revision and exact runtime ownership are deliberately separate.
//!
//! Time is injected as absolute monotonic milliseconds in one `clock_epoch`.
//! Opaque entropy is also injected; production supplies unpredictable UUIDs or
//! equivalent randomness. The returned install token includes a persisted
//! serial, so accidental entropy reuse cannot revive a spent token. UI replies
//! carry the complete `PromptId` for the same reason. Do not log these values,
//! presentations, targets or receipts; `Failure` and `Usage` are content-free.
//!
//! Call `consume_install` before parsing the final argv/target and doing any
//! filesystem work. PrepareInstall has no Exec: consent freezes the attested
//! source/recipe grammar, not a nonexistent command. Consumption returns no
//! permission to skip the entry parser or current install-time source checks.
//! This state owns no committed launcher; owner loss never removes one.

use seeddesk_core::desktop_protocol::DesktopApplicationInstance;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_TOKEN_LIFETIME_MS: u64 = 300_000;
pub const MAX_ICON_INPUT_BYTES: u64 = 4 * 1024 * 1024;
const SNAPSHOT_VERSION: u32 = 1;
const MAX_TEXT_BYTES: usize = 256;
/// UTF-8 bytes accepted at consent and in durable launcher presentation.
pub const MAX_NAME_BYTES: usize = MAX_TEXT_BYTES;
const MAX_TARGET_BYTES: usize = 8192;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerKey {
    pub principal_key: String,
    pub namespace: String,
}

impl OwnerKey {
    /// Shape validation, never principal authentication.
    pub fn new(principal_key: String, namespace: String) -> Result<Self, Failure> {
        let value = Self {
            principal_key,
            namespace,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), Failure> {
        if valid_key(&self.principal_key) && valid_key(&self.namespace) {
            Ok(())
        } else {
            Err(Failure::InvalidOwner)
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBinding {
    pub installation_key: String,
    pub source_revision: String,
    pub recipe_digest: String,
}

impl SourceBinding {
    /// Shape validation, never an installation, revision or recipe attestation.
    pub fn new(
        installation_key: String,
        source_revision: String,
        recipe_digest: String,
    ) -> Result<Self, Failure> {
        let value = Self {
            installation_key,
            source_revision,
            recipe_digest,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), Failure> {
        if valid_key(&self.installation_key)
            && valid_key(&self.source_revision)
            && valid_digest(&self.recipe_digest)
        {
            Ok(())
        } else {
            Err(Failure::InvalidSource)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessBirth {
    pub pid: u32,
    pub start_ticks: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeOwner {
    pub owner: OwnerKey,
    /// Broker-attested bus incarnation, not a bus address or caller's app ID.
    pub bus_epoch: String,
    pub unique_sender: String,
    pub application_instance: Option<DesktopApplicationInstance>,
    pub process_birth: Option<ProcessBirth>,
}

impl RuntimeOwner {
    /// Shape validation only. Supply immutable instance/process facts when known.
    pub fn new(
        owner: OwnerKey,
        bus_epoch: String,
        unique_sender: String,
        application_instance: Option<DesktopApplicationInstance>,
        process_birth: Option<ProcessBirth>,
    ) -> Result<Self, Failure> {
        let value = Self {
            owner,
            bus_epoch,
            unique_sender,
            application_instance,
            process_birth,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), Failure> {
        self.owner.validate()?;
        let valid_instance = match self.application_instance {
            Some(DesktopApplicationInstance::Launch { serial }) => serial != 0,
            Some(DesktopApplicationInstance::Process { pid, start_ticks }) => {
                pid != 0 && start_ticks != 0
            }
            None => true,
        };
        let consistent_birth = match (self.application_instance, self.process_birth) {
            (Some(DesktopApplicationInstance::Process { pid, start_ticks }), Some(birth)) => {
                birth.pid == pid && birth.start_ticks == start_ticks
            }
            _ => true,
        };
        if valid_key(&self.bus_epoch)
            && valid_unique_sender(&self.unique_sender)
            && valid_instance
            && consistent_birth
            && self
                .process_birth
                .is_none_or(|birth| birth.pid != 0 && birth.start_ticks != 0)
        {
            Ok(())
        } else {
            Err(Failure::InvalidRuntime)
        }
    }
}

/// Injection boundary: integration supplies fresh broker-attested facts on each
/// operation. This type performs no lookup and accepts no unverified app ID.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthenticatedCaller {
    pub runtime: RuntimeOwner,
    pub source: SourceBinding,
}

impl AuthenticatedCaller {
    pub fn new(runtime: RuntimeOwner, source: SourceBinding) -> Result<Self, Failure> {
        let value = Self { runtime, source };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), Failure> {
        self.runtime.validate()?;
        self.source.validate()
    }
}

/// Immutable blob metadata, distinct from the store's persistent write ID.
/// No PNG data is serialized in generation policy. The blob owner validates PNG
/// shape, square dimensions and digest; this constructor validates metadata only.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IconRef {
    pub id: String,
    pub content_digest: String,
    pub encoded_bytes: u64,
    pub pixel_size: u32,
    pub media_type: String,
}

impl IconRef {
    pub fn new(
        id: String,
        content_digest: String,
        encoded_bytes: u64,
        pixel_size: u32,
        media_type: String,
    ) -> Result<Self, Failure> {
        let value = Self {
            id,
            content_digest,
            encoded_bytes,
            pixel_size,
            media_type,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), Failure> {
        if valid_key(&self.id)
            && valid_digest(&self.content_digest)
            && (1..=MAX_ICON_INPUT_BYTES).contains(&self.encoded_bytes)
            && (1..=512).contains(&self.pixel_size)
            && self.media_type == "image/png"
        {
            Ok(())
        } else {
            Err(Failure::InvalidIconReference)
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presentation {
    pub name: String,
    pub icon: IconRef,
}

impl Presentation {
    fn validate(&self) -> Result<(), Failure> {
        self.icon.validate()?;
        if !self.name.trim().is_empty()
            && self.name.len() <= MAX_NAME_BYTES
            && !self.name.chars().any(char::is_control)
        {
            Ok(())
        } else {
            Err(Failure::InvalidPresentation)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LauncherType {
    Application,
    WebApplication,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareRequest {
    pub presentation: Presentation,
    pub launcher_type: LauncherType,
    pub target: Option<String>,
    pub editable_name: bool,
    /// v1 always normalizes this to false; selected icon must equal the receipt.
    pub editable_icon: bool,
}

impl PrepareRequest {
    fn validate(&self) -> Result<(), Failure> {
        self.presentation.validate()?;
        match (&self.launcher_type, &self.target) {
            (LauncherType::Application, None) => Ok(()),
            (LauncherType::WebApplication, Some(target)) if valid_http_target(target) => Ok(()),
            _ => Err(Failure::InvalidTarget),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OpaqueTicket(String);

impl OpaqueTicket {
    pub fn new(value: String) -> Result<Self, Failure> {
        if valid_opaque(&value) {
            Ok(Self(value))
        } else {
            Err(Failure::InvalidTicket)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Injected unpredictable entropy; not the token sent back by approval.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OpaqueToken(String);

impl OpaqueToken {
    pub fn new(value: String) -> Result<Self, Failure> {
        if valid_opaque(&value) {
            Ok(Self(value))
        } else {
            Err(Failure::InvalidToken)
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InstallToken(String);

impl InstallToken {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn parts(&self) -> Result<(u64, &str), Failure> {
        token_parts(&self.0)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptId {
    serial: u64,
    ticket: OpaqueTicket,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingPrompt {
    pub id: PromptId,
    pub caller: AuthenticatedCaller,
    pub request: PrepareRequest,
    pub created_at_ms: u64,
    pub deadline_ms: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallGrant {
    pub prompt_id: PromptId,
    pub token: InstallToken,
    pub caller: AuthenticatedCaller,
    pub presentation: Presentation,
    pub launcher_type: LauncherType,
    pub target: Option<String>,
    pub issued_at_ms: u64,
    pub deadline_ms: u64,
}

/// One consumed local approval. Recheck current source, parsed argv and target
/// before IO; a failed install never puts its token back into this authority.
pub struct AuthorizedInstall {
    pub caller: AuthenticatedCaller,
    pub presentation: Presentation,
    pub launcher_type: LauncherType,
    pub target: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub owner_prompts: usize,
    pub owner_tokens: usize,
    pub owner_icon_bytes: u64,
    pub generation_prompts: usize,
    pub generation_tokens: usize,
    pub generation_icon_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            owner_prompts: 2,
            owner_tokens: 4,
            owner_icon_bytes: 8 * 1024 * 1024,
            generation_prompts: 4,
            generation_tokens: 16,
            generation_icon_bytes: 32 * 1024 * 1024,
        }
    }
}

impl Limits {
    fn validate(self) -> Result<(), Failure> {
        if self.owner_prompts > 0
            && self.owner_prompts <= self.generation_prompts
            && self.generation_prompts <= 64
            && self.owner_tokens > 0
            && self.owner_tokens <= self.generation_tokens
            && self.generation_tokens <= 256
            && self.owner_icon_bytes > 0
            && self.owner_icon_bytes <= self.generation_icon_bytes
            && self.generation_icon_bytes <= 128 * 1024 * 1024
        {
            Ok(())
        } else {
            Err(Failure::InvalidLimits)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub prompts: usize,
    pub tokens: usize,
    /// Conservative sum of references, even when immutable blobs are shared.
    pub icon_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capacity {
    OwnerPrompts,
    OwnerTokens,
    OwnerIconBytes,
    GenerationPrompts,
    GenerationTokens,
    GenerationIconBytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    InvalidOwner,
    InvalidSource,
    InvalidRuntime,
    InvalidIconReference,
    InvalidPresentation,
    InvalidTarget,
    InvalidTicket,
    InvalidToken,
    InvalidLifetime,
    InvalidLimits,
    ClockMovedBackwards,
    DeadlineOverflow,
    SequenceExhausted,
    UnknownPrompt,
    UnknownToken,
    WrongOwner,
    SourceChanged,
    RevalidationRequired,
    NotEditable,
    DuplicateTicket,
    DuplicateToken,
    #[cfg(test)]
    AccessDenied,
    IncompatibleSnapshot,
    InvalidSnapshot,
    AtCapacity(Capacity),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Failure {}

/// Export only as transient compatible-generation state, never as durable
/// launcher authority. Deserialize into this envelope, then call `restore`.
/// Bound the enclosing JSON input before deserialization as with generation state.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoritySnapshot {
    version: u32,
    clock_epoch: String,
    next_serial: u64,
    last_now_ms: u64,
    prompts: Vec<PendingPrompt>,
    tokens: Vec<InstallGrant>,
}

impl AuthoritySnapshot {
    /// Revoke only the exact known question when its original broker request
    /// closes before the runtime exists. It cannot create or extend authority.
    pub fn revoke_prompt(&mut self, id: &PromptId) {
        self.prompts.retain(|prompt| &prompt.id != id);
        self.tokens.retain(|grant| &grant.prompt_id != id);
    }

    /// Revoke-only metadata cleanup when a broker closure arrives before the
    /// successor has restored this authority. It needs no clock or IO, grants
    /// nothing, and preserves the serial high-water mark and other owners.
    pub fn revoke_runtime(&mut self, runtime: &RuntimeOwner) -> Result<bool, Failure> {
        runtime.validate()?;
        let before = self.prompts.len() + self.tokens.len();
        self.prompts
            .retain(|prompt| &prompt.caller.runtime != runtime);
        self.tokens.retain(|grant| &grant.caller.runtime != runtime);
        Ok(before != self.prompts.len() + self.tokens.len())
    }
}

pub struct Authority {
    state: AuthoritySnapshot,
    limits: Limits,
    /// Process-local quarantine. Snapshots carry metadata only; a deferred
    /// restore seals every surviving runtime again, never a permission flag.
    deferred: Vec<RuntimeOwner>,
}

impl Authority {
    pub fn new(clock_epoch: String, limits: Limits) -> Result<Self, Failure> {
        limits.validate()?;
        if !valid_key(&clock_epoch) {
            return Err(Failure::InvalidRuntime);
        }
        Ok(Self {
            state: AuthoritySnapshot {
                version: SNAPSHOT_VERSION,
                clock_epoch,
                next_serial: 1,
                last_now_ms: 0,
                prompts: Vec::new(),
                tokens: Vec::new(),
            },
            limits,
            deferred: Vec::new(),
        })
    }

    pub fn prepare(
        &mut self,
        now_ms: u64,
        caller: &AuthenticatedCaller,
        ticket: OpaqueTicket,
        mut request: PrepareRequest,
        ttl_ms: u64,
    ) -> Result<PendingPrompt, Failure> {
        caller.validate()?;
        request.validate()?;
        if !valid_opaque(ticket.as_str()) {
            return Err(Failure::InvalidTicket);
        }
        let deadline_ms = deadline(now_ms, ttl_ms)?;
        self.expire(now_ms)?;
        self.require_revalidated(&caller.runtime)?;
        if self
            .state
            .prompts
            .iter()
            .any(|prompt| prompt.id.ticket == ticket)
            || self
                .state
                .tokens
                .iter()
                .any(|grant| grant.prompt_id.ticket == ticket)
        {
            return Err(Failure::DuplicateTicket);
        }
        self.check_capacity(
            &caller.runtime.owner,
            Usage {
                prompts: 1,
                tokens: 0,
                icon_bytes: request.presentation.icon.encoded_bytes,
            },
            Usage::default(),
        )?;
        request.editable_icon = false;
        let prompt = PendingPrompt {
            id: PromptId {
                serial: self.allocate_serial()?,
                ticket,
            },
            caller: caller.clone(),
            request,
            created_at_ms: now_ms,
            deadline_ms,
        };
        self.state.prompts.push(prompt.clone());
        Ok(prompt)
    }

    /// Local UI decision only. Never expose this operation as caller approval.
    /// Bad UI edits, duplicate entropy and full capacity leave the prompt pending.
    pub fn approve(
        &mut self,
        now_ms: u64,
        caller: &AuthenticatedCaller,
        prompt_id: &PromptId,
        selected: Presentation,
        entropy: OpaqueToken,
        token_ttl_ms: u64,
    ) -> Result<InstallGrant, Failure> {
        caller.validate()?;
        selected.validate()?;
        if !valid_opaque(&entropy.0) {
            return Err(Failure::InvalidToken);
        }
        let deadline_ms = deadline(now_ms, token_ttl_ms)?;
        self.expire(now_ms)?;
        self.require_revalidated(&caller.runtime)?;
        let index = self.prompt_index(prompt_id)?;
        let prompt = &self.state.prompts[index];
        same_owner(&prompt.caller, caller)?;
        if prompt.caller.source != caller.source {
            self.state.prompts.remove(index);
            return Err(Failure::SourceChanged);
        }
        if (!prompt.request.editable_name && selected.name != prompt.request.presentation.name)
            || selected.icon != prompt.request.presentation.icon
        {
            return Err(Failure::NotEditable);
        }
        if self.state.tokens.iter().any(|grant| {
            grant
                .token
                .parts()
                .is_ok_and(|(_, value)| value == entropy.0)
        }) {
            return Err(Failure::DuplicateToken);
        }
        self.check_capacity(
            &caller.runtime.owner,
            Usage {
                prompts: 0,
                tokens: 1,
                icon_bytes: selected.icon.encoded_bytes,
            },
            Usage {
                prompts: 1,
                tokens: 0,
                icon_bytes: prompt.request.presentation.icon.encoded_bytes,
            },
        )?;
        let serial = self.allocate_serial()?;
        let prompt = self.state.prompts.remove(index);
        let grant = InstallGrant {
            prompt_id: prompt.id,
            token: InstallToken(format!("{serial:016x}.{}", entropy.0)),
            caller: prompt.caller,
            presentation: selected,
            launcher_type: prompt.request.launcher_type,
            target: prompt.request.target,
            issued_at_ms: now_ms,
            deadline_ms,
        };
        self.state.tokens.push(grant.clone());
        Ok(grant)
    }

    /// Consume before IO, exactly once. A malformed token or another owner
    /// cannot remove the rightful caller's token. Fresh attested source facts
    /// must still match the approval; stale own-source tokens are revoked.
    pub fn consume_install(
        &mut self,
        now_ms: u64,
        caller: &AuthenticatedCaller,
        token: &str,
    ) -> Result<AuthorizedInstall, Failure> {
        caller.validate()?;
        token_parts(token)?;
        self.expire(now_ms)?;
        self.require_revalidated(&caller.runtime)?;
        let index = self
            .state
            .tokens
            .iter()
            .position(|grant| grant.token.0 == token)
            .ok_or(Failure::UnknownToken)?;
        same_owner(&self.state.tokens[index].caller, caller)?;
        let grant = self.state.tokens.remove(index);
        if grant.caller.source != caller.source {
            return Err(Failure::SourceChanged);
        }
        Ok(AuthorizedInstall {
            caller: grant.caller,
            presentation: grant.presentation,
            launcher_type: grant.launcher_type,
            target: grant.target,
        })
    }

    /// No trusted bypass exists in v1, including after ordinary local approval.
    #[cfg(test)]
    pub fn request_install_token(
        &self,
        _caller: Option<&AuthenticatedCaller>,
    ) -> Result<InstallGrant, Failure> {
        Err(Failure::AccessDenied)
    }

    pub fn cancel(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        prompt_id: &PromptId,
    ) -> Result<bool, Failure> {
        runtime.validate()?;
        self.expire(now_ms)?;
        if let Some(index) = self
            .state
            .prompts
            .iter()
            .position(|prompt| &prompt.id == prompt_id)
        {
            if &self.state.prompts[index].caller.runtime != runtime {
                return Err(Failure::WrongOwner);
            }
            self.state.prompts.remove(index);
            return Ok(true);
        }
        if let Some(index) = self
            .state
            .tokens
            .iter()
            .position(|grant| &grant.prompt_id == prompt_id)
        {
            if &self.state.tokens[index].caller.runtime != runtime {
                return Err(Failure::WrongOwner);
            }
            self.state.tokens.remove(index);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn owner_lost(&mut self, now_ms: u64, runtime: &RuntimeOwner) -> Result<Usage, Failure> {
        runtime.validate()?;
        self.reconcile(now_ms, |caller| &caller.runtime != runtime, |_| true)
    }

    #[cfg(test)]
    pub fn bus_lost(&mut self, now_ms: u64, bus_epoch: &str) -> Result<Usage, Failure> {
        self.reconcile(
            now_ms,
            |caller| caller.runtime.bus_epoch != bus_epoch,
            |_| true,
        )
    }

    /// Apply fresh current-source, owner-liveness and blob-reference facts.
    /// Report removed transient usage, including entries that expired now.
    pub fn reconcile(
        &mut self,
        now_ms: u64,
        mut caller_is_current: impl FnMut(&AuthenticatedCaller) -> bool,
        mut icon_is_current: impl FnMut(&IconRef) -> bool,
    ) -> Result<Usage, Failure> {
        let before = self.usage(None);
        self.expire(now_ms)?;
        self.state.prompts.retain(|prompt| {
            caller_is_current(&prompt.caller) && icon_is_current(&prompt.request.presentation.icon)
        });
        self.state.tokens.retain(|grant| {
            caller_is_current(&grant.caller) && icon_is_current(&grant.presentation.icon)
        });
        self.prune_deferred();
        Ok(subtract(before, self.usage(None)))
    }

    /// Deadline equality is expired; no wall clock or scheduling is consulted.
    pub fn expire(&mut self, now_ms: u64) -> Result<Usage, Failure> {
        if now_ms < self.state.last_now_ms {
            return Err(Failure::ClockMovedBackwards);
        }
        self.state.last_now_ms = now_ms;
        let before = self.usage(None);
        self.state
            .prompts
            .retain(|prompt| now_ms < prompt.deadline_ms);
        self.state.tokens.retain(|grant| now_ms < grant.deadline_ms);
        self.prune_deferred();
        Ok(subtract(before, self.usage(None)))
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.state
            .prompts
            .iter()
            .map(|prompt| prompt.deadline_ms)
            .chain(self.state.tokens.iter().map(|grant| grant.deadline_ms))
            .min()
    }

    /// Queued prompts and completed approvals retain their slots and icon byte
    /// reservations until cancellation, expiry, owner loss or token consumption.
    /// Owner budgets follow persistent OwnerKey across runtime instances/buses.
    pub fn usage(&self, owner: Option<&OwnerKey>) -> Usage {
        let mut usage = Usage::default();
        for prompt in &self.state.prompts {
            if owner.is_none_or(|owner| owner == &prompt.caller.runtime.owner) {
                usage.prompts += 1;
                usage.icon_bytes += prompt.request.presentation.icon.encoded_bytes;
            }
        }
        for grant in &self.state.tokens {
            if owner.is_none_or(|owner| owner == &grant.caller.runtime.owner) {
                usage.tokens += 1;
                usage.icon_bytes += grant.presentation.icon.encoded_bytes;
            }
        }
        usage
    }

    pub fn snapshot(&self) -> AuthoritySnapshot {
        self.state.clone()
    }

    pub fn pending_prompts(&self) -> &[PendingPrompt] {
        &self.state.prompts
    }

    pub fn install_grants(&self) -> &[InstallGrant] {
        &self.state.tokens
    }

    /// Metadata from these owners is unavailable for UI approval or redemption
    /// until the generation has both fresh broker/source facts and worker-
    /// validated icon receipts. This bit never authenticates an owner itself.
    pub fn requires_revalidation(&self, runtime: &RuntimeOwner) -> bool {
        self.deferred.contains(runtime)
    }

    fn require_revalidated(&self, runtime: &RuntimeOwner) -> Result<(), Failure> {
        if self.requires_revalidation(runtime) {
            Err(Failure::RevalidationRequired)
        } else {
            Ok(())
        }
    }

    fn prune_deferred(&mut self) {
        let state = &self.state;
        self.deferred.retain(|runtime| {
            state
                .prompts
                .iter()
                .any(|prompt| prompt.caller.runtime == *runtime)
                || state
                    .tokens
                    .iter()
                    .any(|grant| grant.caller.runtime == *runtime)
        });
    }

    /// Retains expiring metadata during async restore with no live records (prepare/approve/consume
    /// blocked for that runtime; cancel/expire/owner-loss remain).
    /// Callers must filter metadata getters by `requires_revalidation` before presenting a consent
    /// card.
    pub fn restore_deferred(
        snapshot: AuthoritySnapshot,
        now_ms: u64,
        clock_epoch: &str,
        limits: Limits,
    ) -> Result<Self, Failure> {
        // Quarantines restored records without validating yet; revalidate_owner checks them before
        // use.
        let mut authority =
            Self::restore(snapshot, now_ms, clock_epoch, limits, |_| true, |_| true)?;
        for runtime in authority
            .state
            .prompts
            .iter()
            .map(|prompt| &prompt.caller.runtime)
            .chain(
                authority
                    .state
                    .tokens
                    .iter()
                    .map(|grant| &grant.caller.runtime),
            )
        {
            if !authority.deferred.contains(runtime) {
                authority.deferred.push(runtime.clone());
            }
        }
        Ok(authority)
    }

    /// Supplies fresh broker/source facts and worker blob receipts for this live runtime while
    /// other owners stay sealed with original deadlines and budgets.
    /// Changed source or missing blob revokes only affected records; it never rewrites them to the
    /// new source or grants approval.
    pub fn revalidate_owner(
        &mut self,
        now_ms: u64,
        caller: &AuthenticatedCaller,
        mut icon_is_current: impl FnMut(&IconRef) -> bool,
    ) -> Result<Usage, Failure> {
        caller.validate()?;
        let before = self.usage(None);
        self.expire(now_ms)?;
        self.state.prompts.retain(|prompt| {
            prompt.caller.runtime != caller.runtime
                || (prompt.caller == *caller && icon_is_current(&prompt.request.presentation.icon))
        });
        self.state.tokens.retain(|grant| {
            grant.caller.runtime != caller.runtime
                || (grant.caller == *caller && icon_is_current(&grant.presentation.icon))
        });
        self.deferred.retain(|runtime| runtime != &caller.runtime);
        self.prune_deferred();
        Ok(subtract(before, self.usage(None)))
    }

    /// Validates the envelope before use and requires current caller and blob validators; exact
    /// owners/sources keep original deadlines while stale ones drop.
    /// A different monotonic epoch or clock rollback rejects the entire snapshot.
    pub fn restore(
        snapshot: AuthoritySnapshot,
        now_ms: u64,
        clock_epoch: &str,
        limits: Limits,
        caller_is_current: impl FnMut(&AuthenticatedCaller) -> bool,
        icon_is_current: impl FnMut(&IconRef) -> bool,
    ) -> Result<Self, Failure> {
        limits.validate()?;
        if snapshot.version != SNAPSHOT_VERSION
            || snapshot.clock_epoch != clock_epoch
            || !valid_key(clock_epoch)
            || now_ms < snapshot.last_now_ms
        {
            return Err(Failure::IncompatibleSnapshot);
        }
        if snapshot.next_serial == 0 || snapshot.prompts.len() > 64 || snapshot.tokens.len() > 256 {
            return Err(Failure::InvalidSnapshot);
        }
        let mut serials = std::collections::BTreeSet::new();
        let mut tickets = std::collections::BTreeSet::new();
        let mut entropies = std::collections::BTreeSet::new();
        for prompt in &snapshot.prompts {
            prompt
                .caller
                .validate()
                .map_err(|_| Failure::InvalidSnapshot)?;
            prompt
                .request
                .validate()
                .map_err(|_| Failure::InvalidSnapshot)?;
            if !valid_opaque(prompt.id.ticket.as_str())
                || prompt.request.editable_icon
                || prompt.id.serial == 0
                || prompt.id.serial >= snapshot.next_serial
                || !serials.insert(prompt.id.serial)
                || !tickets.insert(prompt.id.ticket.as_str())
                || !valid_stored_deadline(
                    prompt.created_at_ms,
                    prompt.deadline_ms,
                    snapshot.last_now_ms,
                )
            {
                return Err(Failure::InvalidSnapshot);
            }
        }
        for grant in &snapshot.tokens {
            grant
                .caller
                .validate()
                .map_err(|_| Failure::InvalidSnapshot)?;
            let request = PrepareRequest {
                presentation: grant.presentation.clone(),
                launcher_type: grant.launcher_type,
                target: grant.target.clone(),
                editable_name: false,
                editable_icon: false,
            };
            request.validate().map_err(|_| Failure::InvalidSnapshot)?;
            let (serial, entropy) = grant.token.parts().map_err(|_| Failure::InvalidSnapshot)?;
            if !valid_opaque(grant.prompt_id.ticket.as_str())
                || grant.prompt_id.serial == 0
                || grant.prompt_id.serial >= serial
                || !serials.insert(grant.prompt_id.serial)
                || !tickets.insert(grant.prompt_id.ticket.as_str())
                || serial >= snapshot.next_serial
                || !serials.insert(serial)
                || !entropies.insert(entropy)
                || !valid_stored_deadline(
                    grant.issued_at_ms,
                    grant.deadline_ms,
                    snapshot.last_now_ms,
                )
            {
                return Err(Failure::InvalidSnapshot);
            }
        }
        let mut authority = Self {
            state: snapshot,
            limits,
            deferred: Vec::new(),
        };
        authority.reconcile(now_ms, caller_is_current, icon_is_current)?;
        authority.check_all_capacity()?;
        Ok(authority)
    }

    fn allocate_serial(&mut self) -> Result<u64, Failure> {
        let serial = self.state.next_serial;
        self.state.next_serial = serial.checked_add(1).ok_or(Failure::SequenceExhausted)?;
        Ok(serial)
    }

    fn prompt_index(&self, id: &PromptId) -> Result<usize, Failure> {
        self.state
            .prompts
            .iter()
            .position(|prompt| &prompt.id == id)
            .ok_or(Failure::UnknownPrompt)
    }

    fn check_capacity(&self, owner: &OwnerKey, add: Usage, remove: Usage) -> Result<(), Failure> {
        let owner_usage = add_usage(subtract(self.usage(Some(owner)), remove), add);
        let generation_usage = add_usage(subtract(self.usage(None), remove), add);
        check_usage(owner_usage, self.limits, true)?;
        check_usage(generation_usage, self.limits, false)
    }

    fn check_all_capacity(&self) -> Result<(), Failure> {
        check_usage(self.usage(None), self.limits, false)?;
        for owner in self
            .state
            .prompts
            .iter()
            .map(|p| &p.caller.runtime.owner)
            .chain(self.state.tokens.iter().map(|t| &t.caller.runtime.owner))
        {
            check_usage(self.usage(Some(owner)), self.limits, true)?;
        }
        Ok(())
    }
}

fn check_usage(usage: Usage, limits: Limits, owner: bool) -> Result<(), Failure> {
    let checks = if owner {
        [
            (usage.prompts > limits.owner_prompts, Capacity::OwnerPrompts),
            (usage.tokens > limits.owner_tokens, Capacity::OwnerTokens),
            (
                usage.icon_bytes > limits.owner_icon_bytes,
                Capacity::OwnerIconBytes,
            ),
        ]
    } else {
        [
            (
                usage.prompts > limits.generation_prompts,
                Capacity::GenerationPrompts,
            ),
            (
                usage.tokens > limits.generation_tokens,
                Capacity::GenerationTokens,
            ),
            (
                usage.icon_bytes > limits.generation_icon_bytes,
                Capacity::GenerationIconBytes,
            ),
        ]
    };
    for (exceeded, capacity) in checks {
        if exceeded {
            return Err(Failure::AtCapacity(capacity));
        }
    }
    Ok(())
}

fn subtract(left: Usage, right: Usage) -> Usage {
    Usage {
        prompts: left.prompts - right.prompts,
        tokens: left.tokens - right.tokens,
        icon_bytes: left.icon_bytes - right.icon_bytes,
    }
}

fn add_usage(left: Usage, right: Usage) -> Usage {
    Usage {
        prompts: left.prompts + right.prompts,
        tokens: left.tokens + right.tokens,
        icon_bytes: left.icon_bytes + right.icon_bytes,
    }
}

fn same_owner(stored: &AuthenticatedCaller, current: &AuthenticatedCaller) -> Result<(), Failure> {
    if stored.runtime == current.runtime {
        Ok(())
    } else {
        Err(Failure::WrongOwner)
    }
}

fn token_parts(value: &str) -> Result<(u64, &str), Failure> {
    if !(33..=145).contains(&value.len()) {
        return Err(Failure::InvalidToken);
    }
    let (serial, entropy) = value.split_once('.').ok_or(Failure::InvalidToken)?;
    if serial.len() != 16
        || !serial
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || !valid_opaque(entropy)
    {
        return Err(Failure::InvalidToken);
    }
    let serial = u64::from_str_radix(serial, 16).map_err(|_| Failure::InvalidToken)?;
    if serial == 0 {
        return Err(Failure::InvalidToken);
    }
    Ok((serial, entropy))
}

fn deadline(now_ms: u64, ttl_ms: u64) -> Result<u64, Failure> {
    if !(1..=MAX_TOKEN_LIFETIME_MS).contains(&ttl_ms) {
        return Err(Failure::InvalidLifetime);
    }
    now_ms.checked_add(ttl_ms).ok_or(Failure::DeadlineOverflow)
}

fn valid_stored_deadline(issued: u64, deadline: u64, last_now: u64) -> bool {
    issued <= last_now
        && deadline
            .checked_sub(issued)
            .is_some_and(|ttl| (1..=MAX_TOKEN_LIFETIME_MS).contains(&ttl))
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TEXT_BYTES
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b':'))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn valid_opaque(value: &str) -> bool {
    (16..=128).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn valid_unique_sender(value: &str) -> bool {
    value.len() <= 255
        && value.strip_prefix(':').is_some_and(|value| {
            value.contains('.')
                && value.split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                })
        })
}

/// Conservative shape check only. The entry parser independently validates the
/// final target at install time. Credentials, escapes in the authority, controls
/// and ambiguous slash forms are rejected before presenting consent.
fn valid_http_target(value: &str) -> bool {
    if value.len() > MAX_TARGET_BYTES
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.contains('\\')
    {
        return false;
    }
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"));
    rest.is_some_and(|rest| {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !authority.is_empty()
            && !authority.contains(['@', '%'])
            && authority
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b':' | b'[' | b']'))
    })
}

// Redaction makes accidental debug output content-free. Structured failures and
// usage counters provide the diagnostics; identities and UI content do not.
macro_rules! redacted_debug {
    ($($name:ident),+ $(,)?) => {$(
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }
    )+};
}

redacted_debug!(
    OwnerKey,
    SourceBinding,
    ProcessBirth,
    RuntimeOwner,
    AuthenticatedCaller,
    IconRef,
    Presentation,
    PrepareRequest,
    OpaqueTicket,
    OpaqueToken,
    InstallToken,
    PromptId,
    PendingPrompt,
    InstallGrant,
    AuthorizedInstall,
    AuthoritySnapshot,
    Authority
);

#[cfg(test)]
mod tests;
