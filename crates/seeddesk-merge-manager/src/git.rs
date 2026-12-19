use super::*;

/// Opens a chat-writable worktree via `seeddesk_agent_git` without asking Git to discover the repo
/// (verifying `.git` -> `<common>/worktrees` -> `gitdir`). Because an agent can write the worktree,
/// all manager Git commands in it must use this tree.
pub(super) fn open_chat_worktree(
    common: &Path,
    worktree: &Path,
) -> Result<seeddesk_agent_git::AgentTree> {
    let repository = seeddesk_agent_git::AgentRepository::open(common)
        .with_context(|| format!("open the Git common directory {}", common.display()))?;
    seeddesk_agent_git::AgentTree::open(
        &repository,
        seeddesk_agent_git::Place::Path(worktree),
        seeddesk_agent_git::Leaf::BackPointer,
    )
    .with_context(|| {
        format!(
            "{} is not a worktree of the repository whose Git common directory is {}",
            worktree.display(),
            common.display()
        )
    })
}

pub(super) fn run_agent_git(
    command: seeddesk_agent_git::GitCommand,
    description: &str,
) -> Result<GitOutput> {
    let mut command = command.into_command();
    configure_parent_death(&mut command);
    command.stdin(Stdio::null());
    let output = run_bounded_command(&mut command, GIT_TIMEOUT, MAX_GIT_OUTPUT_BYTES, description)?;
    Ok(GitOutput {
        status: output.status,
        stdout: bounded_output(&output.stdout),
        stderr: bounded_output(&output.stderr),
    })
}

pub(super) fn agent_head(tree: &seeddesk_agent_git::AgentTree) -> Result<String> {
    let output = run_agent_git(
        tree.head_rev_parse(&["--verify", "HEAD^{commit}"])?,
        "read the commit a chat's worktree stands on",
    )?;
    require_git_success(&output, "read the commit a chat's worktree stands on")?;
    Ok(output.stdout.trim().to_owned())
}

pub(super) fn agent_optional_head(tree: &seeddesk_agent_git::AgentTree) -> Result<Option<String>> {
    let output = run_agent_git(
        tree.head_rev_parse(&["--verify", "--quiet", "HEAD^{commit}"])?,
        "read the commit a chat's worktree stands on",
    )?;
    match output.status.code() {
        Some(0) => {
            let oid = output.stdout.trim();
            validate_commit_oid_syntax(oid)?;
            Ok(Some(oid.to_owned()))
        }
        Some(1) if output.stdout.trim().is_empty() => Ok(None),
        _ => bail!(
            "read the commit the chat's worktree {} stands on: {}",
            tree.worktree_path().display(),
            summarize_git_output(&output)
        ),
    }
}

/// Whether a chat's worktree has no modified, staged, or untracked file.
/// A nested repository's own uncommitted changes are not looked at.
pub(super) fn agent_worktree_is_clean(tree: &seeddesk_agent_git::AgentTree) -> Result<bool> {
    let output = run_agent_git(
        tree.status(&["--porcelain=v1", "-z", "--untracked-files=all"])?,
        "inspect a chat's worktree",
    )?;
    require_git_success(&output, "inspect a chat's worktree")?;
    Ok(output.stdout.is_empty())
}

pub(super) fn agent_git_operation(tree: &seeddesk_agent_git::AgentTree) -> Result<Option<String>> {
    canonical_git_operation_in(tree.private_path())
}

pub(super) fn require_agent_worktree_clean(
    tree: &seeddesk_agent_git::AgentTree,
    label: &str,
) -> Result<()> {
    if !agent_worktree_is_clean(tree)? {
        bail!("{label} contains modified, staged, or untracked files");
    }
    Ok(())
}

pub(super) fn normalize_commit_oid(repository: &Path, oid: &str) -> Result<String> {
    validate_commit_oid_syntax(oid)?;
    let expression = format!("{oid}^{{commit}}");
    let normalized = git_stdout(repository, ["rev-parse", "--verify", &expression])?;
    if normalized != oid {
        bail!("object {oid} did not resolve to that exact commit ID");
    }
    Ok(normalized)
}

/// Run in repository: check-ref-format fails if cwd happens to contain an unreadable .git file.
pub(super) fn validate_git_branch_name(repository: &Path, branch: &str) -> Result<()> {
    validate_label(branch, "canonical branch")?;
    let output = run_git(repository, ["check-ref-format", "--branch", branch])?;
    require_git_success(&output, "validate canonical branch name")
}

