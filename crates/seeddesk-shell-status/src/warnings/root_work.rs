//! Root-work notices refresh independently of rendering and other warnings.
use super::{Provider, Warning};
use anyhow::{Context, Result};
use seeddesk_core::root_work::Status;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

pub struct RootWork {
    project: Option<PathBuf>,
    result: Option<Receiver<Result<Vec<Warning>>>>,
    next: Instant,
}
impl RootWork {
    pub fn next_wait(&self, now: Instant) -> Option<Duration> {
        (self.project.is_some() && self.result.is_none())
            .then(|| self.next.saturating_duration_since(now))
    }
    pub fn new() -> Self {
        Self {
            project: std::env::var_os("SEEDDESK_PROJECT_ROOT").map(PathBuf::from),
            result: None,
            next: seeddesk_core::clock::behaviour(),
        }
    }
}
impl Provider for RootWork {
    fn id(&self) -> &'static str {
        "seeddesk-root-work"
    }
    fn blocks_publication(&self) -> bool {
        false
    }
    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        if let Some(result) = &self.result {
            match result.try_recv() {
                Ok(answer) => {
                    self.result = None;
                    return answer.map(Some);
                }
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => {
                    self.result = None;
                    anyhow::bail!("root-work notice worker stopped");
                }
            }
        }
        let now = seeddesk_core::clock::behaviour();
        if now < self.next {
            return Ok(None);
        }
        self.next = now + Duration::from_secs(30);
        let Some(project) = self.project.clone() else {
            return Ok(Some(Vec::new()));
        };
        let (finished, result) = mpsc::channel();
        std::thread::Builder::new()
            .name("seeddesk-root-work-notice".into())
            .spawn(move || {
                let answer = (|| {
                    let layout = seeddesk_core::locations::RuntimeLocations::from_session();
                    let root_state = seeddesk_core::saved_builds::read_current_root_state();
                    let status = resolve_root_work_status(
                        layout.as_ref().ok(),
                        &root_state,
                        || seeddesk_core::root_work::read_host_policy(&project),
                        || seeddesk_core::root_work::read(&project),
                    );
                    let mut warnings = rows(&status);
                    match seeddesk_core::root_work::login_notice(&layout?) {
                        Ok(Some(notice)) => warnings.extend(login_row(&notice)),
                        Ok(None) => {},
                        Err(error) => warnings.extend(login_row(&format!("The login notice could not be read: {error:#}. Run make run-fast to inspect the account installation."))),
                    }
                    Ok(warnings)
                })();
                let _ = finished.send(answer);
                super::wake_collector();
            })
            .context("start root-work notice worker")?;
        self.result = Some(result);
        Ok(None)
    }
}
fn resolve_root_work_status(
    layout: Option<&seeddesk_core::locations::RuntimeLocations>,
    root_state: &seeddesk_core::saved_builds::CurrentRootState,
    read_policy_only: impl FnOnce() -> Result<Status>,
    read_full: impl FnOnce() -> Result<Status>,
) -> Status {
    let pinned = layout.is_some_and(|layout| {
        seeddesk_core::saved_builds::should_use_policy_only_root_check(layout, root_state)
    });
    let result = if pinned {
        read_policy_only()
    } else {
        read_full()
    };
    result.unwrap_or_else(|error| Status {
        error: true,
        reason: format!("Run sudo make run-fast in the canonical checkout: {error:#}"),
        ..Default::default()
    })
}

