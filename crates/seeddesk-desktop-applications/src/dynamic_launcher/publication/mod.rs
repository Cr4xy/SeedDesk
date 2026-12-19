//! Joins consumed consent, strict input validation and the one owned store.
//!
//! Every operation blocks: run it on the parent's IO worker. The parent opens
//! `OwnedStore` with its injected trusted data root and supplies fresh broker
//! facts on every call. These types and comparisons authenticate nothing by
//! themselves. No home, environment, process or application discovery occurs.
//!
//! `publish` takes an already-consumed approval, never a token. Its required
//! callback must current-check and pin the actual source, executable and domain
//! against the frozen recipe, then rewrite a bare executable to the frozen
//! absolute command. Parsing and normalization alone grant no authority. There
//! is no default policy and no way here to restore a failed approval's token.
//! Recovery can also publish, so it requires the current source and recipe
//! policy again. A successful owned read is only a snapshot, never launch
//! permission: the parent revalidates source/recipe and uses its normal catalog.
//!
//! Store receipts remain store receipts, distinct from `PersistentWriteId`.
//! Mutation receipts pass through unchanged, including Prepared and NeedsSync.

use super::{
    authority::{
        AuthenticatedCaller, AuthorizedInstall, IconRef, LauncherType, OwnerKey, Presentation,
        SourceBinding,
    },
    entry::{self, EntryError, ValidatedEntry},
    icon::{self, IconError},
    store::{
        IconReceipt, InstallRequest, InstallationId, MutationReceipt, OwnedBundle,
        OwnedDescription, OwnedStore, Revision, StoreError,
    },
};
use seeddesk_core::digest::{hex, sha256};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Component, Path},
};

#[cfg(test)]
mod tests;

pub const MAX_METADATA_BYTES: usize = super::store::MAX_METADATA_BYTES;
const SCHEMA: u32 = 1;
const MAX_NAME_BYTES: usize = super::authority::MAX_NAME_BYTES;
const MAX_TARGET_BYTES: usize = 8192;

/// Only durable identity and approved metadata. Runtime owner, prompt, token
/// and authority state must never be added to this record.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommittedMetadata {
    schema: u32,
    pub owner: OwnerKey,
    pub source: SourceBinding,
    pub desktop_file_id: String,
    pub presentation: Presentation,
    pub launcher_type: LauncherType,
    #[serde(deserialize_with = "required_target")]
    pub target: Option<String>,
}

impl fmt::Debug for CommittedMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CommittedMetadata(<redacted>)")
    }
}

impl CommittedMetadata {
    fn from_approval(approval: &AuthorizedInstall, desktop_file_id: &str) -> Result<Self> {
        let metadata = Self {
            schema: SCHEMA,
            owner: approval.caller.runtime.owner.clone(),
            source: approval.caller.source.clone(),
            desktop_file_id: desktop_file_id.to_owned(),
            presentation: approval.presentation.clone(),
            launcher_type: approval.launcher_type,
            target: approval.target.clone(),
        };
        metadata.validate()?;
        Ok(metadata)
    }

    fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA {
            return Err(Failure::InvalidMetadata);
        }
        stable_owner_key(&self.owner).map_err(|_| Failure::InvalidMetadata)?;
        SourceBinding::new(
            self.source.installation_key.clone(),
            self.source.source_revision.clone(),
            self.source.recipe_digest.clone(),
        )
        .map_err(|_| Failure::InvalidMetadata)?;
        validate_desktop_id(&self.owner, &self.desktop_file_id)
            .map_err(|_| Failure::InvalidMetadata)?;
        validate_icon_ref(&self.presentation.icon)?;
        entry::validate_name(&self.presentation.name).map_err(|_| Failure::InvalidMetadata)?;
        if self.presentation.name.len() > MAX_NAME_BYTES {
            return Err(Failure::InvalidMetadata);
        }
        // Schema validation only. The required parent callback owns actual
        // domain, executable and frozen recipe authorization.
        match (self.launcher_type, self.target.as_deref()) {
            (LauncherType::Application, None) => (),
            (LauncherType::WebApplication, Some(target)) if http_target_shape(target) => (),
            _ => return Err(Failure::InvalidMetadata),
        }
        Ok(())
    }

    fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| Failure::InvalidMetadata)?;
        if bytes.len() > MAX_METADATA_BYTES {
            return Err(Failure::InvalidMetadata);
        }
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_METADATA_BYTES {
            return Err(Failure::InvalidMetadata);
        }
        let metadata: Self = serde_json::from_slice(bytes).map_err(|_| Failure::InvalidMetadata)?;
        metadata.validate()?;
        Ok(metadata)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyRefusal {
    Denied,
    SourceChanged,
    RecipeMismatch,
    ExecutableChanged,
    TargetMismatch,
    UnboundCommand,
}