pub(super) fn is_ancestor(repository: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let output = run_git(
        repository,
        ["merge-base", "--is-ancestor", ancestor, descendant],
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(anyhow!(
            "Git ancestry check failed: {}",
            summarize_git_output(&output)
        )),
    }
}

pub(super) fn reset_scratch_to(shared: &Shared, oid: &str) -> Result<()> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    reset_scratch_to_locked(shared, oid)
}

pub(super) fn reset_scratch_to_locked(shared: &Shared, oid: &str) -> Result<()> {
    require_manager_scratch_identity(shared)?;
    git_success(
        &shared.paths.scratch_worktree,
        ["reset", "--hard", oid],
        "synchronize manager scratch worktree",
    )?;
    // Manager-owned recovery checkout: `clean -ffdx` (only after proving worktree identity above)
    // clears untracked/ignored leftovers that `reset --hard` leaves behind and that would strand
    // future rollbacks. Excludes `RETAINED_BUILD_TREES` (bounded by `prepare_retained_build_trees`
    // before each gate), which Git treats as expendable if a commit tracks those paths.
    let mut clean = vec![OsString::from("clean"), OsString::from("-ffdx")];
    for tree in RETAINED_BUILD_TREES {
        clean.push(OsString::from("-e"));
        clean.push(OsString::from(format!("/{tree}")));
    }
    clean.extend([OsString::from("--"), OsString::from(".")]);
    require_git_success(
        &run_git_os(&shared.paths.scratch_worktree, clean)?,
        "clean manager scratch worktree to an exact commit",
    )?;
    // Let Git remove non-directory foreign entries at RETAINED_BUILD_TREES paths unless tracked by
    // the commit.
    for tree in RETAINED_BUILD_TREES {
        if let BuildTreeEntry::Foreign(path) =
            build_tree_entry(&shared.paths.scratch_worktree, tree)?
        {
            let relative = path
                .strip_prefix(&shared.paths.scratch_worktree)
                .context("build tree path left the scratch worktree")?;
            require_git_success(
                &run_git_os(
                    &shared.paths.scratch_worktree,
                    [
                        OsString::from("clean"),
                        OsString::from("-ffdx"),
                        OsString::from("--"),
                        relative.as_os_str().to_os_string(),
                    ],
                )?,
                "remove a foreign entry where a retained build tree belongs",
            )?;
        }
    }
    require_worktree_clean(
        &shared.paths.scratch_worktree,
        "exact manager scratch reset",
    )?;
    update_integration_reference(shared, oid)
}

pub(super) fn require_manager_scratch_identity(shared: &Shared) -> Result<()> {
    if !scratch_is_same_repository(shared)? {
        bail!(
            "refusing to mutate unverified manager scratch path {}",
            shared.paths.scratch_worktree.display()
        );
    }
    Ok(())
}

pub(super) fn update_integration_reference(shared: &Shared, oid: &str) -> Result<()> {
    update_ref(
        &shared.paths.repository_root,
        &seeddesk_workflow::chat_range::accounted_reference(oid)?,
        oid,
    )?;
    update_ref(&shared.paths.repository_root, INTEGRATION_REFERENCE, oid)
}

pub(super) fn proposal_reference(commit_oid: &str) -> Result<String> {
    validate_commit_oid_syntax(commit_oid)?;
    Ok(format!("{PROPOSAL_REFERENCE_PREFIX}/{commit_oid}"))
}

pub(super) fn reference_is_symbolic(repository: &Path, reference: &str) -> Result<bool> {
    let output = run_git(repository, ["symbolic-ref", "--quiet", reference])?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) if output.stdout.trim().is_empty() && output.stderr.trim().is_empty() => Ok(false),
        _ => bail!(
            "inspect whether Git reference {reference} is symbolic: {}",
            summarize_git_output(&output)
        ),
    }
}

pub(super) fn exact_reference_oid(repository: &Path, reference: &str) -> Result<Option<String>> {
    if reference_is_symbolic(repository, reference)? {
        bail!("refusing symbolic manager reference {reference}");
    }
    let probe = run_git(repository, ["show-ref", "--verify", "--quiet", reference])?;
    match probe.status.code() {
        Some(0) => {}
        Some(1) if probe.stdout.trim().is_empty() && probe.stderr.trim().is_empty() => {
            return Ok(None)
        }
        _ => bail!(
            "inspect exact Git reference {reference}: {}",
            summarize_git_output(&probe)
        ),
    }
    let output = run_git(repository, ["show-ref", "--verify", "--hash", reference])?;
    require_git_success(&output, "read exact Git reference")?;
    let oid = output.stdout.trim();
    validate_commit_oid_syntax(oid)?;
    Ok(Some(oid.to_owned()))
}

