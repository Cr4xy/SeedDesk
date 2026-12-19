use super::*;
use crate::resource_control::{
    write_background_work_status, BackgroundCpuPartition, BackgroundWorkControl,
    BackgroundWorkState, BackgroundWorkUnavailable, BACKGROUND_WORK_IO_WEIGHT,
    BACKGROUND_WORK_OOM_SCORE_ADJUST,
};

#[cfg(test)]
pub(super) fn validate_background_work_fixture_group(
    group: &Path,
) -> Result<BackgroundWorkControl> {
    let control = BackgroundWorkControl::available_for_test();
    crate::resource_control::validate_background_work_control_files(group, &control)?;
    Ok(control)
}

/// Verifies account/session and privileged-service authority; unlike background-work cgroup
/// adoption, failures here are always fatal.
pub(super) fn verify_background_session_authority_with(
    session_uid: u32,
    credentials: crate::broker_credentials::BrokerCredentials,
    serves: impl FnOnce(u32) -> Result<bool>,
) -> Result<()> {
    credentials.validate_session(session_uid)?;
    // Blocks on the privileged service without a local timeout; if it hangs, the broker stays
    // unready until the supervisor's readiness bound terminates it.
    let served = serves(session_uid).context(
        "fixed background enrollment is unavailable: SeedDesk's privileged service did not answer",
    )?;
    ensure!(
        served,
        "fixed background enrollment is unavailable: SeedDesk's privileged service does not serve this account"
    );
    Ok(())
}

pub(super) fn adopt_background_work_control_group_with(
    group: &Path,
    end_dedications: impl FnOnce(&Path),
    validate: impl FnOnce(&Path) -> Result<BackgroundWorkControl>,
) -> BackgroundWorkState {
    end_dedications(group);
    match validate(group) {
        Ok(control) => {
            info!(
                event = "background_work_resource_control_ready",
                cpu_idle = BACKGROUND_WORK_CPU_IDLE,
                background_cpus = %control.cpus.background_cpu_list(),
                foreground_cpus = %control.cpus.foreground_cpu_list(),
                io_weight = BACKGROUND_WORK_IO_WEIGHT,
                memory_high = control.memory_high,
                oom_score_adjust = BACKGROUND_WORK_OOM_SCORE_ADJUST,
                "background work is idle-class, excluded from the foreground CPU reserve, second on disk, kept below the desktop's memory headroom, and the OOM killer's first choice"
            );
            BackgroundWorkState::Available(control)
        }
        Err(error) => {
            let reason = format!("{error:#}");
            warn!(
                event = "background_work_resource_control_unavailable",
                group = %group.display(),
                error = %reason,
                "continuing desktop startup without background-work resource control; heavy builds and gates will refuse to start until Retry succeeds"
            );
            BackgroundWorkState::Unavailable(BackgroundWorkUnavailable::new(reason))
        }
    }
}

/// Verify session/service authority fatally, then adopt the shared background
/// group on a best-effort basis so a missing or incomplete background cgroup
/// never aborts desktop login.
pub(super) fn insert_background_work_source(session_uid: u32) -> Result<BackgroundWorkState> {
    insert_background_work_source_with(
        session_uid,
        crate::broker_credentials::BrokerCredentials::current(),
        |uid| crate::privileged_service::serves(uid).map_err(anyhow::Error::from),
        &background_work_control_group(),
        end_dedications_left_behind,
        validate_background_work_control_group,
    )
}

pub(super) fn insert_background_work_source_with(
    session_uid: u32,
    credentials: crate::broker_credentials::BrokerCredentials,
    serves: impl FnOnce(u32) -> Result<bool>,
    group: &Path,
    end_dedications: impl FnOnce(&Path),
    validate: impl FnOnce(&Path) -> Result<BackgroundWorkControl>,
) -> Result<BackgroundWorkState> {
    verify_background_session_authority_with(session_uid, credentials, serves)?;
    let state = adopt_background_work_control_group_with(group, end_dedications, validate);
    crate::privileged_service::set_background_group_available(state.is_available());
    Ok(state)
}

/// Broker-owned live state, runtime status publication, and off-event-loop
/// Retry worker for background-work resource control.
pub(super) struct BackgroundWorkController {
    state: BackgroundWorkState,
    status_directory: PathBuf,
    #[cfg(test)]
    group_override: Option<PathBuf>,
    retry_sender: channel::Sender<BackgroundWorkState>,
    retry_in_flight: bool,
}