#[derive(Debug)]
pub enum Failure {
    InvalidIdentity,
    InvalidDesktopId,
    CallerChanged,
    /// Stable owner/installation match, but current source revision or recipe differs.
    StaleSource,
    InvalidMetadata,
    IconMismatch,
    Entry(EntryError),
    Icon(IconError),
    Policy(PolicyRefusal),
    Store(StoreError),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentity => f.write_str("The launcher owner is invalid."),
            Self::InvalidDesktopId => {
                f.write_str("The launcher filename is outside its app namespace.")
            }
            Self::CallerChanged => f.write_str("The application changed after launcher approval."),
            Self::StaleSource => {
                f.write_str("The launcher's application source or launch recipe changed.")
            }
            Self::InvalidMetadata => f.write_str("The saved launcher metadata is invalid."),
            Self::IconMismatch => f.write_str("The launcher icon differs from the approved icon."),
            Self::Entry(error) => fmt::Display::fmt(error, f),
            Self::Icon(error) => fmt::Display::fmt(error, f),
            Self::Policy(reason) => {
                write!(
                    f,
                    "The launcher no longer matches its approved launch recipe: {reason:?}."
                )
            }
            Self::Store(error) => fmt::Display::fmt(error, f),
        }
    }
}
impl std::error::Error for Failure {}
impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}
impl From<EntryError> for Failure {
    fn from(error: EntryError) -> Self {
        Self::Entry(error)
    }
}
impl From<IconError> for Failure {
    fn from(error: IconError) -> Self {
        Self::Icon(error)
    }
}
type Result<T> = std::result::Result<T, Failure>;

fn required_target<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

pub struct PublishRequest<'a> {
    pub caller: &'a AuthenticatedCaller,
    pub approval: AuthorizedInstall,
    pub desktop_file_id: &'a str,
    pub desktop_entry: &'a [u8],
    pub icon_receipt: &'a IconReceipt,
    pub expected_revision: Option<&'a Revision>,
}

/// No callback means no callable publication API. A refusal occurs before
/// `OwnedStore::install`, so no new bundle or export is written on that path.
pub fn publish(
    store: &OwnedStore,
    request: PublishRequest<'_>,
    normalize_and_bind_recipe: impl FnOnce(
        &ValidatedEntry,
        &AuthorizedInstall,
    ) -> std::result::Result<ValidatedEntry, PolicyRefusal>,
) -> Result<MutationReceipt> {
    validate_caller(request.caller)?;
    if request.caller != &request.approval.caller {
        return Err(
            if request.caller.runtime == request.approval.caller.runtime {
                Failure::StaleSource
            } else {
                Failure::CallerChanged
            },
        );
    }
    let identity = StoreIdentity::new(request.caller, request.desktop_file_id)?;
    let metadata = CommittedMetadata::from_approval(&request.approval, request.desktop_file_id)?;
    let parsed = entry::parse(request.desktop_entry)?;
    let approved_icon = &metadata.presentation.icon;
    if request.icon_receipt.id() != approved_icon.id
        || hex(request.icon_receipt.digest()) != approved_icon.content_digest
        || request.icon_receipt.encoded_length() != approved_icon.encoded_bytes
    {
        return Err(Failure::IconMismatch);
    }
    let png = store.read_icon(request.icon_receipt)?;
    validate_icon(approved_icon, &png)?;
    let bound = normalize_and_bind_recipe(&parsed, &request.approval).map_err(Failure::Policy)?;
    require_bound_command(&bound)?;
    let encoded = metadata.encode()?;
    // Return the store's exact outcome. After its publication point a sync or
    // export issue is an explicit receipt, not a generic failed installation.
    Ok(store.install(
        InstallRequest {
            id: identity.as_id(),
            metadata: &encoded,
            png: &png,
            expected_revision: request.expected_revision,
        },
        |path| bound.render(&metadata.presentation.name, path),
    )?)
}

pub struct OwnedLauncher {
    pub metadata: CommittedMetadata,
    pub bundle: OwnedBundle,
    pub bitmap: std::sync::Arc<seeddesk_core::icon::Bitmap>,
}
pub struct OwnedPreview {
    pub metadata: CommittedMetadata,
    pub description: OwnedDescription,
}

