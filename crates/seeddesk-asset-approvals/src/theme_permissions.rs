//! Decisions made on a trusted surface. The caller obtains the current
//! request independently from the verified source. Never use the copy in
//! this file to decide what a theme asks for or where it came from.

use crate::{
    approvals::{read_bounded, ApprovalsError, MAX_APPROVALS_BYTES},
    capabilities::{ThemePermission, ThemePermissions},
    is_valid_commit,
    theme_modules::is_module_digest,
    RepositoryName,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};

pub const UNDER_HOME: &str = ".config/seeddesk/theme-permissions.json";
const SCHEMA: u32 = 1;

pub fn valid_theme_id(id: &str) -> bool {
    id.len() <= 64
        && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A preview belongs to the conversation that supplied its exact tree.
/// External packages additionally need the matching repository approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThemeSource {
    /// Read old schema-1 files so repository decisions survive an upgrade.
    /// Dropped on read, never offered or written again.
    BuiltIn { sha256: String },
    CoDev {
        repository: RepositoryName,
        commit: String,
        sha256: String,
    },
    External {
        repository: RepositoryName,
        commit: String,
        sha256: String,
        approved_unix_ms: u64,
    },
    Preview {
        repository: RepositoryName,
        commit: String,
        sha256: String,
        owner: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeRequest {
    pub id: String,
    pub source: ThemeSource,
    pub permissions: ThemePermissions,
}

/// Chosen from the current listing and preview catalogue by the reader.
/// A preview never borrows the approval of an installed commit.
pub enum PackageOrigin<'a> {
    CoDev,
    External {
        listed_commit: &'a str,
        approvals: &'a crate::Approvals,
    },
    Preview {
        owner: &'a str,
    },
}

/// Build the same identity for review and rendering. The caller supplies
/// the declaration from the current catalogue, never from the grant file.
pub fn package_request(
    repository: RepositoryName,
    id: &str,
    commit: &str,
    sha256: &str,
    permissions: ThemePermissions,
    origin: PackageOrigin<'_>,
) -> Option<ThemeRequest> {
    let source = match origin {
        PackageOrigin::CoDev => ThemeSource::CoDev {
            repository,
            commit: commit.into(),
            sha256: sha256.into(),
        },
        PackageOrigin::External {
            listed_commit,
            approvals,
        } => {
            let approved = approvals.repository(&repository)?;
            if listed_commit != commit || approved.commit != commit || !approved.themes.contains(id)
            {
                return None;
            }
            ThemeSource::External {
                repository,
                commit: commit.into(),
                sha256: sha256.into(),
                approved_unix_ms: approved.approved_unix_ms,
            }
        }
        PackageOrigin::Preview { owner } => ThemeSource::Preview {
            repository,
            commit: commit.into(),
            sha256: sha256.into(),
            owner: owner.into(),
        },
    };
    let request = ThemeRequest {
        id: id.into(),
        source,
        permissions,
    };
    request.valid().then_some(request)
}

impl ThemeRequest {
    /// Replace an earlier decision for the same installed package, even on
    /// a change of trust. A preview never replaces an installation.
    fn slot(&self) -> (&str, Option<&RepositoryName>, bool) {
        let (repository, preview) = match &self.source {
            ThemeSource::BuiltIn { .. } => (None, false),
            ThemeSource::CoDev { repository, .. } | ThemeSource::External { repository, .. } => {
                (Some(repository), false)
            }
            ThemeSource::Preview { repository, .. } => (Some(repository), true),
        };
        (&self.id, repository, preview)
    }

    fn valid(&self) -> bool {
        valid_theme_id(&self.id)
            && !self.permissions.0.is_empty()
            && match &self.source {
                ThemeSource::BuiltIn { sha256 } => {
                    self.id != "original" && is_module_digest(sha256)
                }
                ThemeSource::CoDev { commit, sha256, .. }
                | ThemeSource::External { commit, sha256, .. } => {
                    is_valid_commit(commit) && is_module_digest(sha256)
                }
                ThemeSource::Preview {
                    commit,
                    owner,
                    sha256,
                    ..
                } => {
                    is_valid_commit(commit)
                        && is_module_digest(sha256)
                        && owner.len() == 32
                        && owner
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                }
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeDecision {
    pub request: ThemeRequest,
    pub granted: ThemePermissions,
}

impl ThemeDecision {
    fn validate(&self) -> Result<(), ApprovalsError> {
        if !self.request.valid() || !self.granted.0.is_subset(&self.request.permissions.0) {
            return Err(ApprovalsError::Invalid(
                "The theme or its requested permissions do not match the decision.".into(),
            ));
        }
        Ok(())
    }
}

/// Compare the whole snapshot before writing. The revision detects a
/// grant followed by a withdrawal even when the choices now look alike.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct ThemeGrants {
    revision: u64,
    decisions: Vec<ThemeDecision>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    revision: u64,
    decisions: Vec<ThemeDecision>,
}

impl ThemeGrants {
    /// Binds an action to the choices on screen even across an intervening
    /// change and reversal.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// None means the person has yet to decide about this exact request.
    /// An empty answer remembers a refusal without prompting on every use.
    #[must_use]
    pub fn decision(&self, request: &ThemeRequest) -> Option<&ThemePermissions> {
        self.decisions
            .iter()
            .find(|item| item.request == *request)
            .map(|item| &item.granted)
    }

    #[must_use]
    pub fn allows(&self, request: &ThemeRequest, permission: ThemePermission) -> bool {
        self.decision(request)
            .is_some_and(|choices| choices.0.contains(&permission))
    }

    /// Saved decisions for the rights manager, including ones to withdraw
    /// when the source of the package is no longer available.
    pub fn decisions(&self) -> &[ThemeDecision] {
        &self.decisions
    }

    fn advance(&mut self) -> Result<(), ApprovalsError> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| ApprovalsError::Invalid("The theme decision counter is full.".into()))?;
        Ok(())
    }

    /// Removing a repository or changing its trust also retires its previews.
    pub fn forget_repository(&mut self, name: &RepositoryName) -> Result<bool, ApprovalsError> {
        let belongs = |item: &ThemeDecision| item.request.slot().1 == Some(name);
        if !self.decisions.iter().any(belongs) {
            return Ok(false);
        }
        self.advance()?;
        self.decisions.retain(|item| !belongs(item));
        Ok(true)
    }

    pub fn replace(&mut self, decision: ThemeDecision) -> Result<(), ApprovalsError> {
        if matches!(decision.request.source, ThemeSource::BuiltIn { .. }) {
            return Err(ApprovalsError::Invalid(
                "Only repository themes accept decisions.".into(),
            ));
        }
        decision.validate()?;
        if self.decision(&decision.request) == Some(&decision.granted) {
            return Ok(());
        }
        self.advance()?;
        if let Some(slot) = self
            .decisions
            .iter_mut()
            .find(|item| item.request.slot() == decision.request.slot())
        {
            *slot = decision;
        } else {
            self.decisions.push(decision);
        }
        Ok(())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, ApprovalsError> {
        let mut bytes = serde_json::to_vec(&Document {
            schema: SCHEMA,
            revision: self.revision,
            decisions: self.decisions.clone(),
        })
        .expect("theme decisions contain plain data");
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_APPROVALS_BYTES {
            return Err(ApprovalsError::TooLarge);
        }
        Ok(bytes)
    }
}

pub fn read_under_home(home: &Path) -> Result<ThemeGrants, ApprovalsError> {
    match read_bounded(&home.join(UNDER_HOME))? {
        Some(bytes) => parse(&bytes),
        None => Ok(ThemeGrants::default()),
    }
}

pub fn parse(bytes: &[u8]) -> Result<ThemeGrants, ApprovalsError> {
    if bytes.len() as u64 > MAX_APPROVALS_BYTES {
        return Err(ApprovalsError::TooLarge);
    }
    let doc: Document =
        serde_json::from_slice(bytes).map_err(|err| ApprovalsError::Malformed(err.to_string()))?;
    if doc.schema > SCHEMA {
        return Err(ApprovalsError::NewerSchema(doc.schema));
    }
    if doc.schema != SCHEMA {
        return Err(ApprovalsError::Invalid(
            "Unknown theme permissions format.".into(),
        ));
    }
    let mut slots = BTreeSet::new();
    for item in &doc.decisions {
        item.validate()?;
        if !slots.insert(item.request.slot()) {
            return Err(ApprovalsError::Invalid(
                "Two decisions name the same theme.".into(),
            ));
        }
    }
    Ok(ThemeGrants {
        revision: doc.revision,
        decisions: doc
            .decisions
            .into_iter()
            .filter(|item| !matches!(item.request.source, ThemeSource::BuiltIn { .. }))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::ThemePermission::{DrawOverlay, ReadPointer, ReadScreen, RunModule};

    fn request(source: ThemeSource) -> ThemeRequest {
        ThemeRequest {
            source,
            id: "paper".into(),
            permissions: ThemePermissions(BTreeSet::from([ReadPointer, ReadScreen])),
        }
    }

    fn pointer(request: &ThemeRequest) -> ThemeDecision {
        ThemeDecision {
            request: request.clone(),
            granted: ThemePermissions(BTreeSet::from([ReadPointer])),
        }
    }

    #[test]
    fn a_theme_decision_matches_only_its_exact_source_and_requested_set() {
        let repository = RepositoryName::parse("tools").unwrap();
        let commit = "a".repeat(40);
        let installed = request(ThemeSource::External {
            repository: repository.clone(),
            commit: commit.clone(),
            sha256: "d".repeat(64),
            approved_unix_ms: 7,
        });
        let mut grants = ThemeGrants::default();
        assert_eq!(grants.decision(&installed), None);
        grants.replace(pointer(&installed)).unwrap();
        let mut grants = parse(&grants.to_bytes().unwrap()).unwrap();
        assert!(grants.allows(&installed, ReadPointer));
        for denied in [ReadScreen, RunModule, DrawOverlay] {
            assert!(!grants.allows(&installed, denied));
        }
        let mut changed = installed.clone();
        changed.permissions.0.insert(DrawOverlay);
        assert_eq!(grants.decision(&changed), None);
        changed = installed.clone();
        changed.id = "ink".into();
        assert_eq!(grants.decision(&changed), None);
        changed = installed.clone();
        if let ThemeSource::External { sha256, .. } = &mut changed.source {
            *sha256 = "e".repeat(64);
        }
        assert_eq!(grants.decision(&changed), None);
        let external = |name: &str, tree: &str, moment| {
            request(ThemeSource::External {
                repository: RepositoryName::parse(name).unwrap(),
                commit: tree.into(),
                sha256: "d".repeat(64),
                approved_unix_ms: moment,
            })
        };
        for other in [
            external("other", &commit, 7),
            external("tools", &"b".repeat(40), 7),
            external("tools", &commit, 8),
            request(ThemeSource::CoDev {
                repository: repository.clone(),
                commit: commit.clone(),
                sha256: "d".repeat(64),
            }),
            request(ThemeSource::BuiltIn {
                sha256: "1".repeat(64),
            }),
        ] {
            assert_eq!(grants.decision(&other), None);
        }
        let preview = |owner: char| {
            request(ThemeSource::Preview {
                repository: repository.clone(),
                commit: commit.clone(),
                sha256: "d".repeat(64),
                owner: owner.to_string().repeat(32),
            })
        };
        assert_eq!(grants.decision(&preview('a')), None);
        grants.replace(pointer(&preview('a'))).unwrap();
        assert_eq!(grants.decision(&preview('b')), None);
        let next = external("tools", &commit, 8);
        grants
            .replace(ThemeDecision {
                request: next.clone(),
                granted: ThemePermissions::default(),
            })
            .unwrap();
        assert_eq!(grants.decision(&next), Some(&ThemePermissions::default()));
        assert_eq!(grants.decision(&installed), None);
        assert!(grants.allows(&preview('a'), ReadPointer));
        assert!(grants.forget_repository(&repository).unwrap());
        assert!(grants.decisions().is_empty());
    }

    #[test]
    fn theme_permissions_reject_a_bad_or_ambiguous_record_as_a_whole() {
        let mut grants = ThemeGrants::default();
        let installed = |digit: char| {
            request(ThemeSource::CoDev {
                repository: RepositoryName::parse("tools").unwrap(),
                commit: "a".repeat(40),
                sha256: digit.to_string().repeat(64),
            })
        };
        let original = installed('1');
        grants.replace(pointer(&original)).unwrap();
        assert!(!grants.allows(&installed('2'), ReadPointer));
        let bytes = grants.to_bytes().unwrap();
        let legacy = request(ThemeSource::BuiltIn {
            sha256: "1".repeat(64),
        });
        assert!(grants.replace(pointer(&legacy)).is_err());
        let mut old: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        old["decisions"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(pointer(&legacy)).unwrap());
        let migrated = parse(&serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(migrated, grants);
        assert_eq!(migrated.to_bytes().unwrap(), bytes);
        assert!(!migrated.allows(&legacy, ReadPointer));
        old["decisions"][1]["request"]["id"] = serde_json::json!("original");
        assert!(parse(&serde_json::to_vec(&old).unwrap()).is_err());
        let mut broadened = pointer(&original);
        broadened.granted.0.insert(RunModule);
        assert!(grants.replace(broadened).is_err());
        assert_eq!(grants.to_bytes().unwrap(), bytes);
        let mut document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for bad in [
            serde_json::json!(["read_screen", "read_screen"]),
            serde_json::json!(["run_module"]),
            serde_json::json!(["grant_everything"]),
            serde_json::json!(true),
        ] {
            let mut changed = document.clone();
            changed["decisions"][0]["granted"] = bad;
            assert!(parse(&serde_json::to_vec(&changed).unwrap()).is_err());
        }
        for (from, to) in [
            ("paper", "../ink"),
            ("1111", "abcdz"),
            ("\"schema\":1", "\"schema\":2"),
            ("\"schema\":1", "\"schema\":1,\"extra\":true"),
        ] {
            let bad = std::str::from_utf8(&bytes).unwrap().replace(from, to);
            assert!(parse(bad.as_bytes()).is_err(), "{from} -> {to}");
        }
        let duplicate = document["decisions"][0].clone();
        document["decisions"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(parse(&serde_json::to_vec(&document).unwrap()).is_err());
        assert!(matches!(
            parse(&vec![0; MAX_APPROVALS_BYTES as usize + 1]),
            Err(ApprovalsError::TooLarge)
        ));
    }
}