impl BackgroundWorkController {
    pub(super) fn new(
        state: BackgroundWorkState,
        status_directory: PathBuf,
        retry_sender: channel::Sender<BackgroundWorkState>,
    ) -> Self {
        crate::privileged_service::set_background_group_available(state.is_available());
        publish_background_work_status(&status_directory, &state);
        Self {
            state,
            status_directory,
            #[cfg(test)]
            group_override: None,
            retry_sender,
            retry_in_flight: false,
        }
    }

    #[cfg(test)]
    pub(super) fn headless_available(
        status_directory: PathBuf,
        retry_sender: channel::Sender<BackgroundWorkState>,
    ) -> Self {
        Self::new(
            BackgroundWorkState::Available(BackgroundWorkControl::available_for_test()),
            status_directory,
            retry_sender,
        )
    }

    #[cfg(test)]
    pub(super) fn with_group_override(mut self, group: PathBuf) -> Self {
        self.group_override = Some(group);
        self
    }

    pub(super) fn unavailable(&self) -> Option<BackgroundWorkUnavailable> {
        self.state.unavailable().cloned()
    }

    pub(super) fn cpus(&self) -> Option<&BackgroundCpuPartition> {
        self.state.cpus()
    }

    #[cfg(test)]
    pub(super) fn is_retrying(&self) -> bool {
        self.retry_in_flight
    }

    pub(super) fn start_retry(&mut self) -> Result<()> {
        if self.retry_in_flight {
            return Ok(());
        }
        let sender = self.retry_sender.clone();
        #[cfg(test)]
        let group_override = self.group_override.clone();
        self.retry_in_flight = true;
        let spawned = thread::Builder::new()
            .name("seeddesk-background-work-retry".to_owned())
            .spawn(move || {
                #[cfg(test)]
                let result = if let Some(group) = group_override {
                    adopt_background_work_control_group_with(
                        &group,
                        |_| {},
                        validate_background_work_fixture_group,
                    )
                } else {
                    adopt_background_work_control_group_with(
                        &background_work_control_group(),
                        end_dedications_left_behind,
                        validate_background_work_control_group,
                    )
                };
                #[cfg(not(test))]
                let result = adopt_background_work_control_group_with(
                    &background_work_control_group(),
                    end_dedications_left_behind,
                    validate_background_work_control_group,
                );
                let _ = sender.send(result);
            });
        if let Err(error) = spawned {
            self.retry_in_flight = false;
            return Err(error).context("start background-work retry worker");
        }
        Ok(())
    }

    pub(super) fn finish_retry(&mut self, new_state: BackgroundWorkState) -> &BackgroundWorkState {
        self.retry_in_flight = false;
        self.state = new_state;
        crate::privileged_service::set_background_group_available(self.state.is_available());
        publish_background_work_status(&self.status_directory, &self.state);
        &self.state
    }
}

fn publish_background_work_status(status_directory: &Path, state: &BackgroundWorkState) {
    if let Err(error) = write_background_work_status(status_directory, state) {
        warn!(
            event = "background_work_status_write_failed",
            directory = %status_directory.display(),
            error = %format_args!("{error:#}"),
            "could not publish live background-work status file"
        );
    }
}

/// End stale dedicated-core partitions before validating background CPUs, since old partitions
/// steal CPUs.
fn end_dedications_left_behind(group: &Path) {
    let ended = crate::dedicated_cores::end_every_group(
        &mut crate::dedicated_cores::SystemHierarchy::new(),
    );
    if ended.is_empty() {
        return;
    }
    for (dedication, result) in &ended {
        match result {
            Ok(()) => warn!(
                event = "dedicated_cores_left_behind_ended",
                group = %dedication,
                "an earlier SeedDesk left a program with cores of its own; it has been ended"
            ),
            Err(error) => error!(
                event = "dedicated_cores_left_behind",
                group = %dedication,
                %error,
                "an earlier SeedDesk's dedicated cores could not be taken back"
            ),
        }
    }
    if let Ok(cpus) = crate::resource_control::background_cpu_partition() {
        let background = group
            .strip_prefix("/sys/fs/cgroup")
            .map(|relative| format!("/{}", relative.display()))
            .unwrap_or_default();
        if let Err(error) = crate::dedicated_cores::Hierarchy::confine(
            &mut crate::dedicated_cores::SystemHierarchy::new(),
            &background,
            cpus.background(),
        ) {
            warn!(
                event = "background_work_cpus_not_restored",
                %error,
                "background work may run on the desktop's reserved cores"
            );
        }
    }
}
