use super::*;

pub(super) fn handle_client(shared: Arc<Shared>, mut stream: UnixStream) -> Result<()> {
    stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT))?;
    require_same_uid(&stream)?;
    let request = read_request(&stream)?;
    match request {
        ManagerRequest::Snapshot => write_response(
            &mut stream,
            &ManagerResponse::Snapshot {
                snapshot: Box::new(shared.snapshot()?),
            },
        ),
        ManagerRequest::Ping => write_response(
            &mut stream,
            &ManagerResponse::Pong {
                protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
                manager_pid: shared.manager_pid,
                build_id: build_id().to_owned(),
            },
        ),
        ManagerRequest::Act { action } => {
            let response = match handle_action(&shared, action) {
                Ok((proposal_id, operation_id, message)) => ManagerResponse::ActionAccepted {
                    proposal_id,
                    operation_id,
                    message,
                },
                Err(error) => ManagerResponse::Error {
                    message: format!("{error:#}"),
                },
            };
            write_response(&mut stream, &response)
        }
        ManagerRequest::Subscribe { after_event_id } => {
            subscribe(&shared, &mut stream, after_event_id)
        }
    }
}

pub(super) fn reserve_client(shared: &Arc<Shared>) -> Option<ClientReservation> {
    shared
        .active_clients
        .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current < MAX_CLIENTS).then_some(current + 1)
        })
        .ok()?;
    Some(ClientReservation {
        shared: Arc::clone(shared),
    })
}

pub(super) fn require_same_uid(stream: &UnixStream) -> Result<()> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>()
        .try_into()
        .context("ucred length exceeds socklen_t")?;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(credentials).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error()).context("read manager client credentials");
    }
    let expected = unsafe { libc::geteuid() };
    if credentials.uid != expected {
        bail!(
            "reject merge-manager client uid {} (expected {expected})",
            credentials.uid
        );
    }
    Ok(())
}

pub(super) fn read_request(stream: &UnixStream) -> Result<ManagerRequest> {
    let mut bytes = Vec::new();
    BufReader::new(stream)
        .take(u64::try_from(MAX_MERGE_MANAGER_MESSAGE_BYTES + 1)?)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > MAX_MERGE_MANAGER_MESSAGE_BYTES {
        bail!("merge-manager request exceeded its protocol limit");
    }
    if !bytes.ends_with(b"\n") {
        bail!("merge-manager request was not newline terminated");
    }
    serde_json::from_slice(&bytes).context("decode merge-manager request")
}

pub(super) fn write_response(stream: &mut UnixStream, response: &ManagerResponse) -> Result<()> {
    let encoded = serde_json::to_vec(response).context("encode merge-manager response")?;
    if !matches!(response, ManagerResponse::Snapshot { .. })
        && encoded.len() > MAX_MERGE_MANAGER_MESSAGE_BYTES
    {
        bail!("merge-manager response exceeded its protocol limit");
    }
    stream.write_all(&encoded)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    Ok(())
}