fn login_row(notice: &str) -> Option<Warning> {
    Warning::new(
        "seeddesk-root-work",
        "login-build-fallback",
        "The installed SeedDesk build is running",
        notice,
    )
}
fn rows(status: &Status) -> Vec<Warning> {
    let mut rows = Vec::new();
    if status.due || status.error {
        rows.extend(Warning::new(
            "seeddesk-root-work",
            "root-work-due",
            "SeedDesk needs host setup",
            &status.reason,
        ));
    }
    // A waiting launch-service update is the spawner source's own row, read
    // from the same records every second. Saying it here too only doubled it.
    rows
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_due_has_a_row_and_a_waiting_launch_update_has_none_here() {
        let due = Status {
            due: true,
            reason: "Host package changed. Run sudo make run-fast.".into(),
            ..Default::default()
        };
        let warnings = rows(&due);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].title, "SeedDesk needs host setup");
        assert!(warnings[0].detail.contains("sudo make run-fast"));
        let pending = Status {
            selected: true,
            pending: true,
            ..Default::default()
        };
        assert!(
            rows(&pending).is_empty(),
            "a waiting launch update is the spawner source's row alone"
        );
        assert!(pending.restart_blocked().is_none());
    }
    #[test]
    fn installed_build_fallback_keeps_its_account_repair_action() {
        let warning =
            login_row("New build new failed; installed build old was restored. Run make run-fast.")
                .unwrap();
        assert!(warning.detail.contains("new"));
        assert!(warning.detail.contains("old"));
        assert!(warning.detail.contains("make run-fast"));
    }

    #[test]
    fn active_loaded_build_pin_uses_host_policy_only_and_fails_closed_on_split_brain_or_error() {
        use seeddesk_core::locations::{self, RuntimeLocations};
        use seeddesk_core::saved_builds::{
            compute_saved_build_id, write_loaded_build, write_suppress_ready_record, Acceptance,
            CurrentRootState, LoadedBuild, SavedBuildMeta, SuppressReadyRecord,
        };
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        seeddesk_core::runtime_installation::prepare_storage(&layout).unwrap();
        let artifact_dir = layout.resolve(locations::ARTIFACT_DIRECTORY);
        std::fs::create_dir(&artifact_dir).unwrap();
        std::fs::set_permissions(&artifact_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let user_hash = "a".repeat(64);
        let root_id = "b".repeat(64);
        let saved_build_id = compute_saved_build_id(&user_hash, &root_id).unwrap();
        let meta = SavedBuildMeta {
            version: 1,
            user_runtime_hash: user_hash.clone(),
            build_id: "0123456789abcdef0123456789abcdef01234567".into(),
            commit_subject: "pinned saved build".into(),
            acceptance: Acceptance::Gated,
            spoken_login_contracts: vec![1],
        };
        seeddesk_core::runtime_installation::write_private_file(
            artifact_dir.join(locations::ACCOUNT_SAVED_BUILD_META_NAME),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
        write_loaded_build(
            &layout,
            &LoadedBuild {
                version: 1,
                saved_build_id,
                user_runtime_hash: user_hash.clone(),
                root_state_id: root_id.clone(),
                build_id: meta.build_id.clone(),
                loaded_at: "2026-11-29T00:00:00Z".into(),
            },
        )
        .unwrap();

        let status = resolve_root_work_status(
            Some(&layout),
            &CurrentRootState::Valid(root_id.clone()),
            || {
                Ok(Status {
                    selected: true,
                    ..Default::default()
                })
            },
            || panic!("matching loaded-build pin must use policy-only check"),
        );
        assert!(!status.due && !status.error);

        // An older checkout refusing --policy-only fails closed into an error row.
        let failed = resolve_root_work_status(
            Some(&layout),
            &CurrentRootState::Valid(root_id.clone()),
            || anyhow::bail!("unrecognized arguments: --policy-only"),
            || panic!("pinned path must not silently fall back to full check on error"),
        );
        assert!(failed.error);
        assert!(failed.reason.contains("--policy-only"));

        // Matching split-brain suppress marker must force full root-work check.
        write_suppress_ready_record(
            &layout,
            &SuppressReadyRecord {
                version: 1,
                user_runtime_hash: user_hash,
                root_state_id: root_id.clone(),
                previous_root_state_id: "c".repeat(64),
            },
        )
        .unwrap();
        let split = resolve_root_work_status(
            Some(&layout),
            &CurrentRootState::Valid(root_id),
            || panic!("split-brain state must use full root-work check"),
            || {
                Ok(Status {
                    due: true,
                    reason: "Host root state differs.".into(),
                    ..Default::default()
                })
            },
        );
        assert!(split.due);
    }
}