/// Bounded receipt-only probe. This reserves output storage, and does not
/// validate payload bytes or establish permission to launch/recover a file.
pub fn inspect_owned(
    store: &OwnedStore,
    caller: &AuthenticatedCaller,
    desktop_file_id: &str,
) -> Result<OwnedPreview> {
    let identity = StoreIdentity::new(caller, desktop_file_id)?;
    let description = store.describe(identity.as_id())?;
    let metadata = CommittedMetadata::decode(&description.metadata)?;
    if metadata.owner != caller.runtime.owner
        || metadata.source.installation_key != caller.source.installation_key
        || metadata.desktop_file_id != desktop_file_id
        || metadata.presentation.icon.encoded_bytes != description.icon_bytes as u64
    {
        return Err(Failure::InvalidMetadata);
    }
    if metadata.source != caller.source {
        return Err(Failure::StaleSource);
    }
    Ok(OwnedPreview {
        metadata,
        description,
    })
}

impl fmt::Debug for OwnedLauncher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedLauncher")
            .field("revision", &self.bundle.revision)
            .field("phase", &self.bundle.phase)
            .finish_non_exhaustive()
    }
}

pub fn read_owned(
    store: &OwnedStore,
    caller: &AuthenticatedCaller,
    desktop_file_id: &str,
) -> Result<OwnedLauncher> {
    let identity = StoreIdentity::new(caller, desktop_file_id)?;
    let bundle = store.read(identity.as_id())?;
    let owned = validate_bundle(bundle)?;
    let metadata = &owned.metadata;
    if metadata.owner != caller.runtime.owner
        || metadata.source.installation_key != caller.source.installation_key
        || metadata.desktop_file_id != desktop_file_id
    {
        return Err(Failure::InvalidMetadata);
    }
    if metadata.source != caller.source {
        return Err(Failure::StaleSource);
    }
    Ok(owned)
}

/// Read-only lookup for menu activation (even by non-creating callers), never mutation or execution
/// authority.
/// Parent must compare returned source/recipe with a fresh current source and use ordinary registry
/// launch rules.
pub fn read_selected(
    store: &OwnedStore,
    selector: &super::invocation::Selector,
) -> Result<OwnedLauncher> {
    selector.encode().map_err(|_| Failure::InvalidIdentity)?;
    let id = selector.as_id();
    let owned = validate_bundle(store.read(id)?)?;
    if stable_owner_key(&owned.metadata.owner)? != id.owner
        || owned.metadata.owner.namespace != id.app_id
        || owned.metadata.source.installation_key != id.installation_key
        || owned.metadata.desktop_file_id != id.desktop_file_id
    {
        return Err(Failure::InvalidMetadata);
    }
    Ok(owned)
}

fn validate_bundle(bundle: OwnedBundle) -> Result<OwnedLauncher> {
    let metadata = CommittedMetadata::decode(&bundle.metadata)?;
    let bitmap = validate_icon(&metadata.presentation.icon, &bundle.png)?.bitmap_arc();
    let parsed = entry::parse(bundle.entry.as_bytes())?;
    require_bound_command(&parsed)?;
    if parsed.render(&metadata.presentation.name, &bundle.icon_path)? != bundle.entry {
        return Err(Failure::InvalidMetadata);
    }
    Ok(OwnedLauncher {
        metadata,
        bundle,
        bitmap,
    })
}

/// This may create the initial public export. Recheck the exact current source
/// and the parent's actual recipe policy, even when the bundle is already public.
pub fn recover_owned(
    store: &OwnedStore,
    caller: &AuthenticatedCaller,
    desktop_file_id: &str,
    expected: &Revision,
    validate_current_recipe: impl FnOnce(
        &ValidatedEntry,
        &CommittedMetadata,
        &AuthenticatedCaller,
    ) -> std::result::Result<(), PolicyRefusal>,
) -> Result<MutationReceipt> {
    let owned = read_owned(store, caller, desktop_file_id)?;
    if owned.bundle.revision != *expected {
        return Err(Failure::Store(StoreError::Conflict));
    }
    let parsed = entry::parse(owned.bundle.entry.as_bytes())?;
    validate_current_recipe(&parsed, &owned.metadata, caller).map_err(Failure::Policy)?;
    let identity = StoreIdentity::new(caller, desktop_file_id)?;
    Ok(store.recover(identity.as_id(), expected)?)
}

/// Removal authority is stable owner + installation + exact store revision.
/// A source update must not strand a launcher's owner unable to remove it.
pub fn remove_owned(
    store: &OwnedStore,
    caller: &AuthenticatedCaller,
    desktop_file_id: &str,
    expected: &Revision,
) -> Result<MutationReceipt> {
    let identity = StoreIdentity::new(caller, desktop_file_id)?;
    Ok(store.remove(identity.as_id(), expected)?)
}