pub(super) fn subscribe(
    shared: &Shared,
    stream: &mut UnixStream,
    after_event_id: Option<u64>,
) -> Result<()> {
    let (snapshot, mut cursor) = {
        let state = shared.lock_state()?;
        let snapshot = shared.snapshot_locked(&state);
        let cursor = after_event_id.unwrap_or(snapshot.newest_event_id);
        (snapshot, cursor)
    };
    // The snapshot already carried the running child's retained window, so
    // this subscriber is current with it and is owed only what comes next.
    let mut watched = snapshot
        .activity
        .as_ref()
        .map(|activity| ActivityCursor::of(activity, None));
    write_response(
        stream,
        &ManagerResponse::Snapshot {
            snapshot: Box::new(snapshot),
        },
    )?;

    loop {
        let state = shared.lock_state()?;
        let (state, _) = seeddesk_wait::wait_condvar_until(
            &shared.changed,
            state,
            &seeddesk_wait::Once::after(SUBSCRIBER_HEARTBEAT),
            |state| {
                state.shutdown
                    || state.events.has_after(cursor)
                    || activity_update(state.activity.as_ref(), watched.as_ref()).is_some()
            },
        );
        if state.shutdown {
            return Ok(());
        }
        // The retained lines are shared rather than copied, so taking the
        // whole history for a subscriber that just connected costs this lock
        // one reference per event.
        let pending = state.events.after(cursor);
        let activity = activity_update(state.activity.as_ref(), watched.as_ref());
        drop(state);

        if pending.is_empty() && activity.is_none() {
            write_response(
                stream,
                &ManagerResponse::Pong {
                    protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
                    manager_pid: shared.manager_pid,
                    build_id: build_id().to_owned(),
                },
            )?;
            continue;
        }
        if let Some(newest) = pending.last() {
            let mut writer = BufWriter::new(&mut *stream);
            for event in &pending {
                event.write_response(&mut writer)?;
            }
            writer.flush()?;
            cursor = newest.event_id;
        }
        if let Some(activity) = activity {
            watched = Some(ActivityCursor::of(&activity, watched.as_ref()));
            write_response(
                stream,
                &ManagerResponse::Activity {
                    activity: Box::new(activity),
                },
            )?;
        }
    }
}

/// How far through one running child's output a subscriber has been sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActivityCursor {
    pub(super) stream_id: String,
    /// The last line of that child this subscriber has been sent, or zero
    /// before it has been sent any.
    pub(super) sequence: u64,
    pub(super) finished: bool,
}

impl ActivityCursor {
    pub(super) fn of(sent: &ActivityStream, previous: Option<&ActivityCursor>) -> Self {
        let sequence = sent.lines.last().map(|line| line.sequence).unwrap_or(
            previous
                .filter(|cursor| cursor.stream_id == sent.stream_id)
                .map_or(0, |cursor| cursor.sequence),
        );
        Self {
            stream_id: sent.stream_id.clone(),
            sequence,
            finished: sent.finished,
        }
    }
}

/// Returns the whole retained window if the subscriber has not seen this stream_id, or only new
/// lines while following. Emitting a dedicated update when a child finishes ensures silent runs
/// still stop showing as running.
pub(super) fn activity_update(
    activity: Option<&ActivityStream>,
    cursor: Option<&ActivityCursor>,
) -> Option<ActivityStream> {
    let activity = activity?;
    let Some(cursor) = cursor.filter(|cursor| cursor.stream_id == activity.stream_id) else {
        return Some(activity.clone());
    };
    let lines = activity
        .lines
        .iter()
        .filter(|line| line.sequence > cursor.sequence)
        .cloned()
        .collect::<Vec<_>>();
    if lines.is_empty() && cursor.finished == activity.finished {
        return None;
    }
    Some(ActivityStream {
        lines,
        ..activity.clone()
    })
}

pub(super) type ActionResult = (Option<String>, Option<String>, String);

