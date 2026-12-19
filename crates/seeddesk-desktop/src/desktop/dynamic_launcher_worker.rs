//! Blocking leaf for the generation's single bounded launcher IO worker (no dispatch loop, parser,
//! or second store). Relies on generation-supplied config and broker facts; does not authenticate
//! arbitrary Rust callers.

use super::{
    dynamic_launcher_namespace::NamespaceSnapshot,
    dynamic_launcher_recipe,
    dynamic_launcher_source::{ExpectedReceipt, PreparedSource, RequestFacts, SourceSnapshot},
};
use crate::dynamic_launcher::{
    admission::Admitted,
    authority::{AuthenticatedCaller, AuthorizedInstall, IconRef},
    icon::{self, ValidatedIcon},
    invocation::{self, Selector},
    publication::{self, PublishRequest},
    store::{IconReceipt, MutationReceipt, OwnedStore, Phase, Revision, StoreError},
    transfers::{BlobLease, DownloadWriter},
    wire::BlobKind,
};
use seeddesk_core::digest::hex;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Clone)]
pub(super) struct Paths {
    pub data: PathBuf,
    /// Stable installed account executable, never a session-copy path.
    pub account_launcher: PathBuf,
    pub publication: PathBuf,
}

/// Cancels future work, but never rolls back a transaction past its final pre-publication check.
#[derive(Clone, Default)]
pub(super) struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub(super) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    fn check(&self) -> Result<(), Failure> {
        if self.0.load(Ordering::Acquire) {
            Err(Failure::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub(super) struct Preparation {
    pub snapshot: SourceSnapshot,
    pub receipt: Option<ExpectedReceipt>,
    pub facts: RequestFacts,
    pub request: u64,
    pub epoch: String,
    pub sender: String,
    pub cancellation: Cancellation,
}

pub(super) struct Prepared {
    pub source: PreparedSource,
    pub admitted: Admitted,
    validated_at_micros: u64,
}

#[derive(Debug)]
pub(super) enum Failure {
    Cancelled,
    InvalidInput,
    SourceChanged,
    Capacity,
    Store,
    Publication(publication::Failure),
}

/// Invoke the supplied monotonic clock again after hashing: an input receipt's
/// deadline must not become valid forever merely because IO took a long time.
pub(super) fn prepare(
    input: Preparation,
    clock: &mut impl FnMut() -> Option<u64>,
) -> Result<Prepared, Failure> {
    input.cancellation.check()?;
    if !input.facts.eligible() || !dynamic_launcher_recipe::supported(&input.snapshot) {
        return Err(Failure::SourceChanged);
    }
    let started = clock().ok_or(Failure::SourceChanged)?;
    let source = input
        .snapshot
        .prepare(input.receipt, started)
        .map_err(|_| Failure::SourceChanged)?;
    let now = clock().ok_or(Failure::SourceChanged)?;
    if now < started
        || source
            .receipt()
            .is_some_and(|receipt| receipt.expires_monotonic_micros <= now)
    {
        return Err(Failure::SourceChanged);
    }
    let admitted = input
        .facts
        .admit(&source, input.request, &input.epoch, &input.sender)
        .ok_or(Failure::SourceChanged)?;
    input.cancellation.check()?;
    Ok(Prepared {
        source,
        admitted,
        validated_at_micros: now,
    })
}

pub(super) struct StagedIcon {
    pub receipt: IconReceipt,
    pub reference: IconRef,
    pub icon: ValidatedIcon,
}

impl StagedIcon {
    fn validated(receipt: IconReceipt, icon: ValidatedIcon) -> Result<Self, Failure> {
        let reference = IconRef::new(
            receipt.id().into(),
            hex(receipt.digest()),
            receipt.encoded_length(),
            icon.size(),
            "image/png".into(),
        )
        .map_err(|_| Failure::InvalidInput)?;
        Ok(Self {
            receipt,
            reference,
            icon,
        })
    }
}

pub(super) struct Publication {
    pub preparation: Preparation,
    /// Already consumed by Authority before parsing, hashing or filesystem IO.
    pub approval: AuthorizedInstall,
    pub desktop_file_id: String,
    pub entry: BlobLease,
    pub icon: IconReceipt,
    pub namespace: NamespaceSnapshot,
    pub expected_revision: Option<Revision>,
}

pub(super) enum OwnedOperation {
    Inspect {
        desktop_file_id: String,
    },
    Download {
        desktop_file_id: String,
        preview: Box<publication::OwnedPreview>,
        writer: DownloadWriter,
        kind: BlobKind,
        recovery_namespace: Option<Box<NamespaceSnapshot>>,
    },
    Remove {
        desktop_file_id: String,
    },
    Launch {
        desktop_file_id: String,
        selection: Box<super::dynamic_launcher_activation::Selection>,
    },
}
pub(super) enum OwnedAnswer {
    Preview(Box<publication::OwnedPreview>),
    Download {
        writer: DownloadWriter,
        kind: BlobKind,
        bytes: u32,
        size: u32,
        recovered: Option<MutationReceipt>,
    },
    Removed(MutationReceipt),
    Unconfirmed(MutationReceipt),
    Launch {
        metadata: Box<publication::CommittedMetadata>,
        selection: Box<super::dynamic_launcher_activation::Selection>,
    },
}

/// Read-only addressing state for ordinary activation. No caller/runtime owner
/// is invented for a menu or the public installed frontend.
pub(super) struct ActivationCandidate {
    pub metadata: publication::CommittedMetadata,
    pub revision: Revision,
}
pub(super) struct ActivationPreparation {
    pub selector: Selector,
    pub selection: Box<super::dynamic_launcher_activation::Selection>,
    pub candidate: ActivationCandidate,
    pub snapshot: SourceSnapshot,
    pub receipt: Option<ExpectedReceipt>,
    pub cancellation: Cancellation,
    pub deadline: u64,
}
pub(super) struct PreparedActivation {
    pub source: PreparedSource,
    pub metadata: publication::CommittedMetadata,
    pub selection: Box<super::dynamic_launcher_activation::Selection>,
}

pub(super) struct Worker {
    paths: Paths,
    store: OwnedStore,
}
impl Worker {
    /// Construct lazily on its IO thread after an accepted service event.
    pub(super) fn open(paths: Paths) -> Result<Self, Failure> {
        if !paths.account_launcher.is_absolute() || !paths.publication.is_absolute() {
            return Err(Failure::InvalidInput);
        }
        let store = OwnedStore::open(&paths.data).map_err(|_| Failure::Store)?;
        Ok(Self { paths, store })
    }
    pub(super) fn store(&self) -> &OwnedStore {
        &self.store
    }

    fn activation_command(
        &self,
        selector: &Selector,
        selection: &super::dynamic_launcher_activation::Selection,
    ) -> Result<Vec<String>, Failure> {
        let command = invocation::command(
            &self.paths.account_launcher,
            &self.paths.publication,
            selector,
        )
        .map_err(|_| Failure::InvalidInput)?;
        if !selection.matches_command(&command) {
            return Err(Failure::SourceChanged);
        }
        Ok(command)
    }

    pub(super) fn project_icon(
        &self,
        selector: &Selector,
        selection: &super::dynamic_launcher_activation::Selection,
    ) -> Result<Arc<seeddesk_core::icon::Bitmap>, Failure> {
        let owned =
            publication::read_selected(&self.store, selector).map_err(Failure::Publication)?;
        if owned.bundle.phase != Phase::Published
            || !selection.matches_icon(&owned.bundle.icon_path)
        {
            return Err(Failure::SourceChanged);
        }
        self.activation_command(selector, selection)?;
        // Do not pad a small icon before fitting it for the menu: a second
        // reduction would average its few opaque pixels into transparency.
        Ok(if owned.bitmap.width <= 128 && owned.bitmap.height <= 128 {
            owned.bitmap
        } else {
            Arc::new(owned.bitmap.fitted(128))
        })
    }

    pub(super) fn inspect_activation(
        &self,
        selector: &Selector,
        selection: &super::dynamic_launcher_activation::Selection,
        cancellation: &Cancellation,
    ) -> Result<ActivationCandidate, Failure> {
        cancellation.check()?;
        self.activation_command(selector, selection)?;
        let owned =
            publication::read_selected(&self.store, selector).map_err(Failure::Publication)?;
        if owned.bundle.phase != Phase::Published {
            return Err(Failure::SourceChanged);
        }
        cancellation.check()?;
        Ok(ActivationCandidate {
            metadata: owned.metadata,
            revision: owned.bundle.revision,
        })
    }

    pub(super) fn prepare_activation(
        &self,
        input: ActivationPreparation,
        clock: &mut impl FnMut() -> Option<u64>,
    ) -> Result<PreparedActivation, Failure> {
        input.cancellation.check()?;
        let started = clock().ok_or(Failure::SourceChanged)?;
        if started >= input.deadline || !dynamic_launcher_recipe::supported(&input.snapshot) {
            return Err(Failure::SourceChanged);
        }
        let source = input
            .snapshot
            .prepare(input.receipt, started)
            .map_err(|_| Failure::SourceChanged)?;
        let owned = publication::read_selected(&self.store, &input.selector)
            .map_err(Failure::Publication)?;
        if owned.bundle.phase != Phase::Published
            || owned.bundle.revision != input.candidate.revision
            || owned.metadata != input.candidate.metadata
        {
            return Err(Failure::SourceChanged);
        }
        let command = self.activation_command(&input.selector, &input.selection)?;
        let entry = crate::dynamic_launcher::entry::parse(owned.bundle.entry.as_bytes())
            .map_err(|_| Failure::InvalidInput)?;
        dynamic_launcher_recipe::validate_owned(&source, &owned.metadata, &entry, &command)
            .map_err(|error| Failure::Publication(publication::Failure::Policy(error)))?;
        let now = clock().ok_or(Failure::SourceChanged)?;
        if now < started
            || now >= input.deadline
            || source
                .receipt()
                .is_some_and(|receipt| receipt.expires_monotonic_micros <= now)
        {
            return Err(Failure::SourceChanged);
        }
        input.cancellation.check()?;
        Ok(PreparedActivation {
            source,
            metadata: owned.metadata,
            selection: input.selection,
        })
    }

    fn still_admitted(
        prepared: &Prepared,
        cancellation: &Cancellation,
        clock: &mut impl FnMut() -> Option<u64>,
    ) -> Result<(), Failure> {
        cancellation.check()?;
        let now = clock().ok_or(Failure::SourceChanged)?;
        if now < prepared.validated_at_micros
            || prepared
                .source
                .receipt()
                .is_some_and(|receipt| receipt.expires_monotonic_micros <= now)
        {
            return Err(Failure::SourceChanged);
        }
        Ok(())
    }

    /// Same IO worker only. Expected caller comes from the retained owner,
    /// prepared caller from this operation's fresh broker facts. Probe sizes
    /// grant no payload, publication or deletion permission by themselves.
    pub(super) fn owned(
        &self,
        prepared: &Prepared,
        expected: &AuthenticatedCaller,
        operation: OwnedOperation,
        cancellation: &Cancellation,
        clock: &mut impl FnMut() -> Option<u64>,
    ) -> Result<OwnedAnswer, Failure> {
        if &prepared.admitted.caller != expected {
            return Err(Failure::SourceChanged);
        }
        Self::still_admitted(prepared, cancellation, clock)?;
        match operation {
            OwnedOperation::Launch {
                desktop_file_id,
                selection,
            } => {
                let owned = publication::read_owned(&self.store, expected, &desktop_file_id)
                    .map_err(Failure::Publication)?;
                if owned.bundle.phase != Phase::Published {
                    return Err(Failure::SourceChanged);
                }
                let selector = Selector::for_caller(expected, &desktop_file_id)
                    .map_err(|_| Failure::InvalidInput)?;
                let command = self.activation_command(&selector, &selection)?;
                let entry = crate::dynamic_launcher::entry::parse(owned.bundle.entry.as_bytes())
                    .map_err(|_| Failure::InvalidInput)?;
                dynamic_launcher_recipe::validate_owned(
                    &prepared.source,
                    &owned.metadata,
                    &entry,
                    &command,
                )
                .map_err(|error| Failure::Publication(publication::Failure::Policy(error)))?;
                Self::still_admitted(prepared, cancellation, clock)?;
                Ok(OwnedAnswer::Launch {
                    metadata: Box::new(owned.metadata),
                    selection,
                })
            }
            OwnedOperation::Inspect { desktop_file_id } => {
                publication::inspect_owned(&self.store, expected, &desktop_file_id)
                    .map(|preview| OwnedAnswer::Preview(Box::new(preview)))
                    .map_err(Failure::Publication)
            }
            OwnedOperation::Remove { desktop_file_id } => {
                let selector = Selector::for_caller(expected, &desktop_file_id)
                    .map_err(|_| Failure::InvalidInput)?;
                let described = self.store.describe(selector.as_id());
                let (revision, finish) = match described {
                    Ok(description) => (description.revision, description.phase == Phase::Removed),
                    Err(StoreError::NotFound) => (
                        self.store
                            .removed_revision(selector.as_id())
                            .map_err(|error| {
                                Failure::Publication(publication::Failure::Store(error))
                            })?,
                        true,
                    ),
                    Err(error) => {
                        return Err(Failure::Publication(publication::Failure::Store(error)))
                    }
                };
                Self::still_admitted(prepared, cancellation, clock)?;
                // A source update does not change stable owner/installation
                // removal authority. No other namespace or app data is visited.
                let receipt = if finish {
                    publication::finish_removal(&self.store, expected, &desktop_file_id, &revision)
                } else {
                    publication::remove_owned(&self.store, expected, &desktop_file_id, &revision)
                };
                receipt
                    .map(OwnedAnswer::Removed)
                    .map_err(Failure::Publication)
            }
            OwnedOperation::Download {
                desktop_file_id,
                preview,
                mut writer,
                kind,
                recovery_namespace,
            } => {
                if writer.is_cancelled() {
                    return Err(Failure::Cancelled);
                }
                let owned = publication::read_owned(&self.store, expected, &desktop_file_id)
                    .map_err(Failure::Publication)?;
                if owned.bundle.revision != preview.description.revision
                    || owned.metadata != preview.metadata
                    || owned.bundle.phase == Phase::Removed
                {
                    return Err(Failure::SourceChanged);
                }
                let selector = Selector::for_caller(expected, &desktop_file_id)
                    .map_err(|_| Failure::InvalidInput)?;
                let command = invocation::command(
                    &self.paths.account_launcher,
                    &self.paths.publication,
                    &selector,
                )
                .map_err(|_| Failure::InvalidInput)?;
                let entry = crate::dynamic_launcher::entry::parse(owned.bundle.entry.as_bytes())
                    .map_err(|_| Failure::InvalidInput)?;
                dynamic_launcher_recipe::validate_owned(
                    &prepared.source,
                    &owned.metadata,
                    &entry,
                    &command,
                )
                .map_err(|error| Failure::Publication(publication::Failure::Policy(error)))?;
                let bytes = match kind {
                    BlobKind::Icon => owned.bundle.png.as_slice(),
                    BlobKind::DesktopEntry => owned.bundle.entry.as_bytes(),
                };
                let declared = match kind {
                    BlobKind::Icon => preview.description.icon_bytes,
                    BlobKind::DesktopEntry => preview.description.entry_bytes,
                };
                if bytes.len() != declared as usize {
                    return Err(Failure::SourceChanged);
                }
                let recovered = if owned.bundle.phase == Phase::Prepared {
                    let namespace = recovery_namespace.ok_or(Failure::SourceChanged)?;
                    namespace
                        .verify_recovery(
                            &self.store,
                            selector.as_id(),
                            &preview.description.revision,
                        )
                        .map_err(|_| Failure::SourceChanged)?;
                    Some(
                        publication::recover_owned(
                            &self.store,
                            expected,
                            &desktop_file_id,
                            &preview.description.revision,
                            |entry, metadata, _| {
                                if metadata != &preview.metadata {
                                    return Err(publication::PolicyRefusal::SourceChanged);
                                }
                                Self::still_admitted(prepared, cancellation, clock)
                                    .map_err(|_| publication::PolicyRefusal::SourceChanged)?;
                                if writer.is_cancelled() {
                                    return Err(publication::PolicyRefusal::Denied);
                                }
                                dynamic_launcher_recipe::validate_owned(
                                    &prepared.source,
                                    metadata,
                                    entry,
                                    &command,
                                )
                            },
                        )
                        .map_err(Failure::Publication)?,
                    )
                } else {
                    None
                };
                if recovered.as_ref().is_some_and(|receipt| {
                    receipt.phase != Phase::Published
                        || receipt.durability != crate::dynamic_launcher::store::Durability::Synced
                }) {
                    // The caller must retain this exact receipt. Returning a
                    // prepared/unsynced payload would imply successful recovery.
                    return Ok(OwnedAnswer::Unconfirmed(
                        recovered.expect("checked recovery receipt"),
                    ));
                }
                if let Err(failure) = Self::still_admitted(prepared, cancellation, clock) {
                    return recovered.map(OwnedAnswer::Unconfirmed).ok_or(failure);
                }
                if writer.append(bytes).is_err() {
                    return recovered
                        .map(OwnedAnswer::Unconfirmed)
                        .ok_or(Failure::Cancelled);
                }
                Ok(OwnedAnswer::Download {
                    writer,
                    kind,
                    bytes: declared,
                    size: owned.metadata.presentation.icon.pixel_size,
                    recovered,
                })
            }
        }
    }

    pub(super) fn stage(
        &self,
        upload: &BlobLease,
        cancellation: &Cancellation,
    ) -> Result<StagedIcon, Failure> {
        cancellation.check()?;
        if upload.kind() != BlobKind::Icon {
            return Err(Failure::InvalidInput);
        }
        let bytes = upload.bytes().map_err(|_| Failure::Cancelled)?;
        let icon = icon::validate_png(bytes).map_err(|_| Failure::InvalidInput)?;
        cancellation.check()?;
        // The upload reservation and decoded/icon presentation bounds are
        // independent. The store adds its separate aggregate disk accounting.
        upload.bytes().map_err(|_| Failure::Cancelled)?;
        let receipt = self.store.stage_icon(bytes).map_err(|error| match error {
            crate::dynamic_launcher::store::StoreError::Capacity => Failure::Capacity,
            _ => Failure::Store,
        })?;
        StagedIcon::validated(receipt, icon)
    }

    /// Existing IO worker only. Restoring a description neither stages new
    /// bytes nor trusts its digest: the store verifies the original exact
    /// inode/content receipt, and the shared decoder validates the whole PNG.
    pub(super) fn restore_icon(
        &self,
        receipt: &IconReceipt,
        cancellation: &Cancellation,
    ) -> Result<StagedIcon, Failure> {
        cancellation.check()?;
        let bytes = self.store.read_icon(receipt).map_err(|_| Failure::Store)?;
        cancellation.check()?;
        let icon = icon::validate_png(&bytes).map_err(|_| Failure::InvalidInput)?;
        cancellation.check()?;
        StagedIcon::validated(receipt.clone(), icon)
    }

    pub(super) fn publish(
        &self,
        input: Publication,
        clock: &mut impl FnMut() -> Option<u64>,
    ) -> Result<MutationReceipt, Failure> {
        let cancellation = input.preparation.cancellation.clone();
        let prepared = prepare(input.preparation, clock)?;
        if prepared.admitted.caller != input.approval.caller {
            return Err(Failure::SourceChanged);
        }
        if input.entry.kind() != BlobKind::DesktopEntry {
            return Err(Failure::InvalidInput);
        }
        let selector = Selector::for_caller(&prepared.admitted.caller, &input.desktop_file_id)
            .map_err(|_| Failure::InvalidInput)?;
        let command = invocation::command(
            &self.paths.account_launcher,
            &self.paths.publication,
            &selector,
        )
        .map_err(|_| Failure::InvalidInput)?;
        input
            .namespace
            .verify_owned(
                &self.store,
                selector.as_id(),
                input.expected_revision.as_ref(),
            )
            .map_err(|_| Failure::Store)?;
        cancellation.check()?;
        let entry = input.entry.bytes().map_err(|_| Failure::Cancelled)?;
        let caller = &prepared.admitted.caller;
        publication::publish(
            &self.store,
            PublishRequest {
                caller,
                approval: input.approval,
                desktop_file_id: &input.desktop_file_id,
                desktop_entry: entry,
                icon_receipt: &input.icon,
                expected_revision: input.expected_revision.as_ref(),
            },
            |entry, approval| {
                // Recheck cancellation after publication's bounded icon decode.
                cancellation
                    .check()
                    .map_err(|_| publication::PolicyRefusal::Denied)?;
                let now = clock().ok_or(publication::PolicyRefusal::SourceChanged)?;
                if now < prepared.validated_at_micros
                    || prepared
                        .source
                        .receipt()
                        .is_some_and(|receipt| receipt.expires_monotonic_micros <= now)
                {
                    return Err(publication::PolicyRefusal::SourceChanged);
                }
                dynamic_launcher_recipe::bind(&prepared.source, approval, entry, &command)
            },
        )
        .map_err(Failure::Publication)
    }

    /// Public Install has no replacement revision arg: resolve it only from this exact owned
    /// identity under store checks and re-compare in the final transaction. Catalog occupancy
    /// grants no replacement authority; prepared/removed receipts need explicit recovery.
    pub(super) fn install(
        &self,
        mut input: Publication,
        clock: &mut impl FnMut() -> Option<u64>,
    ) -> Result<MutationReceipt, Failure> {
        input.preparation.cancellation.check()?;
        let selector = Selector::for_caller(&input.approval.caller, &input.desktop_file_id)
            .map_err(|_| Failure::InvalidInput)?;
        input.expected_revision = match publication::read_selected(&self.store, &selector) {
            Ok(owned) if owned.bundle.phase == crate::dynamic_launcher::store::Phase::Published => {
                Some(owned.bundle.revision)
            }
            Err(publication::Failure::Store(
                crate::dynamic_launcher::store::StoreError::NotFound,
            )) => None,
            Err(error) => return Err(Failure::Publication(error)),
            Ok(_) => return Err(Failure::Store),
        };
        self.publish(input, clock)
    }
}

#[cfg(test)]
#[path = "dynamic_launcher_worker_tests.rs"]
mod tests;