pub(super) fn ensure_proposal_reference(repository: &Path, commit_oid: &str) -> Result<()> {
    let normalized = normalize_commit_oid(repository, commit_oid)?;
    if normalized != commit_oid {
        bail!("proposal commit {commit_oid} is not stored in canonical Git form");
    }
    let reference = proposal_reference(commit_oid)?;
    match exact_reference_oid(repository, &reference)? {
        Some(existing) if existing == commit_oid => Ok(()),
        Some(existing) => bail!(
            "proposal reference {reference} points to {existing}, not durable commit {commit_oid}"
        ),
        None => {
            let output = run_git(
                repository,
                [
                    "update-ref",
                    "--no-deref",
                    reference.as_str(),
                    commit_oid,
                    "",
                ],
            )?;
            if output.status.success()
                || exact_reference_oid(repository, &reference)? == Some(commit_oid.to_owned())
            {
                Ok(())
            } else {
                require_git_success(&output, "create exact proposal retention reference")
            }
        }
    }
}

pub(super) fn proposal_requires_retained_commit(status: &ProposalStatus) -> bool {
    matches!(
        status,
        ProposalStatus::AwaitingApproval
            | ProposalStatus::Queued
            | ProposalStatus::Integrating
            | ProposalStatus::Conflict { .. }
            | ProposalStatus::AwaitingConflictRepair { .. }
    )
}

pub(super) fn proposal_commit_exists(repository: &Path, commit_oid: &str) -> Result<bool> {
    validate_commit_oid_syntax(commit_oid)?;
    let expression = format!("{commit_oid}^{{commit}}");
    let output = run_git(
        repository,
        ["rev-parse", "--verify", "--quiet", expression.as_str()],
    )?;
    match output.status.code() {
        Some(0) if output.stdout.trim() == commit_oid && output.stderr.trim().is_empty() => {
            Ok(true)
        }
        Some(1) if output.stdout.trim().is_empty() && output.stderr.trim().is_empty() => Ok(false),
        _ => bail!(
            "inspect durable proposal commit {commit_oid}: {}",
            summarize_git_output(&output)
        ),
    }
}

pub(super) fn block_missing_proposal_commit_under_git_lock(
    shared: &Shared,
    proposal_id: &str,
    commit_oid: &str,
) -> Result<()> {
    let reason = format!(
        "durable proposal commit {commit_oid} is missing; it predates or lost its manager retention reference"
    );
    {
        let mut state = shared.lock_state()?;
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        if proposal.commit_oid != commit_oid || !proposal_requires_retained_commit(&proposal.status)
        {
            return Ok(());
        }
        if !matches!(
            proposal.status,
            ProposalStatus::AwaitingApproval
                | ProposalStatus::Queued
                | ProposalStatus::Conflict { .. }
        ) {
            bail!(
                "active proposal {proposal_id} is waiting for missing retained commit {commit_oid}; preserving its exact transaction for automatic retry"
            );
        }
        proposal.status = ProposalStatus::Blocked {
            reason: reason.clone(),
        };
        let status = proposal.status.clone();
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
    }
    shared.changed.notify_all();
    Ok(())
}

pub(super) fn synchronize_proposal_references(shared: &Shared) -> Result<()> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    synchronize_proposal_references_under_git_lock(shared)
}

