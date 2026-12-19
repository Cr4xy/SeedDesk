use super::*;

/// Covers copying desktop and all app payloads, per-app sandbox probing, and hashing while the next
/// gate may already be running (which normal probe timeouts do not cover).
pub(super) const CANONICAL_GENERATION_PUBLICATION_TIMEOUT: Duration = Duration::from_secs(600);
/// The controller's launch-operation lock, which it takes to stage and
/// refuses to stage without. A test points the manager at a lock of its own
/// (`ManagerPaths::launch_operation_lock_path`).
pub(super) const LAUNCH_OPERATION_LOCK_PATH: &str =
    seeddesk_core::locations::LAUNCH_OPERATION_LOCK_PATH;
/// Lock contention (e.g. preview or baseline query) waits for the holder without spending one of
/// the 4 attempts within the 60s real-time budget (which a timed-out controller already spends);
/// bundle-byte rejections never retry.
const CANONICAL_GENERATION_PUBLICATION_ATTEMPTS: u32 = 4;
const CANONICAL_GENERATION_PUBLICATION_RETRY_BUDGET: Duration = Duration::from_secs(60);
const CANONICAL_GENERATION_PUBLICATION: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("merge_manager.canonical_generation_publication");
const CANONICAL_GENERATION_PUBLICATION_RETRY_DELAY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(3)
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CanonicalGenerationPublication {
    Published,
    /// Nothing is retained for the landed commit, so the previously staged
    /// generation stays what `Super+W` activates.
    NoRetainedRuntime,
    /// The controller refused or never finished; the previously staged
    /// generation stays in force and the reason was recorded.
    Failed(String),
}

/// Caller must hold the canonical-operation lock; publication failure leaves the prior generation
/// active.
pub(super) fn publish_landed_canonical_generation(
    shared: &Shared,
    landed_oid: &str,
) -> Result<CanonicalGenerationPublication> {
    // `Super+W` activates a generation, so only a runtime a gate accepted may
    // be staged as one. A runtime merely built for this commit is absent
    // here, exactly as no runtime at all is.
    let proof = match CanonicalBuildProof::open(&shared.paths.git_common_directory, landed_oid)
        .map(|proof| proof.filter(|proof| proof.acceptance().is_gated()))
    {
        Ok(Some(proof)) => proof,
        Ok(None) => {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "landed {landed_oid} without a retained runtime, so Super+W keeps activating the previously staged generation until make check runs in the canonical checkout"
                )),
            })?;
            return Ok(CanonicalGenerationPublication::NoRetainedRuntime);
        }
        Err(error) => {
            return record_publication_failure(
                shared,
                landed_oid,
                format!("its retained runtime could not be opened: {error:#}"),
            );
        }
    };
    let (controller, arguments) = match stage_invocation(&proof) {
        Ok(invocation) => invocation,
        Err(error) => {
            return record_publication_failure(
                shared,
                landed_oid,
                format!("its retained runtime is not stageable: {error:#}"),
            );
        }
    };
    shared.record_event(ManagerEventKind::PublicationStarted {
        oid: landed_oid.to_owned(),
    })?;
    let started = CANONICAL_GENERATION_PUBLICATION.now();
    let mut attempt = 0;
    let failure = loop {
        let failure = match run_managed_command_with_timeout(
            shared,
            &shared.paths.repository_root,
            &controller,
            arguments.iter().cloned(),
            "canonical generation staging",
            CANONICAL_GENERATION_PUBLICATION_TIMEOUT,
        ) {
            Ok(output) if output.status.success() => {
                drop(proof);
                shared.record_event(ManagerEventKind::PublicationFinished {
                    oid: landed_oid.to_owned(),
                })?;
                return Ok(CanonicalGenerationPublication::Published);
            }
            Ok(output) if output.status.code() == Some(CONTROLLER_BUNDLE_REJECTION_EXIT_CODE) => {
                // The retained bytes themselves were refused; asking again
                // would only be refused again.
                break format!(
                    "its retained runtime was refused: {}",
                    summarize_controller_output(&output)
                );
            }
            Ok(output) if refused_for_launch_operation(&output) => {
                let failure = format!("staging failed: {}", summarize_controller_output(&output));
                // Another launch operation holds the controller's lock, and
                // asking again on a cadence would spend every attempt while
                // that holder is merely slow: wait for it to let go instead.
                match await_launch_operation(shared, &output, started)? {
                    LaunchOperationWait::LetGo
                        if CANONICAL_GENERATION_PUBLICATION.since(started)
                            < CANONICAL_GENERATION_PUBLICATION_RETRY_BUDGET
                            && !shared.is_shutdown()? =>
                    {
                        continue
                    }
                    LaunchOperationWait::LetGo | LaunchOperationWait::Ended => break failure,
                    LaunchOperationWait::Unwaitable => failure,
                }
            }
            Ok(output) => format!("staging failed: {}", summarize_controller_output(&output)),
            Err(error) => format!("staging could not run: {error:#}"),
        };
        attempt += 1;
        // Subscribe before checking state so a concurrent shutdown still wakes the pause.
        let woken = shared.supervision.subscribe()?;
        if attempt >= CANONICAL_GENERATION_PUBLICATION_ATTEMPTS
            || CANONICAL_GENERATION_PUBLICATION.since(started)
                >= CANONICAL_GENERATION_PUBLICATION_RETRY_BUDGET
            || shared.is_shutdown()?
        {
            break failure;
        }
        // Nothing announces that the controller would now succeed, so the
        // retry is paced on real time, and a manager that stops ends the
        // pause at once.
        seeddesk_wait::ready(
            &*woken,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Once::after(CANONICAL_GENERATION_PUBLICATION_RETRY_DELAY),
        )?;
    };
    drop(proof);
    record_publication_failure(shared, landed_oid, failure)
}

