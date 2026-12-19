//! Decodes and validates historical dependency approval cards; `DependencyApprovalLists` tracks
//! which Merge Manager approval lists exist so previews never run releases awaiting approval.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Filename for approved young releases; must match the Merge Manager constant enforced by
/// `tests/vm/test_dependency_security.py`.
pub const YOUNG_RELEASE_APPROVALS_FILE: &str = "young-release-approvals.csv";
/// The Merge Manager's list of not-established crates the person approved,
/// held equal to the Merge Manager's copy as [`YOUNG_RELEASE_APPROVALS_FILE`] is.
pub const UNESTABLISHED_CRATE_APPROVALS_FILE: &str = "unestablished-crate-approvals.csv";

/// Must match scripts/dependency_security.py (enforced by tests/vm/test_dependency_security.py).
pub const FRESHNESS_EXCEPTIONS_OPENING_LINE: &str =
    "FRESHNESS_EXCEPTIONS: tuple[FreshnessException, ...] = (";

/// Tracks which Merge Manager approval lists exist so previews block unapproved releases
/// (unreadable lists fail closed as present); absent lists defer to the repository's declaration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DependencyApprovalLists {
    pub young_releases: bool,
    pub unestablished_crates: bool,
}

impl DependencyApprovalLists {
    pub fn any(self) -> bool {
        self.young_releases || self.unestablished_crates
    }

    /// Reads this account's approval lists without creating files; tests read `HeldApprovalLists`'s
    /// override (both absent by default).
    pub fn of_this_account() -> Self {
        #[cfg(any(test, feature = "test-support"))]
        {
            APPROVAL_LISTS_OVERRIDE.get()
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            match seeddesk_core::sandbox::dependency_approvals_path() {
                Ok(directory) => Self::in_directory(&directory),
                // The Merge Manager cannot read a list it cannot find either,
                // and refuses then.
                Err(_) => Self {
                    young_releases: true,
                    unestablished_crates: true,
                },
            }
        }
    }