pub(super) fn synchronize_proposal_references_under_git_lock(shared: &Shared) -> Result<()> {
    let proposals = shared.lock_state()?.persistent.proposals.clone();
    let mut expected_references = HashSet::with_capacity(proposals.len());
    for proposal in proposals
        .iter()
        .filter(|proposal| proposal_requires_retained_commit(&proposal.status))
    {
        if proposal_commit_exists(&shared.paths.repository_root, &proposal.commit_oid)? {
            ensure_proposal_reference(&shared.paths.repository_root, &proposal.commit_oid)?;
            expected_references.insert(proposal_reference(&proposal.commit_oid)?);
        } else {
            block_missing_proposal_commit_under_git_lock(
                shared,
                &proposal.proposal_id,
                &proposal.commit_oid,
            )?;
        }
    }

    let prefix = format!("{PROPOSAL_REFERENCE_PREFIX}/");
    let output = run_git_raw(
        &shared.paths.repository_root,
        [
            "for-each-ref",
            "--format=%(objectname)\t%(refname)\t%(symref)",
            prefix.as_str(),
        ],
        MAX_GIT_OUTPUT_BYTES,
    )?;
    if !output.status.success() {
        bail!(
            "enumerate proposal retention references: {}",
            bounded_output(if output.stderr.is_empty() {
                &output.stdout
            } else {
                &output.stderr
            })
        );
    }
    let stdout = String::from_utf8(output.stdout)
        .context("Git returned non-UTF-8 proposal retention references")?;
    let mut orphaned = Vec::new();
    for line in stdout.lines().filter(|line| !line.is_empty()) {
        let mut fields = line.splitn(3, '\t');
        let oid = fields
            .next()
            .ok_or_else(|| anyhow!("Git omitted a proposal reference OID"))?;
        let reference = fields
            .next()
            .ok_or_else(|| anyhow!("Git omitted a proposal reference name"))?;
        let symbolic_target = fields
            .next()
            .ok_or_else(|| anyhow!("Git omitted proposal symbolic-reference evidence"))?;
        validate_commit_oid_syntax(oid)?;
        let Some(suffix) = reference.strip_prefix(&prefix) else {
            bail!("Git returned unexpected proposal reference {reference:?}");
        };
        validate_commit_oid_syntax(suffix)?;
        if suffix != oid {
            bail!(
                "proposal retention reference {reference} points to {oid}, not its encoded commit {suffix}"
            );
        }
        if !symbolic_target.is_empty() {
            bail!(
                "refusing symbolic proposal retention reference {reference} -> {symbolic_target}"
            );
        }
        if !expected_references.contains(reference) {
            orphaned.push((reference.to_owned(), oid.to_owned()));
        }
    }
    for (reference, oid) in orphaned {
        git_success(
            &shared.paths.repository_root,
            ["update-ref", "--no-deref", "-d", &reference, &oid],
            "remove orphaned proposal retention reference",
        )?;
    }
    Ok(())
}

pub(super) fn update_ref(repository: &Path, reference: &str, oid: &str) -> Result<()> {
    if reference_is_symbolic(repository, reference)? {
        bail!("refusing symbolic manager reference {reference}");
    }
    git_success(
        repository,
        ["update-ref", "--no-deref", reference, oid],
        "update exact Git reference",
    )
}

pub(super) fn operation_in_progress(worktree: &Path, operation: GitOperationKind) -> Result<bool> {
    let names: &[&str] = match operation {
        GitOperationKind::RebaseCanonical => &["rebase-merge", "rebase-apply"],
        GitOperationKind::RebaseProposal => &["CHERRY_PICK_HEAD", "sequencer"],
        GitOperationKind::MergeCanonical
        | GitOperationKind::MergeProposal
        | GitOperationKind::MergeRepository => &["MERGE_HEAD"],
        GitOperationKind::ValidationFailure | GitOperationKind::DeclinedDependencyLanding => {
            return Ok(false)
        }
    };
    for name in names {
        let path = git_stdout(worktree, ["rev-parse", "--git-path", name])?;
        if Path::new(&path).exists() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn merge_has_unmerged_entries(worktree: &Path) -> Result<bool> {
    Ok(!git_stdout(worktree, ["ls-files", "--unmerged", "-z"])?.is_empty())
}

pub(super) fn abort_operation_if_present(
    worktree: &Path,
    operation: GitOperationKind,
) -> Result<()> {
    if !operation_in_progress(worktree, operation)? {
        return Ok(());
    }
    let arguments = match operation {
        GitOperationKind::RebaseCanonical => ["rebase", "--abort"],
        GitOperationKind::RebaseProposal => ["cherry-pick", "--abort"],
        GitOperationKind::MergeCanonical
        | GitOperationKind::MergeProposal
        | GitOperationKind::MergeRepository => ["merge", "--abort"],
        GitOperationKind::ValidationFailure | GitOperationKind::DeclinedDependencyLanding => {
            return Ok(())
        }
    };
    git_success(worktree, arguments, "abort manager Git operation")
}

pub(super) fn synthesized_merge_commit_message(
    repository: &Path,
    current_oid: &str,
    incoming_oid: &str,
    source: MergeCommitSource,
) -> String {
    // A cosmetic title must not make an otherwise valid merge unavailable. The
    // merge itself remains authoritative for invalid Git inputs; if the title
    // lookup fails or finds a blank subject, retain a stable commit identity.
    let subject = oldest_incoming_first_parent_subject(repository, current_oid, incoming_oid)
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            let abbreviated_oid = incoming_oid
                .chars()
                .take(MERGE_COMMIT_OID_ABBREVIATION_CHARS)
                .collect::<String>();
            format!("commit {abbreviated_oid}")
        });
    format!("Merge {}: {subject}", source.label())
}

