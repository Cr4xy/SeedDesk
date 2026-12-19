//! One login trial of HEAD's kept runtime, retaining the installed predecessor.
use anyhow::{ensure, Result};
use seeddesk::{
    locations::{self, RuntimeLocations},
    root_work::Status,
};
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
enum Selection {
    Installed(Option<String>),
    Kept,
}
fn select(status: Result<Status>, kept: Option<&str>, installed: &str) -> Selection {
    match status {
        Err(error) => Selection::Installed(Some(format!("Host setup could not be checked: {error:#}. Run sudo make run-fast. The installed build {installed} starts."))),
        Ok(status) if status.due || status.error => Selection::Installed(Some(format!("{} The installed build {installed} starts.", status.reason))),
        Ok(_) if kept.is_some_and(|build| build != installed) => Selection::Kept,
        Ok(_) => Selection::Installed(None),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LoginPinDecision {
    ContinueRefresh,
    SplitBrainNotice(String),
    PinnedLoadedBuild,
}

fn evaluate_login_pin(
    layout: &RuntimeLocations,
    root_state: &seeddesk::saved_builds::CurrentRootState,
) -> LoginPinDecision {
    let suppress = match seeddesk::saved_builds::read_suppress_ready_record(layout) {
        Ok(record) => record,
        Err(error) => {
            return LoginPinDecision::SplitBrainNotice(format!(
                "{} Saved-build split-brain guard {} is unreadable ({error:#}). Automatic login updates are paused until host and runtime state are repaired with sudo make run-fast and make run-fast.",
                seeddesk::saved_builds::SPLIT_BRAIN_PREFIX,
                layout
                    .resolve(locations::SUPPRESS_READY_RECORD_PATH)
                    .display(),
            ));
        }
    };
    let loaded = seeddesk::saved_builds::read_loaded_build(layout)
        .ok()
        .flatten();
    if suppress.is_none() && loaded.is_none() {
        return LoginPinDecision::ContinueRefresh;
    }
    let active_hash =
        match seeddesk::saved_builds::active_user_runtime_hash(layout, suppress.is_some()) {
            Ok(Some(hash)) => hash,
            Ok(None) | Err(_) => {
                if let Some(suppress) = suppress {
                    return LoginPinDecision::SplitBrainNotice(
                        seeddesk::saved_builds::format_split_brain_notice(
                            &suppress.root_state_id,
                            &suppress.previous_root_state_id,
                        ),
                    );
                }
                return LoginPinDecision::ContinueRefresh;
            }
        };
    if let Some(suppress) = suppress {
        if suppress.matches(&active_hash, root_state) {
            return LoginPinDecision::SplitBrainNotice(
                seeddesk::saved_builds::format_split_brain_notice(
                    &suppress.root_state_id,
                    &suppress.previous_root_state_id,
                ),
            );
        }
    }
    if let Some(loaded) = loaded {
        if loaded.matches(&active_hash, root_state) {
            return LoginPinDecision::PinnedLoadedBuild;
        }
    }
    LoginPinDecision::ContinueRefresh
}

struct Trial<T> {
    transaction: Option<T>,
    expected: String,
    previous: String,
}
impl<T> Trial<T> {
    #[cfg(test)]
    fn ready(&mut self, observed: &str) -> Result<()> {
        self.ready_with(observed, |_| {})
    }
    fn ready_with(&mut self, observed: &str, before_release: impl FnOnce(&T)) -> Result<()> {
        if let Some(transaction) = self.transaction.as_ref() {
            ensure!(
                observed == self.expected,
                "the refreshed broker runs {observed}, requested {}",
                self.expected
            );
            before_release(transaction);
            // Only authenticated readiness releases the predecessor transaction.
            self.transaction.take();
        }
        Ok(())
    }
    fn failed(
        &mut self,
        reason: &str,
        restore: impl FnOnce(T) -> Result<()>,
    ) -> Result<Option<String>> {
        let Some(transaction) = self.transaction.take() else {
            return Ok(None);
        };
        restore(transaction)?;
        Ok(Some(format!("The newer SeedDesk build {} failed: {reason}. The installed build {} was restored. Run make run-fast to retry.", self.expected, self.previous)))
    }
}
pub(super) struct Refresh(Trial<crate::launch::account::InstalledAccountRuntime>);
impl Refresh {
    /// No trial: a supervisor taking over a running login installs nothing of
    /// its own, since its predecessor already made the login's choice.
    pub(super) fn idle() -> Self {
        Self(Trial {
            transaction: None,
            expected: String::new(),
            previous: String::new(),
        })
    }
    pub(super) fn prepare(layout: &RuntimeLocations, project: &Path) -> Self {
        let mut trial = Trial {
            transaction: None,
            expected: String::new(),
            previous: String::new(),
        };
        let result = (|| -> Result<()> {
            layout.verify_activation()?;
            let identity = crate::artifacts::probe::current_account_identity()?;
            let probe = crate::artifacts::probe::ArtifactProbeSandbox::new(
                identity.clone(),
                [identity.home.clone()],
            )
            .with_visible_artifacts(layout.resolve(locations::ARTIFACT_DIRECTORY));
            trial.previous = crate::artifacts::probe::generation_build_id(
                &probe,
                &layout.resolve(locations::BROKER_PATH),
                "installed account broker",
            )?;
            let root_state = seeddesk::saved_builds::read_current_root_state();
            match evaluate_login_pin(layout, &root_state) {
                LoginPinDecision::SplitBrainNotice(notice) => {
                    notice_for(layout, &notice);
                    return Ok(());
                }
                LoginPinDecision::PinnedLoadedBuild => {
                    let _ = seeddesk::root_work::publish_login_notice(layout, "");
                    return Ok(());
                }
                LoginPinDecision::ContinueRefresh => {}
            }
            let status = seeddesk::root_work::read_for_login(project);
            // Root work and an unreadable check never cause a build read or copy.
            if let Selection::Installed(Some(notice)) = select(
                status
                    .as_ref()
                    .map(Clone::clone)
                    .map_err(|error| anyhow::anyhow!("{error:#}")),
                None,
                &trial.previous,
            ) {
                notice_for(layout, &notice);
                return Ok(());
            }
            let Some(proof) = crate::restart::account_login_build(project)? else {
                let _ = seeddesk::root_work::publish_login_notice(layout, "");
                return Ok(());
            };
            trial.expected = proof.runtime_head_oid().to_owned();
            match select(status, Some(&trial.expected), &trial.previous) {
                Selection::Installed(_) => {
                    let _ = seeddesk::root_work::publish_login_notice(layout, "");
                    return Ok(());
                }
                Selection::Kept => {}
            }
            let saved_build_meta = seeddesk::saved_builds::SavedBuildMetaInput {
                build_id: trial.expected.clone(),
                commit_subject: crate::restart::commit_subject(project, &trial.expected)
                    .unwrap_or_default(),
                acceptance: if proof.acceptance().is_gated() {
                    seeddesk::saved_builds::Acceptance::Gated
                } else {
                    seeddesk::saved_builds::Acceptance::Ungated
                },
                spoken_login_contracts: None,
            };
            let prepared = crate::launch::account::prepare_open_files(
                &crate::launch::account::runtime_files(proof.artifact_paths()?)?,
                &trial.expected,
                Some(saved_build_meta),
            )?;
            trial.transaction = Some(prepared.commit()?);
            layout.publish_activation()?;
            Ok(())
        })();
        if let Err(error) = result {
            if let Some(mut transaction) = trial.transaction.take() {
                if let Err(rollback) = transaction
                    .rollback()
                    .and_then(|()| layout.publish_activation())
                {
                    eprintln!("seeddesk: login runtime restoration failed: {rollback:#}; run make run-fast");
                }
            }
            // Only republish activation if the installed build matches the verified predecessor.
            if !trial.previous.is_empty()
                && installed_build(layout).is_ok_and(|build| build == trial.previous)
            {
                let _ = layout.publish_activation();
                let _ = crate::launch::account::select_session_program(layout);
            }
            let message = format!("The kept SeedDesk build could not be prepared: {error:#}. The installed build starts. Run make run-fast, or sudo make run-fast if host setup is due.");
            notice_for(layout, &message);
        }
        Self(trial)
    }
    pub(super) fn is_pending(&self) -> bool {
        self.0.transaction.is_some()
    }
    pub(super) fn ready(&mut self, layout: &RuntimeLocations) -> Result<()> {
        if self.is_pending() {
            let observed = crate::generation::protocol::broker_build_identity(layout)?;
            self.0.ready_with(&observed, |_installed| {
                let _ = seeddesk::saved_builds::remove_loaded_build(layout);
                let _ = seeddesk::saved_builds::remove_suppress_ready_record(layout);
                let _ = seeddesk::root_work::publish_login_notice(layout, "");
            })?;
        }
        Ok(())
    }
    pub(super) fn failed(&mut self, layout: &RuntimeLocations, reason: &str) -> Result<bool> {
        let notice = self.0.failed(reason, |mut transaction| {
            transaction.rollback()?;
            crate::launch::account::select_session_program(layout)?;
            layout.publish_activation()
        })?;
        if let Some(notice) = notice {
            notice_for(layout, &notice);
            return Ok(true);
        }
        Ok(false)
    }
}

/// Installs `project` HEAD's kept build speaking one of `needed` when the installed host speaks
/// none of this build's login contract versions. Commits without a trial since the installed build
/// is unusable; caller then runs the new session program in-process.
pub(super) fn install_kept_build_speaking(
    layout: &RuntimeLocations,
    project: &Path,
    needed: &[u32],
) -> Result<()> {
    use anyhow::Context;
    let proof = crate::restart::account_login_build(project)?.context(
        "your SeedDesk checkout has no kept build for its current commit to start instead",
    )?;
    let controller = proof
        .artifact_store_paths()?
        .into_iter()
        .find(|(name, _)| name == seeddesk::canonical_build::KEPT_BUILD_CONTROLLER)
        .map(|(_, path)| path)
        .context("the kept build has no controller")?;
    let identity = crate::artifacts::probe::current_account_identity()?;
    let probe = crate::artifacts::probe::ArtifactProbeSandbox::new(
        identity.clone(),
        [identity.home.clone()],
    )
    .with_visible_artifacts(
        controller
            .parent()
            .context("the kept controller has no directory")?
            .to_path_buf(),
    );
    let answer = crate::artifacts::probe::ArtifactProbe::output(
        &probe,
        &controller,
        super::account::LOGIN_CONTRACTS_ARGUMENT,
        "kept build's login contracts",
        256,
    )
    .context("the kept build cannot say which logins it can start")?;
    ensure!(
        answer
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .any(|version| needed.contains(&version)),
        "your checkout's kept build cannot be started by the installed host part either"
    );
    let saved_build_meta = seeddesk::saved_builds::SavedBuildMetaInput {
        build_id: proof.runtime_head_oid().to_owned(),
        commit_subject: crate::restart::commit_subject(project, proof.runtime_head_oid())
            .unwrap_or_default(),
        acceptance: if proof.acceptance().is_gated() {
            seeddesk::saved_builds::Acceptance::Gated
        } else {
            seeddesk::saved_builds::Acceptance::Ungated
        },
        spoken_login_contracts: None,
    };
    let prepared = crate::launch::account::prepare_open_files(
        &crate::launch::account::runtime_files(proof.artifact_paths()?)?,
        proof.runtime_head_oid(),
        Some(saved_build_meta),
    )?;
    let _installed = prepared.commit()?;
    layout.publish_activation()?;
    // Clear loaded-build pin under install.lock; keep suppress marker because rescue skips
    // root-work verification.
    let _ = seeddesk::saved_builds::remove_loaded_build(layout);
    Ok(())
}

fn installed_build(layout: &RuntimeLocations) -> Result<String> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    let probe = crate::artifacts::probe::ArtifactProbeSandbox::new(
        identity.clone(),
        [identity.home.clone()],
    )
    .with_visible_artifacts(layout.resolve(locations::ARTIFACT_DIRECTORY));
    crate::artifacts::probe::generation_build_id(
        &probe,
        &layout.resolve(locations::BROKER_PATH),
        "installed account broker",
    )
}
fn notice_for(layout: &RuntimeLocations, notice: &str) {
    eprintln!("seeddesk: {notice}");
    if let Err(error) = seeddesk::root_work::publish_login_notice(layout, notice) {
        eprintln!("seeddesk: could not retain the login notice: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_selection_keeps_installed_when_root_due_unknown_or_head_has_no_build() {
        let current = || {
            Ok(Status {
                selected: true,
                ..Default::default()
            })
        };
        assert_eq!(select(current(), Some("new"), "old"), Selection::Kept);
        assert_eq!(select(current(), None, "old"), Selection::Installed(None));
        assert_eq!(
            select(current(), Some("old"), "old"),
            Selection::Installed(None)
        );
        for status in [
            Ok(Status {
                due: true,
                reason: "Run sudo make run-fast".into(),
                ..Default::default()
            }),
            Err(anyhow::anyhow!("check failed")),
        ] {
            let Selection::Installed(Some(notice)) = select(status, Some("new"), "old") else {
                panic!("root work must keep installed")
            };
            assert!(notice.contains("sudo make run-fast"));
            assert!(notice.contains("old"));
        }
    }
    #[test]
    fn failed_login_trial_restores_once_and_exact_readiness_commits() {
        let mut trial = Trial {
            transaction: Some("old bytes"),
            expected: "new".into(),
            previous: "old".into(),
        };
        assert!(trial.ready("wrong").is_err());
        assert!(trial.transaction.is_some());
        let notice = trial
            .failed("readiness failed", |bytes| {
                assert_eq!(bytes, "old bytes");
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert!(notice.contains("new"));
        assert!(notice.contains("old"));
        assert!(trial
            .failed("again", |_| panic!("never loop"))
            .unwrap()
            .is_none());
        let mut trial = Trial {
            transaction: Some("old bytes"),
            expected: "new".into(),
            previous: "old".into(),
        };
        trial.ready("new").unwrap();
        assert!(trial
            .failed("later crash", |_| panic!("readiness committed"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn login_pin_checks_split_brain_before_loaded_build_and_supports_pre_feature_fallback() {
        use seeddesk::saved_builds::{
            compute_saved_build_id, hash_clean_artifact_dir, write_loaded_build,
            write_suppress_ready_record, Acceptance, CurrentRootState, LoadedBuild, SavedBuildMeta,
            SuppressReadyRecord,
        };
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        seeddesk::runtime_installation::prepare_storage(&layout).unwrap();
        let artifact = layout.resolve(locations::ARTIFACT_DIRECTORY);
        std::fs::create_dir(&artifact).unwrap();
        std::fs::set_permissions(&artifact, std::fs::Permissions::from_mode(0o700)).unwrap();
        let broker = artifact.join("seeddesk");
        seeddesk_atomic_file::write(&broker, b"pre-feature-broker").unwrap();
        std::fs::set_permissions(&broker, std::fs::Permissions::from_mode(0o500)).unwrap();
        let fallback_hash = hash_clean_artifact_dir(&artifact, uid).unwrap();
        let target_root = "a".repeat(64);
        let prev_root = "b".repeat(64);

        // Even without `.saved-build-meta.json`, a matching `suppress-ready-record.json`
        // preserves the split-brain recovery notice and skips HEAD auto-refresh.
        write_suppress_ready_record(
            &layout,
            &SuppressReadyRecord {
                version: 1,
                user_runtime_hash: fallback_hash.clone(),
                root_state_id: target_root.clone(),
                previous_root_state_id: prev_root.clone(),
            },
        )
        .unwrap();
        let decision = evaluate_login_pin(&layout, &CurrentRootState::Valid(target_root.clone()));
        let LoginPinDecision::SplitBrainNotice(notice) = decision else {
            panic!("expected split-brain notice, got {decision:?}");
        };
        assert!(notice.contains(&prev_root));
        assert!(notice.starts_with(seeddesk::saved_builds::SPLIT_BRAIN_PREFIX));

        seeddesk::saved_builds::remove_suppress_ready_record(&layout).unwrap();
        let saved_build_id = compute_saved_build_id(&fallback_hash, &target_root).unwrap();
        let meta = SavedBuildMeta {
            version: 1,
            user_runtime_hash: fallback_hash.clone(),
            build_id: "0123456789abcdef0123456789abcdef01234567".into(),
            commit_subject: "pinned".into(),
            acceptance: Acceptance::Gated,
            spoken_login_contracts: vec![1],
        };
        seeddesk::runtime_installation::write_private_file(
            artifact.join(locations::ACCOUNT_SAVED_BUILD_META_NAME),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
        write_loaded_build(
            &layout,
            &LoadedBuild {
                version: 1,
                saved_build_id,
                user_runtime_hash: fallback_hash,
                root_state_id: target_root.clone(),
                build_id: meta.build_id,
                loaded_at: "2026-11-29T00:00:00Z".into(),
            },
        )
        .unwrap();
        assert_eq!(
            evaluate_login_pin(&layout, &CurrentRootState::Valid(target_root.clone())),
            LoginPinDecision::PinnedLoadedBuild
        );
        // Pending or mismatched root state never honors a loaded-build pin.
        assert_eq!(
            evaluate_login_pin(&layout, &CurrentRootState::Pending),
            LoginPinDecision::ContinueRefresh
        );
        assert_eq!(
            evaluate_login_pin(&layout, &CurrentRootState::Valid(prev_root)),
            LoginPinDecision::ContinueRefresh
        );

        // Corrupt/unreadable suppress-ready-record.json must fail closed: never
        // honor `loaded-build.json` or wipe notices.
        seeddesk::runtime_installation::write_private_file(
            layout.resolve(locations::SUPPRESS_READY_RECORD_PATH),
            b"{corrupt json",
        )
        .unwrap();
        let corrupt_decision =
            evaluate_login_pin(&layout, &CurrentRootState::Valid(target_root.clone()));
        let LoginPinDecision::SplitBrainNotice(corrupt_notice) = corrupt_decision else {
            panic!("corrupt suppress-ready-record.json must fail closed, got {corrupt_decision:?}");
        };
        assert!(corrupt_notice.starts_with(seeddesk::saved_builds::SPLIT_BRAIN_PREFIX));
        assert!(corrupt_notice.contains("sudo make run-fast"));
    }
}