fn refused_for_launch_operation(output: &GitOutput) -> bool {
    output.stderr.contains("the SeedDesk launch-operation lock")
        && output.stderr.contains(" is held")
}

#[derive(Debug, PartialEq, Eq)]
enum LaunchOperationWait {
    LetGo,
    /// The retry budget passed or the manager is stopping.
    Ended,
    /// Nothing can be waited for here: the refusal named no lock this
    /// manager knows, or there is no such lock file.
    Unwaitable,
}

/// Notified whenever a publication begins waiting for another launch
/// operation to let the controller's lock go, so a test can let go at
/// exactly that moment.
#[cfg(test)]
pub(super) static LAUNCH_OPERATION_AWAITED: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

fn await_launch_operation(
    shared: &Shared,
    refusal: &GitOutput,
    started: Instant,
) -> Result<LaunchOperationWait> {
    let lock = &shared.paths.launch_operation_lock_path;
    let named = format!(
        "the SeedDesk launch-operation lock {} is held",
        lock.display()
    );
    if !refusal.stderr.contains(&named) || !lock.is_file() {
        return Ok(LaunchOperationWait::Unwaitable);
    }
    // Subscribe before reading state so a concurrent shutdown still wakes the wait.
    let woken = shared.supervision.subscribe()?;
    let bound = PublicationRetry {
        shared,
        woken: &woken,
        deadline: started + CANONICAL_GENERATION_PUBLICATION_RETRY_BUDGET,
    };
    #[cfg(test)]
    LAUNCH_OPERATION_AWAITED.notify();
    if seeddesk_wait::lock_free(lock, &bound)
        .with_context(|| format!("wait for the launch-operation lock {}", lock.display()))?
    {
        Ok(LaunchOperationWait::LetGo)
    } else {
        Ok(LaunchOperationWait::Ended)
    }
}

/// What is left of a publication's retry budget, ending early when the
/// manager is asked to stop: every supervision notice makes the wait ask
/// again.
struct PublicationRetry<'a> {
    shared: &'a Shared,
    woken: &'a seeddesk_wait::Wake,
    deadline: Instant,
}

impl seeddesk_wait::Bound for PublicationRetry<'_> {
    fn remaining(&self) -> Option<Duration> {
        if self.shared.is_shutdown().unwrap_or(true) {
            return None;
        }
        let remaining = CANONICAL_GENERATION_PUBLICATION.remaining(self.deadline);
        (!remaining.is_zero()).then_some(remaining)
    }

    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
        Some(self.woken)
    }
}