pub fn finish_removal(
    store: &OwnedStore,
    caller: &AuthenticatedCaller,
    desktop_file_id: &str,
    expected: &Revision,
) -> Result<MutationReceipt> {
    let identity = StoreIdentity::new(caller, desktop_file_id)?;
    Ok(store.finish_removal(identity.as_id(), expected)?)
}

/// Domain and length separation commit to both full stable owner fields. The
/// opaque store owner key carries no runtime session or mutable source facts.
pub fn stable_owner_key(owner: &OwnerKey) -> Result<String> {
    OwnerKey::new(owner.principal_key.clone(), owner.namespace.clone())
        .map_err(|_| Failure::InvalidIdentity)?;
    let mut bytes = b"seeddesk.dynamic-launcher.owner.v1\0".to_vec();
    for field in [&owner.principal_key, &owner.namespace] {
        bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
        bytes.extend_from_slice(field.as_bytes());
    }
    Ok(hex(sha256(&bytes)))
}

struct StoreIdentity {
    owner: String,
    installation_key: String,
    namespace: String,
    desktop_file_id: String,
}
impl StoreIdentity {
    fn new(caller: &AuthenticatedCaller, desktop_file_id: &str) -> Result<Self> {
        validate_caller(caller)?;
        validate_desktop_id(&caller.runtime.owner, desktop_file_id)?;
        Ok(Self {
            owner: stable_owner_key(&caller.runtime.owner)?,
            installation_key: caller.source.installation_key.clone(),
            namespace: caller.runtime.owner.namespace.clone(),
            desktop_file_id: desktop_file_id.to_owned(),
        })
    }
    fn as_id(&self) -> InstallationId<'_> {
        InstallationId {
            owner: &self.owner,
            installation_key: &self.installation_key,
            app_id: &self.namespace,
            desktop_file_id: &self.desktop_file_id,
        }
    }
}

fn validate_caller(caller: &AuthenticatedCaller) -> Result<()> {
    AuthenticatedCaller::new(caller.runtime.clone(), caller.source.clone())
        .map_err(|_| Failure::InvalidIdentity)?;
    Ok(())
}

fn validate_desktop_id(owner: &OwnerKey, desktop_file_id: &str) -> Result<()> {
    let safe = |value: &str| {
        !value.is_empty()
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    let suffix = desktop_file_id
        .strip_prefix(&owner.namespace)
        .and_then(|tail| tail.strip_prefix('.'))
        .and_then(|tail| tail.strip_suffix(".desktop"));
    if desktop_file_id.len() > 255
        || !safe(&owner.namespace)
        || !safe(desktop_file_id)
        || suffix.is_none_or(str::is_empty)
    {
        return Err(Failure::InvalidDesktopId);
    }
    Ok(())
}

fn validate_icon_ref(reference: &IconRef) -> Result<()> {
    IconRef::new(
        reference.id.clone(),
        reference.content_digest.clone(),
        reference.encoded_bytes,
        reference.pixel_size,
        reference.media_type.clone(),
    )
    .map_err(|_| Failure::InvalidMetadata)?;
    if reference.id.len() != 32
        || !reference
            .id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Failure::InvalidMetadata);
    }
    Ok(())
}

fn validate_icon(reference: &IconRef, png: &[u8]) -> Result<icon::ValidatedIcon> {
    validate_icon_ref(reference)?;
    if reference.encoded_bytes != png.len() as u64 || reference.content_digest != hex(sha256(png)) {
        return Err(Failure::IconMismatch);
    }
    let validated = icon::validate_png(png)?;
    let header = validated.header();
    if header.encoded_bytes as u64 != reference.encoded_bytes
        || header.width != reference.pixel_size
        || header.height != reference.pixel_size
    {
        return Err(Failure::IconMismatch);
    }
    Ok(validated)
}

fn require_bound_command(entry: &ValidatedEntry) -> Result<()> {
    let executable = Path::new(entry.exec().executable());
    if !executable.is_absolute()
        || !executable
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return Err(Failure::Policy(PolicyRefusal::UnboundCommand));
    }
    Ok(())
}

fn http_target_shape(target: &str) -> bool {
    if target.len() > MAX_TARGET_BYTES
        || target.chars().any(|c| c.is_control() || c.is_whitespace())
        || target.contains('\\')
    {
        return false;
    }
    target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
        .is_some_and(|rest| {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            !authority.is_empty()
                && !authority.contains(['@', '%'])
                && authority
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-:[]".contains(&byte))
        })
}