pub(super) fn oldest_incoming_first_parent_subject(
    repository: &Path,
    current_oid: &str,
    incoming_oid: &str,
) -> Result<Option<String>> {
    let range = format!("{current_oid}..{incoming_oid}");
    let count = git_stdout(
        repository,
        ["rev-list", "--first-parent", "--count", &range],
    )?
    .parse::<u64>()
    .context("parse incoming first-parent commit count")?;
    if count == 0 {
        return Ok(None);
    }

    // `--reverse --max-count=1` limits before reversing and therefore selects
    // the newest commit. Count and skip instead so arbitrarily long histories
    // produce only the one oldest subject we need.
    let skip = format!("--skip={}", count - 1);
    let oldest_oid = git_stdout(
        repository,
        ["rev-list", "--first-parent", "--max-count=1", &skip, &range],
    )?;
    ensure!(
        !oldest_oid.is_empty(),
        "Git counted an incoming first-parent commit but returned no oldest commit"
    );
    let subject = git_stdout(
        repository,
        [
            "show",
            "--no-color",
            "--no-notes",
            "--no-show-signature",
            "-s",
            "--format=%s",
            &oldest_oid,
        ],
    )?;
    Ok(normalize_merge_commit_subject(&subject))
}

pub(super) fn normalize_merge_commit_subject(subject: &str) -> Option<String> {
    let mut normalized = String::new();
    let mut needs_separator = false;
    for character in subject.chars() {
        if character.is_whitespace() || character.is_control() {
            needs_separator = !normalized.is_empty();
            continue;
        }
        if needs_separator {
            normalized.push(' ');
            needs_separator = false;
        }
        normalized.push(character);
    }
    if normalized.is_empty() {
        return None;
    }
    if normalized.chars().count() <= MAX_MERGE_COMMIT_SUBJECT_CHARS {
        return Some(normalized);
    }
    let mut bounded = normalized
        .chars()
        .take(MAX_MERGE_COMMIT_SUBJECT_CHARS - 1)
        .collect::<String>();
    bounded.push('…');
    Some(bounded)
}

pub(super) fn git_stdout<const N: usize>(
    repository: &Path,
    arguments: [&str; N],
) -> Result<String> {
    let output = run_git(repository, arguments)?;
    require_git_success(&output, "run Git command")?;
    Ok(output.stdout.trim().to_owned())
}

/// Semantic ancestry never passes through diagnostic truncation. Only the
/// candidate membership set is retained, regardless of the range's length.
pub(super) fn git_range_candidates(
    shared: &Shared,
    repository: &Path,
    base: &str,
    head: &str,
    candidates: HashSet<String>,
) -> Result<HashSet<String>> {
    let mut command = sanitized_git_command();
    command
        .args(["rev-list", &format!("{base}..{head}")])
        .current_dir(repository)
        .stdin(Stdio::null());
    run_git_candidate_stream(shared, &mut command, head.len(), candidates)
}

pub(super) fn run_git_candidate_stream(
    shared: &Shared,
    command: &mut Command,
    oid_length: usize,
    candidates: HashSet<String>,
) -> Result<HashSet<String>> {
    let label = "read Git repair ancestry";
    let administration = worktree_administration_for_command(command)?;
    let leases = administration.iter().collect::<Vec<_>>();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = spawn_auxiliary_with_descriptors(
        command,
        seeddesk_core::lock_diagnostics::AuxiliaryDescriptors::leases(&leases),
        label,
    )?;
    let stdout = child.stdout.take().expect("configured stdout pipe");
    let stderr = child.stderr.take().expect("configured stderr pipe");
    let stdout_reader =
        thread::spawn(move || read_git_candidate_oids(stdout, oid_length, &candidates));
    let stderr_reader = bounded_capture_reader(stderr, MAX_DIAGNOSTIC_BYTES + 1);
    let supervised = wait_for_child(
        shared,
        &mut child,
        Patience {
            watchdog: seeddesk_core::clock::Watchdog::named("merge_manager.git_ancestry"),
            budget: GIT_TIMEOUT,
        },
        label,
        None,
    );
    if supervised.is_err() {
        // Join both readers even when supervision or termination fails.
        let _ = terminate_child_process_group(&mut child, label);
    }
    let selected = stdout_reader
        .join()
        .map_err(|_| anyhow!("{label} stdout reader panicked"));
    let stderr = join_capture_reader(stderr_reader, label, "stderr");
    let supervised = supervised?;
    let stderr = stderr?;
    ensure!(
        !supervised.shutdown,
        "{label} stopped during manager shutdown"
    );
    ensure!(!supervised.timed_out, "{label} timed out");
    ensure!(
        supervised.status.success(),
        "{label} failed: {}",
        bounded_output(&stderr)
    );
    selected?
}