pub(super) fn handle_action(shared: &Shared, action: ManagerAction) -> Result<ActionResult> {
    match action {
        ManagerAction::SubmitProposal {
            automatic,
            chat_id,
            backend,
            model,
            title,
            worktree,
            base_oid,
            commit_oid,
            hot_reloadable,
            documentation_only,
            repositories,
        } => submit_proposal(
            shared,
            ProposalSubmission {
                automatic,
                chat_id: &chat_id,
                backend,
                model,
                title: &title,
                worktree: &worktree,
                base_oid: &base_oid,
                commit_oid: &commit_oid,
                hot_reloadable,
                documentation_only,
                repositories: &repositories,
            },
        ),
        ManagerAction::ApproveProposal {
            proposal_id,
            expected_commit_oid,
            expected_candidate_id,
            activation_token,
        } => approve_proposal(
            shared,
            &proposal_id,
            &expected_commit_oid,
            &expected_candidate_id,
            &activation_token,
        ),
        ManagerAction::ApproveAutomaticProposal {
            proposal_id,
            expected_commit_oid,
            expected_candidate_id,
            activation_token,
        } => approve_automatic_proposal(
            shared,
            &proposal_id,
            &expected_commit_oid,
            expected_candidate_id.as_deref(),
            activation_token.as_deref(),
        ),
        ManagerAction::ApproveStableProposal {
            proposal_id,
            expected_commit_oid,
        } => approve_stable_proposal(shared, &proposal_id, &expected_commit_oid),
        ManagerAction::ApproveUnreviewedProposal {
            proposal_id,
            expected_commit_oid,
        } => approve_unreviewed_proposal(shared, &proposal_id, &expected_commit_oid),
        ManagerAction::ApproveDocumentationProposal {
            proposal_id,
            expected_commit_oid,
        } => approve_documentation_proposal(shared, &proposal_id, &expected_commit_oid),
        ManagerAction::WithdrawProposal { proposal_id } => withdraw_proposal(shared, &proposal_id),
        ManagerAction::CancelValidation {
            expected_oid,
            expected_attempt,
        } => cancel_validation(shared, &expected_oid, expected_attempt),
        ManagerAction::Wake => {
            shared.wake("explicit wake action")?;
            Ok((None, None, "reconciliation requested".to_owned()))
        }
        ManagerAction::Pause { reason } => pause_manager(shared, &reason),
        ManagerAction::Resume => resume_manager(shared),
        ManagerAction::ApproveRepair {
            operation_id,
            expected_repaired_oid,
        } => approve_repair(shared, &operation_id, &expected_repaired_oid),
        ManagerAction::AcceptUnexpectedRepair {
            operation_id,
            expected_diff_sha256,
        } => accept_unexpected_repair(shared, &operation_id, &expected_diff_sha256),
        ManagerAction::RegisterRepairChat {
            operation_id,
            chat_id,
            worktree,
            base_oid,
            repositories,
        } => register_repair_chat_with_repositories(
            shared,
            &operation_id,
            &chat_id,
            &worktree,
            &base_oid,
            &repositories,
        ),
        ManagerAction::AcceptRepairChat {
            operation_id,
            chat_id,
            expected_repaired_oid,
            expected_repositories,
        } => accept_repair_chat_with_repositories(
            shared,
            &operation_id,
            &chat_id,
            &expected_repaired_oid,
            &expected_repositories,
        ),
        ManagerAction::RepairChatAttemptEnded {
            operation_id,
            chat_id,
            instruction_id,
        } => end_repair_chat_attempt(shared, &operation_id, &chat_id, &instruction_id),
        ManagerAction::RepairProviderRefused {
            operation_id,
            chat_id,
            instruction_id,
        } => repair_provider_refused(shared, &operation_id, &chat_id, &instruction_id),
        ManagerAction::HandBackConflictResolution {
            proposal_id,
            operation_id,
            chat_id,
            expected_commit_oid,
            expected_repositories,
        } => hand_back_conflict_resolution(
            shared,
            &proposal_id,
            &operation_id,
            &chat_id,
            expected_commit_oid.as_deref(),
            &expected_repositories,
        ),
        ManagerAction::ApproveDependencyRelease {
            expected_commit_oid,
            kind,
            ecosystem,
            name,
            version,
            sha256,
            criteria,
        } => approve_dependency_release(
            shared,
            &expected_commit_oid,
            kind,
            &ecosystem,
            &name,
            &version,
            &sha256,
            criteria.as_deref(),
        ),
        ManagerAction::DeclineDependencyLanding {
            expected_commit_oid,
        } => decline_dependency_landing(shared, &expected_commit_oid),
        ManagerAction::AdoptCanonical {
            expected_branch,
            expected_oid,
        } => adopt_canonical(shared, &expected_branch, &expected_oid),
        ManagerAction::Shutdown => {
            shared.request_shutdown()?;
            Ok((None, None, "shutdown requested".to_owned()))
        }
    }
}