/// Uses non-blocking lock: if a build or launch already holds it, that operation publishes its own
/// generation.
pub(super) fn publish_recovered_canonical_generation(
    shared: &Shared,
    landed_oid: &str,
) -> Result<()> {
    let purpose = CrossProcessLockPurpose::CanonicalPublication;
    let canonical_guard = match try_lock_canonical_operation(shared, purpose) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "landed {landed_oid} before a restart; another canonical build or landing holds the canonical-operation lock, so its runtime is left for that operation or the next landing to publish for Super+W; {}",
                    canonical_operation_contention_detail(shared, purpose)
                )),
            })?;
            return Ok(());
        }
        Err(error) => {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "landed {landed_oid} before a restart, but the canonical-operation lock could not be taken to publish its runtime for Super+W: {error:#}"
                )),
            })?;
            return Ok(());
        }
    };
    // Only the exact landed commit is published, and only while it is still
    // what the canonical checkout stands at.
    let observation = match inspect_canonical(&shared.paths.repository_root) {
        Ok(observation) => observation,
        Err(error) => {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "landed {landed_oid} before a restart, but the canonical checkout could not be rechecked before publishing its runtime for Super+W: {error:#}"
                )),
            })?;
            return Ok(());
        }
    };
    if observation.oid != landed_oid || !observation.clean {
        shared.record_event(ManagerEventKind::Diagnostic {
            message: bounded(&format!(
                "landed {landed_oid} before a restart, but the canonical checkout has moved on, so Super+W follows the next landing or make check instead"
            )),
        })?;
        return Ok(());
    }
    publish_landed_canonical_generation(shared, landed_oid)?;
    drop(canonical_guard);
    Ok(())
}

fn record_publication_failure(
    shared: &Shared,
    landed_oid: &str,
    reason: String,
) -> Result<CanonicalGenerationPublication> {
    shared.record_event(ManagerEventKind::Diagnostic {
        message: bounded(&format!(
            "landed {landed_oid}, but Super+W keeps activating the previously staged generation: {reason}. The next landing publishes again, as does make check in the canonical checkout"
        )),
    })?;
    Ok(CanonicalGenerationPublication::Failed(reason))
}

/// Builds the exact stage request matching canonical make check: retained controller, desktop, and
/// generation apps only (excluding runtime data, broker, X server, and VM probes).
fn stage_invocation(proof: &CanonicalBuildProof) -> Result<(PathBuf, Vec<OsString>)> {
    let mut controller = None;
    let mut desktop = None;
    let mut renderer = None;
    let mut applications = Vec::new();
    for (name, path) in proof.artifact_store_paths()? {
        // A retained output with a name outside UTF-8 is nothing a
        // generation could carry.
        let Some(name) = name.to_str() else {
            continue;
        };
        match name {
            "seeddeskctl" => controller = Some(path),
            "seeddesk-desktop" => desktop = Some(path),
            "seeddesk-renderer" => renderer = Some(path),
            _ => {
                if let Some(artifact) =
                    seeddesk_core::canonical_build::generation_application_name(name)
                {
                    ensure!(
                        valid_generation_artifact_name(artifact),
                        "retained generation artifact name {artifact:?} is invalid"
                    );
                    applications.push((artifact.to_owned(), path));
                }
            }
        }
    }
    let controller = controller.context("retained runtime omits its controller")?;
    let desktop = desktop.context("retained runtime omits its desktop generation")?;
    let renderer = renderer.context("retained runtime omits its render daemon")?;
    let mut arguments = vec![
        OsString::from("stage"),
        OsString::from("--desktop"),
        desktop.into_os_string(),
        OsString::from("--renderer"),
        renderer.into_os_string(),
    ];
    for (artifact, path) in applications {
        arguments.push(OsString::from("--application"));
        let mut specification = OsString::from(format!("{artifact}="));
        specification.push(path);
        arguments.push(specification);
    }
    Ok((controller, arguments))
}