pub(super) fn read_git_candidate_oids(
    reader: impl Read,
    oid_length: usize,
    candidates: &HashSet<String>,
) -> Result<HashSet<String>> {
    let mut reader = BufReader::new(reader);
    let mut selected = HashSet::new();
    loop {
        let mut line = Vec::new();
        let count = Read::by_ref(&mut reader)
            .take(oid_length as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return Ok(selected);
        }
        if count != oid_length + 1
            || line.last() != Some(&b'\n')
            || !line[..oid_length]
                .iter()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
        {
            // Keep draining so a parse error cannot leave Git blocked writing
            // into a full pipe. The partial set is never returned.
            io::copy(&mut reader, &mut io::sink())?;
            bail!("Git repair ancestry contains an incomplete or malformed OID line");
        }
        let oid = std::str::from_utf8(&line[..oid_length])?;
        if candidates.contains(oid) {
            selected.insert(oid.to_owned());
        }
    }
}

pub(super) fn git_success<const N: usize>(
    repository: &Path,
    arguments: [&str; N],
    description: &str,
) -> Result<()> {
    let output = run_git(repository, arguments)?;
    require_git_success(&output, description)
}

pub(super) fn run_git<const N: usize>(
    repository: &Path,
    arguments: [&str; N],
) -> Result<GitOutput> {
    run_git_os(repository, arguments.map(OsString::from))
}

pub(super) fn run_git_with_environment<I, S, const E: usize>(
    repository: &Path,
    arguments: I,
    environment: [(&str, &str); E],
) -> Result<GitOutput>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = sanitized_git_command();
    command
        .args(arguments)
        .current_dir(repository)
        .envs(environment)
        .stdin(Stdio::null());
    let output = run_bounded_command(
        &mut command,
        GIT_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        &format!("Git in {}", repository.display()),
    )?;
    Ok(GitOutput {
        status: output.status,
        stdout: bounded_output(&output.stdout),
        stderr: bounded_output(&output.stderr),
    })
}

pub(super) fn run_git_os(
    repository: &Path,
    arguments: impl IntoIterator<Item = OsString>,
) -> Result<GitOutput> {
    let mut command = sanitized_git_command();
    command
        .args(arguments)
        .current_dir(repository)
        .stdin(Stdio::null());
    let output = run_bounded_command(
        &mut command,
        GIT_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        &format!("Git in {}", repository.display()),
    )?;
    Ok(GitOutput {
        status: output.status,
        stdout: bounded_output(&output.stdout),
        stderr: bounded_output(&output.stderr),
    })
}

pub(super) fn run_git_raw<I, S>(
    repository: &Path,
    arguments: I,
    limit: usize,
) -> Result<RawCommandOutput>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = sanitized_git_command();
    command
        .args(arguments)
        .current_dir(repository)
        .stdin(Stdio::null());
    run_bounded_command(
        &mut command,
        GIT_TIMEOUT,
        limit,
        &format!("Git in {}", repository.display()),
    )
}

pub(super) fn sanitized_git_command() -> Command {
    let mut command = Command::new(GIT_PATH);
    configure_parent_death(&mut command);
    seeddesk_agent_git::remove_git_environment(&mut command);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_COMMITTER_NAME", "SeedDesk Merge Manager")
        .env("GIT_COMMITTER_EMAIL", "merge-manager@seeddesk.invalid")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "rerere.enabled=false",
            "-c",
            "rerere.autoupdate=false",
            "-c",
            "rebase.autoStash=false",
            "-c",
            "rebase.updateRefs=false",
        ]);
    command
}
