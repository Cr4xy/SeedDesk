use super::*;

pub(super) fn mark_landed_through(shared: &Shared, canonical_oid: &str) -> Result<()> {
    let changed = {
        let mut state = shared.lock_state()?;
        let authorization_changed = state
            .persistent
            .stable_repair_authorization
            .take()
            .is_some();
        let mut changed = Vec::new();
        let awaiting = repositories_awaiting_landing(&state.persistent);
        for proposal in &mut state.persistent.proposals {
            if matches!(proposal.status, ProposalStatus::Integrated { .. })
                && !awaits_repository_landing(proposal, &awaiting)
            {
                proposal.status = ProposalStatus::Landed {
                    canonical_oid: canonical_oid.to_owned(),
                };
                changed.push(proposal.proposal_id.clone());
            }
        }
        let proposal_changed = !changed.is_empty();
        for proposal_id in changed {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status: ProposalStatus::Landed {
                        canonical_oid: canonical_oid.to_owned(),
                    },
                },
            )?;
        }
        if !proposal_changed {
            shared.persist_locked(&state)?;
        }
        proposal_changed || authorization_changed
    };
    if changed {
        shared.changed.notify_all();
    }
    Ok(())
}

pub(super) fn ensure_shared_vm_cache(shared: &Shared) -> Result<()> {
    let source = create_or_verify_real_subdirectory(
        &shared.paths.repository_root,
        Path::new("tests/vm/cache"),
        "shared VM cache",
    )?;
    let target_parent = create_or_verify_real_subdirectory(
        &shared.paths.scratch_worktree,
        Path::new("tests/vm"),
        "scratch VM cache parent",
    )?;
    let target = target_parent.join("cache");
    match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let destination = fs::read_link(&target)?;
            if destination != source {
                bail!(
                    "scratch VM cache symlink points to {}, expected {}",
                    destination.display(),
                    source.display()
                );
            }
            // Legacy builds used a symlink here, which Git's directory-only ignore rule does not
            // ignore; replace with mount dir.
            fs::remove_file(&target)?;
            fs::create_dir(&target)?;
        }
        Ok(_) => bail!(
            "refusing to replace non-symlink scratch VM cache {}",
            target.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&target)
            .with_context(|| format!("create scratch VM cache mount point {}", target.display()))?,
        Err(error) => return Err(error).context("inspect scratch VM cache"),
    }
    Ok(())
}

pub(super) fn wait_for_vm_cache_prerequisite(
    shared: &Shared,
    oid: &str,
    error: &anyhow::Error,
) -> Result<()> {
    let reason = bounded(&format!("shared VM cache is unavailable: {error:#}"));
    let output_path = shared
        .paths
        .validation_directory
        .join("vm-cache-prerequisite.log");
    let _ = write_diagnostic_snapshot(&output_path, &reason);
    shared.set_phase_with_events(
        ManagerPhase::WaitingForValidationPrerequisite {
            oid: oid.to_owned(),
            reason: reason.clone(),
            output_path: output_path.clone(),
        },
        [
            ManagerEventKind::ValidationPrerequisiteUnavailable {
                oid: oid.to_owned(),
                reason: reason.clone(),
                output_path,
            },
            ManagerEventKind::Waiting {
                reason: format!("{reason}; setup will retry automatically"),
            },
        ],
    )?;
    Ok(())
}

pub(super) fn wait_for_retryable_operation(
    shared: &Shared,
    operation: RetryableOperationKind,
    proposal_id: Option<&str>,
    oid: &str,
    reason: &str,
) -> Result<()> {
    let reason = bounded(reason);
    shared.set_phase_with_events(
        ManagerPhase::WaitingForRetryableOperation {
            operation,
            proposal_id: proposal_id.map(ToOwned::to_owned),
            oid: oid.to_owned(),
            reason: reason.clone(),
        },
        [ManagerEventKind::Waiting {
            reason: format!("{reason}; retrying automatically"),
        }],
    )?;
    Ok(())
}
