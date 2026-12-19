use super::*;
use crate::{ChatSpend, ChatSpendRecord};
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpendAvailability {
    #[default]
    Readable,
    Unreadable {
        reason: String,
    },
}

impl SpendAvailability {
    pub fn unreadable(&self) -> bool {
        matches!(self, Self::Unreadable { .. })
    }
    pub fn label(&self, spend: &ChatSpend) -> Option<String> {
        if self.unreadable() {
            Some("unreadable".to_owned())
        } else {
            spend.label()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChatSpendRead {
    Missing,
    Loaded(ChatSpend),
    Unreadable(String),
}

impl ChatSpendRead {
    #[cfg(any(test, feature = "test-support"))]
    pub fn loaded_or_missing(self) -> ChatSpend {
        match self {
            Self::Missing => ChatSpend::default(),
            Self::Loaded(spend) => spend,
            Self::Unreadable(reason) => panic!("recorded cost is unreadable: {reason}"),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn loaded(self) -> ChatSpend {
        let Self::Loaded(spend) = self else {
            panic!("expected a readable recorded cost, got {self:?}")
        };
        spend
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSpendBaseline {
    pub thread: String,
    pub total_usd: f64,
}

pub type ProviderSpendBaselines = std::collections::BTreeMap<String, ProviderSpendBaseline>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpendContribution {
    baseline: ChatSpend,
    current: ChatSpend,
}

/// A rejected historic record is never changed. This separate v3 record
/// holds its known baseline and only the additional charges, not a guess at
/// the unreadable historic amount. Old builds ignore its distinct name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpendRecovery {
    schema: u32,
    baseline: ChatSpend,
    fresh: ChatSpend,
    /// Persisted before updating historic file so crash replay sets this exact total without
    /// double-counting fresh.
    merged: Option<ChatSpend>,
    /// Only the charging host writes this cursor. The baseline belongs to
    /// that figure, so an absorbed historic total can never become fresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contribution: Option<SpendContribution>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    provider_baselines: ProviderSpendBaselines,
}

impl SpendRecovery {
    fn contribute(&mut self, current: &ChatSpend, persisted: &ChatSpend) {
        let cursor = self
            .contribution
            .as_ref()
            .filter(|cursor| cursor.baseline == *persisted)
            .map(|cursor| cursor.current.clone())
            .unwrap_or_else(|| persisted.clone());
        let delta = current.difference(&cursor);
        if delta.recorded() {
            self.fresh.add(&delta);
            self.contribution = Some(SpendContribution {
                baseline: persisted.clone(),
                current: current.clone(),
            });
            self.schema = 3;
        }
        self.baseline.absorb(&current.difference(&self.fresh));
    }
}

#[derive(Clone, Debug)]
pub struct SpendObservation {
    pub spend: ChatSpend,
    pub persisted: ChatSpend,
    pub availability: SpendAvailability,
    pub provider_baselines: ProviderSpendBaselines,
}

pub fn available_spend_total_label(spend: &ChatSpend, unreadable: usize) -> String {
    let known = spend.label().unwrap_or_else(|| "$0.00".to_owned());
    if unreadable == 0 {
        known
    } else {
        format!("{known} known; {unreadable} unreadable")
    }
}

fn open_spend(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
}

fn read_bytes(file: File, maximum: u64) -> Result<Vec<u8>> {
    let metadata = file.metadata().context("read cost record metadata")?;
    ensure!(metadata.is_file(), "the cost record is not a regular file");
    ensure!(
        metadata.uid() == unsafe { libc::geteuid() },
        "the cost record belongs to another account"
    );
    ensure!(
        metadata.len() <= maximum,
        "the cost record exceeds its safety bound"
    );
    let mut bytes = Vec::new();
    file.take(maximum + 1)
        .read_to_end(&mut bytes)
        .context("read cost record")?;
    ensure!(
        bytes.len() as u64 <= maximum,
        "the cost record exceeds its safety bound"
    );
    Ok(bytes)
}

impl ChatStore {
    pub fn spend_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_SPEND_SUFFIX}"))
    }

    pub fn spend_recovery_path(&self, identity: &str) -> PathBuf {
        self.directory.join(format!("{identity}.spend-recovery"))
    }

    pub fn read_chat_spend(&self, identity: &str) -> ChatSpendRead {
        self.read_chat_spend_with(identity, open_spend)
    }

    /// The reader seam injects access failure without depending on this
    /// machine's account or permission semantics. Validation is shared.
    pub fn read_chat_spend_with(
        &self,
        identity: &str,
        open: impl FnOnce(&Path) -> io::Result<File>,
    ) -> ChatSpendRead {
        let file = match open(&self.spend_path(identity)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return ChatSpendRead::Missing,
            Err(error) => return ChatSpendRead::Unreadable(error.to_string()),
        };
        let parsed = (|| -> Result<ChatSpend> {
            let bytes = read_bytes(file, MAX_CHAT_SPEND_FILE_BYTES)?;
            let mut record: ChatSpendRecord =
                serde_json::from_slice(&bytes).context("parse cost record")?;
            ensure!(
                record.schema == CHAT_SIDECAR_SCHEMA,
                "cost record uses unsupported format {}",
                record.schema
            );
            record.spend.sanitize();
            Ok(record.spend)
        })();
        match parsed {
            Ok(spend) => ChatSpendRead::Loaded(spend),
            Err(error) => ChatSpendRead::Unreadable(format!("{error:#}")),
        }
    }

    fn read_spend_recovery(&self, identity: &str) -> Result<Option<SpendRecovery>> {
        let file = match open_spend(&self.spend_recovery_path(identity)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("open fresh cost recovery record"),
        };
        let mut record: SpendRecovery =
            serde_json::from_slice(&read_bytes(file, MAX_CHAT_SPEND_FILE_BYTES * 5 + 4096)?)
                .context("parse fresh cost recovery record")?;
        ensure!(
            record.schema == 3,
            "fresh cost recovery record uses unsupported format {}",
            record.schema
        );
        record.baseline.sanitize();
        record.fresh.sanitize();
        if let Some(cursor) = record.contribution.as_mut() {
            cursor.baseline.sanitize();
            cursor.current.sanitize();
        }
        if let Some(merged) = record.merged.as_mut() {
            merged.sanitize();
        }
        record.provider_baselines.retain(|model, baseline| {
            !baseline.thread.is_empty()
                && baseline.total_usd.is_finite()
                && baseline.total_usd >= 0.0
                && crate::AgentModel::DURABLE.into_iter().any(|candidate| {
                    candidate.backend() == Some(crate::Backend::Codex)
                        && candidate.context_key() == model
                })
        });
        Ok(Some(record))
    }

    fn write_spend_recovery(&self, identity: &str, record: &SpendRecovery) -> Result<()> {
        self.replace_sidecar(
            &self.spend_recovery_path(identity),
            &serde_json::to_vec(record)?,
        )
    }

    fn replace_spend(&self, identity: &str, spend: &ChatSpend) -> Result<()> {
        let encoded = serde_json::to_vec(&ChatSpendRecord {
            schema: CHAT_SIDECAR_SCHEMA,
            spend: spend.clone(),
        })
        .context("encode chat cost")?;
        self.replace_sidecar(&self.spend_path(identity), &encoded)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn write_chat_spend(&self, identity: &str, spend: &ChatSpend) -> Result<()> {
        let _claim =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatSpend)?;
        if let ChatSpendRead::Unreadable(reason) = self.read_chat_spend(identity) {
            anyhow::bail!("recorded cost is unreadable ({reason}); its bytes were preserved");
        }
        self.replace_spend(identity, spend)
    }

    /// Read-only catalog seeding includes the separately retained charges.
    /// Reconciliation and every write remain on the filesystem worker.
    pub fn load_chat_spend(&self, identity: &str) -> SpendObservation {
        match self.read_chat_spend(identity) {
            readable @ (ChatSpendRead::Missing | ChatSpendRead::Loaded(_)) => {
                let mut provider_baselines = ProviderSpendBaselines::default();
                let mut spend = match readable {
                    ChatSpendRead::Loaded(spend) => spend,
                    _ => ChatSpend::default(),
                };
                match self.read_spend_recovery(identity) {
                    Ok(Some(recovery)) => {
                        provider_baselines = recovery.provider_baselines;
                        if let Some(merged) = recovery.merged {
                            spend.absorb(&merged);
                        }
                        spend.add(&recovery.fresh);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        return SpendObservation {
                            persisted: spend.clone(),
                            spend,
                            availability: SpendAvailability::Unreadable {
                                reason: format!("fresh costs could not be read ({error:#})"),
                            },
                            provider_baselines,
                        }
                    }
                }
                SpendObservation {
                    persisted: spend.clone(),
                    spend,
                    availability: SpendAvailability::Readable,
                    provider_baselines,
                }
            }
            ChatSpendRead::Unreadable(mut reason) => {
                let (mut spend, persisted, provider_baselines) = match self
                    .read_spend_recovery(identity)
                {
                    Ok(Some(recovery)) => {
                        let mut known = recovery.baseline.clone();
                        known.add(&recovery.fresh);
                        (known.clone(), known, recovery.provider_baselines)
                    }
                    Ok(None) => (
                        ChatSpend::default(),
                        ChatSpend::default(),
                        ProviderSpendBaselines::default(),
                    ),
                    Err(error) => {
                        reason.push_str(&format!("; fresh costs could not be read ({error:#})"));
                        (
                            ChatSpend::default(),
                            ChatSpend::default(),
                            ProviderSpendBaselines::default(),
                        )
                    }
                };
                spend.sanitize();
                SpendObservation {
                    spend,
                    persisted,
                    availability: SpendAvailability::Unreadable { reason },
                    provider_baselines,
                }
            }
        }
    }

    /// Only the charging host contributes to the serialized two-file recovery.
    /// Windows read load_chat_spend and never submit their merged figures.
    /// Healthy records still incur exactly the usual changed-figure write.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reconcile_chat_spend(
        &self,
        identity: &str,
        current: &ChatSpend,
        persisted: &ChatSpend,
        availability: &SpendAvailability,
    ) -> Result<SpendObservation> {
        self.reconcile_chat_spend_with_provider_baselines(
            identity,
            current,
            persisted,
            availability,
            &ProviderSpendBaselines::default(),
        )
    }

    pub fn reconcile_chat_spend_with_provider_baselines(
        &self,
        identity: &str,
        current: &ChatSpend,
        persisted: &ChatSpend,
        availability: &SpendAvailability,
        provider_baselines: &ProviderSpendBaselines,
    ) -> Result<SpendObservation> {
        // Unchanged healthy polling needs neither a write nor a lock's
        // diagnostic publication. The locked path re-reads before mutation.
        if let ChatSpendRead::Loaded(stored) = self.read_chat_spend(identity) {
            if stored == *current && self.read_spend_recovery(identity)?.is_none() {
                return Ok(SpendObservation {
                    persisted: stored.clone(),
                    spend: stored,
                    availability: SpendAvailability::Readable,
                    provider_baselines: provider_baselines.clone(),
                });
            }
        }
        if !current.recorded()
            && matches!(self.read_chat_spend(identity), ChatSpendRead::Missing)
            && self.read_spend_recovery(identity)?.is_none()
        {
            return Ok(SpendObservation {
                spend: current.clone(),
                persisted: current.clone(),
                availability: SpendAvailability::Readable,
                provider_baselines: provider_baselines.clone(),
            });
        }
        let _claim =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatSpend)?;
        let previous = self.read_spend_recovery(identity)?;
        match self.read_chat_spend(identity) {
            ChatSpendRead::Unreadable(reason) => {
                let mut recovery = previous.clone().unwrap_or(SpendRecovery {
                    schema: 3,
                    baseline: persisted.clone(),
                    fresh: ChatSpend::default(),
                    merged: None,
                    contribution: Some(SpendContribution {
                        baseline: persisted.clone(),
                        current: persisted.clone(),
                    }),
                    provider_baselines: ProviderSpendBaselines::default(),
                });
                recovery.contribute(current, persisted);
                if !provider_baselines.is_empty() {
                    recovery.provider_baselines = provider_baselines.clone();
                }
                if previous.as_ref() != Some(&recovery)
                    && (recovery.fresh.recorded() || !recovery.provider_baselines.is_empty())
                {
                    self.write_spend_recovery(identity, &recovery)?;
                }
                let mut spend = recovery.baseline.clone();
                spend.add(&recovery.fresh);
                spend.absorb(current);
                Ok(SpendObservation {
                    persisted: spend.clone(),
                    spend,
                    availability: SpendAvailability::Unreadable { reason },
                    provider_baselines: recovery.provider_baselines,
                })
            }
            readable => {
                let mut stored = match readable {
                    ChatSpendRead::Loaded(spend) => spend,
                    ChatSpendRead::Missing => ChatSpend::default(),
                    ChatSpendRead::Unreadable(_) => unreachable!(),
                };
                let old_stored = stored.clone();
                let previous = previous.or_else(|| {
                    (availability.unreadable() && current.difference(persisted).recorded()).then(
                        || SpendRecovery {
                            schema: 3,
                            baseline: persisted.clone(),
                            fresh: ChatSpend::default(),
                            merged: None,
                            contribution: Some(SpendContribution {
                                baseline: persisted.clone(),
                                current: persisted.clone(),
                            }),
                            provider_baselines: ProviderSpendBaselines::default(),
                        },
                    )
                });
                if let Some(mut recovery) = previous {
                    recovery.contribute(current, persisted);
                    if !provider_baselines.is_empty() {
                        recovery.provider_baselines = provider_baselines.clone();
                    }
                    if let Some(target) = &recovery.merged {
                        stored.absorb(target);
                    }
                    stored.add(&recovery.fresh);
                    recovery.baseline = stored.clone();
                    recovery.fresh = ChatSpend::default();
                    recovery.merged = Some(stored.clone());
                    self.write_spend_recovery(identity, &recovery)?;
                    // Even an unchanged target may still need its durability
                    // fence after a previous publication returned an error.
                    self.replace_spend(identity, &stored)?;
                    self.remove_sidecar(
                        &self.spend_recovery_path(identity),
                        "reconciled fresh cost record",
                    )?;
                } else {
                    stored.absorb(current);
                    if stored != old_stored {
                        self.replace_spend(identity, &stored)?;
                    }
                }
                Ok(SpendObservation {
                    persisted: stored.clone(),
                    spend: stored,
                    availability: SpendAvailability::Readable,
                    provider_baselines: provider_baselines.clone(),
                })
            }
        }
    }
}