    /// The lists `directory` holds: a list is absent only when the system
    /// says it does not exist.
    pub fn in_directory(directory: &Path) -> Self {
        let present = |name: &str| match std::fs::symlink_metadata(directory.join(name)) {
            Ok(_) => true,
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        };
        Self {
            young_releases: present(YOUNG_RELEASE_APPROVALS_FILE),
            unestablished_crates: present(UNESTABLISHED_CRATE_APPROVALS_FILE),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static APPROVAL_LISTS_OVERRIDE: std::cell::Cell<DependencyApprovalLists> =
        const {
            std::cell::Cell::new(DependencyApprovalLists {
                young_releases: false,
                unestablished_crates: false,
            })
        };
}

/// Thread-local override; does not affect the mutator-workspace-observation host thread.
#[cfg(any(test, feature = "test-support"))]
pub struct HeldApprovalLists {
    earlier: DependencyApprovalLists,
    _this_thread: std::marker::PhantomData<*const ()>,
}

#[cfg(any(test, feature = "test-support"))]
impl HeldApprovalLists {
    pub fn new(lists: DependencyApprovalLists) -> Self {
        Self {
            earlier: APPROVAL_LISTS_OVERRIDE.replace(lists),
            _this_thread: std::marker::PhantomData,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for HeldApprovalLists {
    fn drop(&mut self) {
        APPROVAL_LISTS_OVERRIDE.set(self.earlier);
    }
}

pub const ACCEPT: &str = "Approve this exact release";

/// The criterion approving one release younger than the 30-day release-age
/// rule in historical saved question cards.
pub const FRESHNESS_EXCEPTION: &str = "freshness-exception";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub name: String,
    pub version: String,
    pub checksum: String,
    pub criteria: String,
    pub reason: String,
}

impl Release {
    fn freshness(&self) -> bool {
        self.criteria == FRESHNESS_EXCEPTION
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.is_empty()
                && self.name.len() <= 128
                && self
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                && self.name.as_bytes()[0].is_ascii_alphanumeric(),
            "Name the exact crates.io crate or native source"
        );
        // Must match crate_standing.py RELEASE_VERSION parsing.
        let mut version = self.version.splitn(2, ['-', '+']);
        let core = version.next().unwrap_or_default();
        let valid_suffix = version.next().is_none_or(|suffix| {
            suffix.split('+').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            })
        });
        let components = core.split('.').collect::<Vec<_>>();
        let numeric = components
            .iter()
            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()));
        // Must match crate_standing.py NATIVE_RELEASE_VERSION.
        let native = self.freshness() && numeric && core.len() == self.version.len();
        ensure!(
            numeric
                && (components.len() == 3 || native)
                && self.version.len() <= 128
                && valid_suffix,
            "Name an exact release version, without a range"
        );
        ensure!(
            self.checksum.len() == 64
                && self
                    .checksum
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Give the release archive's lowercase SHA-256 checksum"
        );
        ensure!(
            matches!(
                self.criteria.as_str(),
                "safe-to-run" | "safe-to-deploy" | FRESHNESS_EXCEPTION
            ),
            "Choose safe-to-run, safe-to-deploy or freshness-exception"
        );
        ensure!(!self.reason.trim().is_empty() && self.reason.len() <= 3000,
            "Describe the completed code review and why this exact release is needed in at most 3000 bytes");
        Ok(())
    }

    pub fn question(&self) -> String {
        if self.freshness() {
            return format!("Use {} {} before it is 30 days old?\n\nSeedDesk waits 30 days before it uses a new release. This lets only this exact release, with this exact archive, be used sooner, and only while the freshness exception list names it too. Withdrawal, checksum and security checks still apply.\n\nArchive SHA-256: {}\n\nWhy this release is needed now:\n{}\n\nA later release needs its own approval.", self.name, self.version, self.checksum, self.reason);
        }
        format!("Approve {} {} for SeedDesk?\n\nThis permits only this exact crate archive as an exception to the established-crate rule. Release age, withdrawal and security checks still apply.\n\nArchive SHA-256: {}\nReview criterion: {}\n\nReview and reason:\n{}\n\nAn audit declaration is still required in the owning repository. A later release needs its own approval.", self.name, self.version, self.checksum, self.criteria, self.reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_absent_only_when_it_does_not_exist() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            DependencyApprovalLists::in_directory(directory.path()),
            DependencyApprovalLists::default()
        );
        seeddesk_atomic_file::write(directory.path().join(YOUNG_RELEASE_APPROVALS_FILE), "")
            .unwrap();
        assert_eq!(
            DependencyApprovalLists::in_directory(directory.path()),
            DependencyApprovalLists {
                young_releases: true,
                unestablished_crates: false,
            }
        );
        // Whatever stands under the name is the Merge Manager's to refuse.
        std::os::unix::fs::symlink(
            "missing-target",
            directory.path().join(UNESTABLISHED_CRATE_APPROVALS_FILE),
        )
        .unwrap();
        assert!(DependencyApprovalLists::in_directory(directory.path()).unestablished_crates);
        // A directory that cannot be examined is no proof of absence.
        let missing_parent = directory.path().join(YOUNG_RELEASE_APPROVALS_FILE);
        assert_eq!(
            DependencyApprovalLists::in_directory(&missing_parent),
            DependencyApprovalLists {
                young_releases: true,
                unestablished_crates: true,
            }
        );
    }

    #[test]
    fn the_override_holds_only_while_held() {
        assert_eq!(
            DependencyApprovalLists::of_this_account(),
            DependencyApprovalLists::default()
        );
        let young = DependencyApprovalLists {
            young_releases: true,
            unestablished_crates: false,
        };
        {
            let _held = HeldApprovalLists::new(young);
            assert_eq!(DependencyApprovalLists::of_this_account(), young);
            {
                let _inner = HeldApprovalLists::new(DependencyApprovalLists::default());
                assert!(!DependencyApprovalLists::of_this_account().any());
            }
            assert_eq!(DependencyApprovalLists::of_this_account(), young);
        }
        assert!(!DependencyApprovalLists::of_this_account().any());
    }

    #[test]
    fn malformed_versions_fail_validation_for_saved_cards() {
        for version in [
            "1.2.3+",
            "1.2.3++foo",
            "1.2.3+foo+",
            "1.2.3+foo++bar",
            "1.2.3-",
            "1.2.3-rc.1+",
            "1.2",
            "1.2.3.*",
            "1.2.3+föö",
            ">=1.2.3",
        ] {
            let release = Release {
                name: "alpha".into(),
                version: version.into(),
                checksum: "a".repeat(64),
                criteria: "safe-to-run".into(),
                reason: "Reviewed exact fixture material.".into(),
            };
            assert!(release.validate().is_err(), "{version}");
            assert!(
                crate::questions::QuestionCard::asked_for_dependency(release.clone()).is_err(),
                "{version}"
            );
        }
    }

    #[test]
    fn release_prerelease_and_build_versions_validate() {
        for version in [
            "1.2.3",
            "1.2.3-rc.1",
            "1.2.3+build.7",
            "1.2.3-rc.1+build.7",
            "1.2.3-nightly-1+git.abc123",
        ] {
            let release = Release {
                name: "alpha".into(),
                version: version.into(),
                checksum: "a".repeat(64),
                criteria: "safe-to-run".into(),
                reason: "Reviewed exact fixture material.".into(),
            };
            let card =
                crate::questions::QuestionCard::asked_for_dependency(release.clone()).unwrap();
            assert!(card.validate().is_ok());
        }
    }

    #[test]
    fn freshness_exception_native_and_crate_versions_validate_exact_texts() {
        for (name, version) in [
            ("url", "2.5.9"),
            ("xwayland", "24.1.15"),
            ("xorgproto", "2026.1"),
        ] {
            let release = Release {
                name: name.into(),
                version: version.into(),
                checksum: "e".repeat(64),
                criteria: FRESHNESS_EXCEPTION.into(),
                reason: "Fixes an advisory naming the pinned release.".into(),
            };
            let card =
                crate::questions::QuestionCard::asked_for_dependency(release.clone()).unwrap();
            assert!(card.questions[0]
                .text
                .starts_with(&format!("Use {name} {version} before it is 30 days old?")));
            assert!(card.validate().is_ok());
        }
        // A two-part version names a native source only; an audit card still
        // needs a crate's three-part version.
        let audit = Release {
            name: "xorgproto".into(),
            version: "2026.1".into(),
            checksum: "e".repeat(64),
            criteria: "safe-to-run".into(),
            reason: "Reviewed exact fixture material.".into(),
        };
        assert!(audit.validate().is_err());
        for version in ["2026.1-rc1", "2026..1", ">=2026.1"] {
            let young = Release {
                version: version.into(),
                criteria: FRESHNESS_EXCEPTION.into(),
                ..audit.clone()
            };
            assert!(young.validate().is_err(), "{version}");
        }
    }

    #[test]
    fn old_saved_question_book_with_dependency_cards_still_loads() {
        let (_temp, store) = crate::tests_prelude::test_chat_store();
        let identity = "c".repeat(32);

        let audit_release = Release {
            name: "appendlist".into(),
            version: "1.4.0".into(),
            checksum: "a".repeat(64),
            criteria: "safe-to-run".into(),
            reason: "Reviewed exact archive material.".into(),
        };
        let freshness_release = Release {
            name: "pin-project-lite".into(),
            version: "0.2.19".into(),
            checksum: "b".repeat(64),
            criteria: FRESHNESS_EXCEPTION.into(),
            reason: "Fixes withdrawn release.".into(),
        };
        let mut audit_card =
            crate::questions::QuestionCard::asked_for_dependency(audit_release.clone()).unwrap();
        audit_card.state = crate::questions::QuestionState::Answered;
        audit_card.reply = Some(vec![ACCEPT.into()]);
        let freshness_card =
            crate::questions::QuestionCard::asked_for_dependency(freshness_release.clone())
                .unwrap();

        let bytes = crate::encode_content_json(&vec![audit_card, freshness_card]).unwrap();
        store
            .replace_sidecar(
                &store.directory.join(format!("{identity}.questions")),
                &bytes,
            )
            .unwrap();

        let loaded = crate::questions::QuestionBook::open(&store, &identity).unwrap();
        assert_eq!(loaded.cards.len(), 2);
        assert_eq!(loaded.cards[0].dependency_approval, Some(audit_release));
        assert_eq!(loaded.cards[0].reply, Some(vec![ACCEPT.into()]));
        assert_eq!(loaded.cards[1].dependency_approval, Some(freshness_release));
        assert_eq!(loaded.cards[1].questions[0].options[0].label, ACCEPT);
    }
}
