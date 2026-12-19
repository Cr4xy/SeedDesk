use super::*;
use crate::{current_seeddesk_session, DurableRestartNotice};
use std::process::{ExitStatus, Stdio};

const RESTART_CONFIRMATION: &str =
    "Restarting SeedDesk closes every running app. Click Confirm restart to continue.";
/// The same warning, for a press that has to build the canonical runtime
/// before anything can be installed. The person is agreeing to a wait as well
/// as to their apps closing, so the sentence says both before they press.
const RESTART_BUILD_CONFIRMATION: &str =
    "No build is kept for the canonical checkout's commit, so this builds its runtime first \
     and then restarts. Restarting SeedDesk closes every running app. Click Confirm build and \
     restart to continue.";
const RESTART_CONFIRMATION_KEYS: [&str; 2] = [
    "notice.restart_confirmation",
    "notice.restart_build_confirmation",
];

/// The build script this window runs, relative to the canonical checkout. It
/// is the same one `sudo make run-fast` runs for the same situation, so a
/// launch and a restart can never install different runtimes for one commit.
const CANONICAL_RUNTIME_SCRIPT: &str = "scripts/canonical-runtime.sh";
/// How much of a failed build's output the notice may carry. Enough to name
/// what failed, bounded because a compiler can say a great deal.
const MAX_RESTART_BUILD_DETAIL_BYTES: usize = 4096;
/// How often the header's restart-build clock is redrawn. The build reports
/// no progress of its own, so this is what keeps the elapsed label moving.
const RESTART_BUILD_TICK: Duration = Duration::from_secs(1);

/// Grace period before withdrawing armed notices after restart request returns, preventing a stop
/// from racing shutdown.
pub(crate) use crate::launch_restart::RESTART_NOTICE_DISARM_GRACE;

pub(super) struct RestartRequestResult {
    pub(super) outcome: io::Result<ExitStatus>,
}

/// Outcome of building the canonical runtime: Ok(()) means a build is kept for the exact clean
/// commit and restart may proceed; Err(msg) is a plain failure sentence leaving the running session
/// untouched.
pub(super) struct RestartBuildResult {
    pub(super) outcome: Result<(), String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RestartNoticeTarget {
    pub(crate) identity: String,
    pub(crate) model: AgentModel,
}

/// Which model a chat is resumed as. A chat with one agent has only its own;
/// a mixed chat is resumed as whoever holds its turn (`holds_the_turn`), and
/// a mixed chat nobody has answered had no turn to end.
pub(crate) fn restart_notice_model(
    agent: ChatAgent,
    holds_the_turn: Option<AgentModel>,
) -> Option<AgentModel> {
    match agent {
        ChatAgent::Single { model } => Some(model),
        ChatAgent::Mixed => holds_the_turn,
    }
}

/// One notice a window wrote: the chat it is beside and the notice's own
/// identity, so taking it back never removes a newer notice written over it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArmedRestartNotice {
    pub(crate) identity: String,
    pub(crate) notice: String,
}

#[cfg(test)]
pub(crate) fn arm_restart_notices(
    store: &ChatStore,
    targets: &[RestartNoticeTarget],
    session: Option<&str>,
) -> Vec<String> {
    write_restart_notices(store, targets, session)
        .into_iter()
        .map(|armed| armed.identity)
        .collect()
}

pub(crate) fn write_restart_notices(
    store: &ChatStore,
    targets: &[RestartNoticeTarget],
    session: Option<&str>,
) -> Vec<ArmedRestartNotice> {
    let Some(session) = session else {
        if !targets.is_empty() {
            let _ = diagnostic_line(format!(
                "mutator_restart_notices_unnameable chats={}\n",
                targets.len()
            ));
        }
        return Vec::new();
    };
    let mut armed = Vec::new();
    for target in targets {
        let notice = DurableRestartNotice::new(session, target.model);
        match store.write_restart_notice(&target.identity, &notice) {
            Ok(()) => armed.push(ArmedRestartNotice {
                identity: target.identity.clone(),
                notice: notice.id,
            }),
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_restart_notice_not_armed chat={} reason={}\n",
                    target.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }
    let _ = diagnostic_line(format!(
        "mutator_restart_notices_armed chats={}\n",
        armed.len()
    ));
    armed
}

/// How often a window looks at the restart notices it is reconciling. They
/// wait on a chat being probed, not on anything this window is doing.
const RESTART_NOTICE_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Concurrency cap (2) for restarting interrupted chat hosts: avoids saturating the bounded startup
/// queue so the user's next click is not starved.
const MAX_RESTART_RESUMES_AT_ONCE: usize = 2;
/// Cap of 4 full waited-out startup attempts (spread over >1 minute with exponential backoff) so
/// retries count real refusals rather than in-flight starts.
const MAX_RESTART_RESUME_ATTEMPTS: u32 = 4;
const RESTART_RESUME_RETRY_INITIAL: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct RestartNotices {
    /// Chats whose restart has happened. Nothing runs them, so this window
    /// takes each one up again and its host delivers what it is owed.
    due: BTreeMap<String, RestartResume>,
    /// Notices armed by a prior window that died mid-restart; retired once their chat stops
    /// working.
    armed: BTreeSet<String>,
    next_check: Instant,
}

#[derive(Debug)]
struct RestartResume {
    attempts: u32,
    next_attempt: Instant,
}

impl RestartNotices {
    pub(super) fn deadline(&self) -> Option<Instant> {
        (!self.is_empty()).then_some(self.next_check)
    }
    pub(super) fn note_resume(&mut self, identity: &str) {
        let now = seeddesk_core::clock::behaviour();
        self.due
            .entry(identity.to_owned())
            .or_insert(RestartResume {
                attempts: 0,
                next_attempt: now,
            });
        self.next_check = self.next_check.min(now);
    }
    pub(crate) fn load(store: &ChatStore, session: Option<&str>) -> Self {
        let mut notices = Self {
            due: BTreeMap::new(),
            armed: BTreeSet::new(),
            next_check: seeddesk_core::clock::behaviour(),
        };
        // Parked chats and unspent outboxes may lack a restart notice (unconfirmed restart or
        // failed prior resume) and still need a host.
        let mut pending = chats_holding_a_saved_wait(store);
        match store.list_queued_chats() {
            Ok(identities) => pending.extend(
                identities.into_iter().filter(|identity| {
                    matches!(store.read_chat_queued(identity), Ok(queued) if !queued.is_empty())
                }),
            ),
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_restart_queues_unlistable reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        for identity in pending {
            notices.due.insert(
                identity,
                RestartResume {
                    attempts: 0,
                    next_attempt: seeddesk_core::clock::behaviour(),
                },
            );
        }
        let identities = match store.list_restart_notices() {
            Ok(identities) => identities,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_restart_notices_unlistable reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                return notices;
            }
        };
        for identity in identities {
            let notice = match store.read_restart_notice(&identity) {
                Ok(Some(notice)) => notice,
                Ok(None) => continue,
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_restart_notice_unreadable chat={identity} reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    if let Err(error) = store.clear_restart_notice(&identity) {
                        let _ = diagnostic_line(format!(
                            "mutator_restart_notice_not_disarmed chat={identity} reason={}\n",
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                    }
                    continue;
                }
            };
            match session {
                Some(session) if session != notice.session => {
                    notices.due.insert(
                        identity,
                        RestartResume {
                            attempts: 0,
                            next_attempt: seeddesk_core::clock::behaviour(),
                        },
                    );
                }
                Some(_) => {
                    notices.armed.insert(identity);
                }
                // Without a session ID we cannot distinguish notices armed by this restart from
                // others, so leave them.
                None => {}
            }
        }
        if !notices.due.is_empty() || !notices.armed.is_empty() {
            let _ = diagnostic_line(format!(
                "mutator_restart_notices_found interrupted={} armed={}\n",
                notices.due.len(),
                notices.armed.len()
            ));
        }
        notices
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.due.is_empty() && self.armed.is_empty()
    }
}

pub(crate) use crate::restart_wait::{chats_holding_a_saved_wait, holds_a_saved_wait};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestartResumeAction {
    /// Nothing yet: the chat is still being taken up, or nothing has proved
    /// whether a host answers for it.
    Wait,
    Start,
    /// A host is running the chat. Whichever window started it, that host
    /// read the notice as it opened, so this window is finished with it.
    Done,
    /// The chat is giving up its host and its worktree. Nothing is resumed
    /// into an archived chat, so the notice is retired undelivered.
    Retire,
}

pub(crate) fn restart_resume_action(
    archived: bool,
    start_pending: bool,
    liveness: &SharedLiveness,
) -> RestartResumeAction {
    if archived {
        return RestartResumeAction::Retire;
    }
    if start_pending {
        return RestartResumeAction::Wait;
    }
    match liveness {
        SharedLiveness::Live { .. } => RestartResumeAction::Done,
        SharedLiveness::Dormant => RestartResumeAction::Start,
        SharedLiveness::Unknown
        | SharedLiveness::PreparedChatPending { .. }
        | SharedLiveness::NewChatPending
        | SharedLiveness::NewChatFailed { .. }
        | SharedLiveness::PublicationPending { .. } => RestartResumeAction::Wait,
    }
}

pub(crate) fn disarm_restart_notices(store: &ChatStore, identities: &[String]) {
    for identity in identities {
        if let Err(error) = store.clear_restart_notice(identity) {
            let _ = diagnostic_line(format!(
                "mutator_restart_notice_not_disarmed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }
    if !identities.is_empty() {
        let _ = diagnostic_line(format!(
            "mutator_restart_notices_disarmed chats={}\n",
            identities.len()
        ));
    }
}

/// Take back exactly the notices `armed` names. A chat whose notice has since
/// been delivered or written again by some other restart keeps what it has.
pub(crate) fn disarm_exact_restart_notices(store: &ChatStore, armed: &[ArmedRestartNotice]) {
    let identities = armed
        .iter()
        .filter(|armed| {
            store
                .read_restart_notice(&armed.identity)
                .is_ok_and(|notice| notice.is_some_and(|notice| notice.id == armed.notice))
        })
        .map(|armed| armed.identity.clone())
        .collect::<Vec<_>>();
    disarm_restart_notices(store, &identities);
}

/// A launch's request this window answered, held until the launch comes back
/// or this window goes with the session the launch replaced.
#[derive(Debug)]
pub(crate) struct LaunchRestartArming {
    request: String,
    armed: Option<Vec<ArmedRestartNotice>>,
    /// The launch came back before they were written.
    withdrawn: bool,
}

fn build_canonical_runtime(project_root: &Path, common_git_directory: &Path) -> Result<(), String> {
    let head = clean_canonical_commit(project_root)?;
    let mut command = Command::new("/bin/sh");
    command
        .arg(project_root.join(CANONICAL_RUNTIME_SCRIPT))
        .arg("--build-id")
        .arg(&head)
        .current_dir(project_root)
        .stdin(Stdio::null());
    let output = command
        .output()
        .map_err(|error| format!("The canonical runtime build could not be started: {error}."))?;
    if !output.status.success() {
        return Err(format!(
            "The canonical runtime build failed. The running version was left in place. {}",
            build_failure_detail(&output.stdout, &output.stderr)
        ));
    }
    // Script may exit 0 without keeping a build if the checkout moved; verify kept_build_is_present
    // explicitly.
    let head_after = clean_canonical_commit(project_root)?;
    if head_after != head {
        return Err(
            "The canonical checkout moved while its runtime was built, so nothing was restarted. \
             Try again."
                .to_owned(),
        );
    }
    // Verify via seeddesk_core's frozen restart-handoff rule (what the worker reads), since this
    // running window may be older than the newly built runtime.
    match seeddesk_core::canonical_build::kept_build_is_present(common_git_directory, &head) {
        Ok(true) => Ok(()),
        Ok(false) => Err(
            "The canonical runtime was built, but nothing could be kept for this commit, so there \
             is nothing to restart into. The running version was left in place."
                .to_owned(),
        ),
        Err(error) => Err(format!(
            "The canonical runtime was built, but what was kept for this commit cannot be read, \
             so the running version was left in place: {error:#}"
        )),
    }
}

fn clean_canonical_commit(project_root: &Path) -> Result<String, String> {
    let head = crate::checkout_git_stdout(
        project_root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        "read the canonical commit for the restart build",
    )
    .map_err(|error| {
        format!("The canonical checkout's commit could not be read, so nothing was restarted: {error:#}")
    })?
    .trim()
    .to_owned();
    let status = crate::checkout_git_stdout(
        project_root,
        &["status", "--porcelain=v1", "--untracked-files=all"],
        "read the canonical checkout's state for the restart build",
    )
    .map_err(|error| {
        format!(
            "The canonical checkout's state could not be read, so nothing was restarted: {error:#}"
        )
    })?;
    if !status.trim().is_empty() {
        return Err(
            "The canonical checkout has uncommitted changes, and a restart installs a build of \
             one commit. Commit or discard them, then try again."
                .to_owned(),
        );
    }
    Ok(head)
}

/// The tail of a failed build's own output, bounded, so the notice names what
/// failed rather than only that something did. The end is what carries the
/// error; a compiler's earlier lines are its progress.
fn build_failure_detail(stdout: &[u8], stderr: &[u8]) -> String {
    let combined = [stderr, stdout]
        .into_iter()
        .map(|stream| String::from_utf8_lossy(stream).trim().to_owned())
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    if combined.is_empty() {
        return "It printed nothing; see the build's output in the system journal.".to_owned();
    }
    let tail = if combined.len() > MAX_RESTART_BUILD_DETAIL_BYTES {
        let start = combined
            .char_indices()
            .rev()
            .map(|(index, _)| index)
            .find(|index| combined.len() - index >= MAX_RESTART_BUILD_DETAIL_BYTES)
            .unwrap_or(0);
        format!("…{}", &combined[start..])
    } else {
        combined
    };
    format!("It ended with: {tail}")
}

fn spawn_restart_build(
    sender: Sender<RestartBuildResult>,
    project_root: PathBuf,
    common_git_directory: PathBuf,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-restart-build".to_owned())
        .spawn(move || {
            let outcome = build_canonical_runtime(&project_root, &common_git_directory);
            let _ = sender.send(RestartBuildResult { outcome });
        })
        .context("start the canonical runtime build for this restart")?;
    Ok(())
}

fn spawn_restart_request(
    sender: Sender<RestartRequestResult>,
    store: ChatStore,
    targets: Vec<RestartNoticeTarget>,
    project_root: PathBuf,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-restart-request".to_owned())
        .spawn(move || {
            let command = match restart_command(&project_root) {
                Ok(command) => command,
                Err(error) => {
                    let _ = sender.send(RestartRequestResult {
                        outcome: Err(io::Error::other(format!("{error:#}"))),
                    });
                    return;
                }
            };
            run_restart_request(
                &store,
                &targets,
                current_seeddesk_session().as_deref(),
                command,
                RESTART_NOTICE_DISARM_GRACE,
                |outcome| {
                    let _ = sender.send(RestartRequestResult { outcome });
                },
            );
        })
        .context("start the SeedDesk restart request")?;
    Ok(())
}

/// Recheck the account runtime and root-work status at the actual request,
/// because a package update or canonical landing may follow the last probe.
fn restart_command(project: &Path) -> Result<Command> {
    let status = seeddesk_core::root_work::read(project)?;
    anyhow::ensure!(status.restart_blocked().is_none(), "{}", status.reason);
    let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
    let account = seeddesk_core::locations::broker_mode::read()?
        == seeddesk_core::locations::broker_mode::LaunchMode::Account;
    anyhow::ensure!(account, "SeedDesk's launch mode changed during this login. Run make run-fast in the canonical checkout to open the selected login.");
    let controller = layout.resolve(seeddesk_core::locations::TRUSTED_CONTROLLER_PATH);
    seeddesk_core::runtime_trust::verify_entry(
        &layout,
        &controller,
        seeddesk_core::runtime_trust::RuntimeEntry::Executable,
    )?;
    let head = crate::checkout_git_stdout(
        project,
        &["rev-parse", "HEAD"],
        "read the commit requested by Restart SeedDesk",
    )?;
    let mut command = restart_command_for(&controller, project, head.trim());
    command.stdin(Stdio::null()).stdout(Stdio::null());
    Ok(command)
}
fn restart_command_for(controller: &Path, project: &Path, head: &str) -> Command {
    let mut command = Command::new(controller);
    command
        .arg("account-restart")
        .arg("--project-root")
        .arg(project)
        .arg("--expected-head")
        .arg(head);
    command
}

/// Write notices before requesting restart (the session may terminate immediately), and disarm them
/// only if the request returns to a surviving window.
fn run_restart_request(
    store: &ChatStore,
    targets: &[RestartNoticeTarget],
    session: Option<&str>,
    mut command: Command,
    disarm_grace: Duration,
    answer: impl FnOnce(io::Result<ExitStatus>),
) {
    let armed = write_restart_notices(store, targets, session);
    let outcome = command.status();
    answer(outcome);
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt a restart that replaces this session ends this window within the
    // grace and announces nothing before; only outliving it says nothing did
    let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(disarm_grace));
    disarm_exact_restart_notices(store, &armed);
}

pub(crate) const RESTART_REQUIRED_TITLE: &str = "Mutator — SeedDesk restart required!";

impl Mutator {
    pub(super) fn restart_control_state(&self) -> Option<RestartControlState> {
        if self.workers.restart_probe.reload.pending() {
            return Some(RestartControlState::Reloading);
        }
        if !self.workers.restart_probe.required {
            return self
                .workers
                .restart_probe
                .reload
                .available
                .as_ref()
                .map(|_| RestartControlState::ReloadReady);
        }
        // Treat an unmeasured store as a plain restart (worker remains last-line guard) rather than
        // guessing whether a build is needed.
        let needs_build = self
            .workers
            .restart_probe
            .readiness
            .is_some_and(RestartReadiness::needs_build);
        Some(
            if self
                .workers
                .restart_probe
                .root_work
                .as_ref()
                .is_some_and(|status| status.restart_blocked().is_some())
            {
                RestartControlState::Blocked
            } else if self.restart_request_pending {
                RestartControlState::Restarting
            } else if self.restart_build_started.is_some() {
                RestartControlState::Building
            } else if self
                .workers
                .restart_probe
                .readiness
                .is_some_and(|readiness| !readiness.is_actionable())
            {
                RestartControlState::Blocked
            } else if self.restart_confirmation {
                if needs_build {
                    RestartControlState::ConfirmingWithBuild
                } else {
                    RestartControlState::Confirming
                }
            } else if needs_build {
                RestartControlState::ReadyAfterBuild
            } else {
                RestartControlState::Ready
            },
        )
    }

    pub(super) fn restart_control_tooltip(&self) -> Option<&str> {
        if self.restart_control_state() == Some(RestartControlState::Blocked) {
            if let Some(reason) = self
                .workers
                .restart_probe
                .root_work
                .as_ref()
                .and_then(|status| status.restart_blocked())
            {
                return Some(reason);
            }
        }
        self.restart_control_state()
            .map(RestartControlState::tooltip)
    }

    pub(super) fn restart_build_progress(&self) -> Option<String> {
        let started = self.restart_build_started?;
        Some(format!(
            "Building the canonical runtime for this restart, running for {}",
            gate_elapsed_label(seeddesk_core::clock::behaviour_since(started))
        ))
    }

    pub(super) fn press_restart_control(&mut self) {
        if self.workers.restart_probe.reload.pending() {
            return;
        }
        if self.restart_control_state() == Some(RestartControlState::ReloadReady) {
            if let Err(error) = self
                .workers
                .restart_probe
                .reload
                .start(self.project_root.clone())
            {
                self.notice = Some(Notice::navigation_detail(
                    "notice.reload_start_failed",
                    format!("{error:#}"),
                ));
            }
            if self.workers.restart_probe.reload.pending()
                && self.notice.as_ref().is_some_and(|notice| {
                    notice.is_navigation("notice.reload_failed")
                        || notice.is_navigation("notice.reload_start_failed")
                })
            {
                self.notice = None;
            }
            self.frames.invalidate();
            return;
        }
        if !self.workers.restart_probe.required
            || self.restart_request_pending
            || self.restart_build_started.is_some()
        {
            return;
        }
        let state = self.restart_control_state();
        if state.is_some_and(|state| !state.is_actionable()) {
            return;
        }
        if !self.restart_confirmation {
            self.restart_confirmation = true;
            let build = state == Some(RestartControlState::ReadyAfterBuild);
            self.notice = Some(Notice::navigation_text(if build {
                "notice.restart_build_confirmation"
            } else {
                "notice.restart_confirmation"
            }));
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_restart_confirmation_requested\n".to_owned());
            return;
        }

        self.restart_confirmation = false;
        // A footage recording shows the control and the confirmation its
        // first press asks for, never a restart.
        #[cfg(test)]
        super::headless::footage::refuse_restart();
        if state == Some(RestartControlState::ConfirmingWithBuild) {
            self.start_restart_build();
            return;
        }
        self.start_restart_request();
    }

    /// Builds the canonical runtime before arming any notices or starting restart; a failed build
    /// leaves the running session untouched with no chat messages owed.
    fn start_restart_build(&mut self) {
        match spawn_restart_build(
            self.workers.restart_build_sender.clone(),
            self.project_root.clone(),
            self.settings_store.common_git_directory.clone(),
        ) {
            Ok(()) => {
                self.restart_build_started = Some(seeddesk_core::clock::behaviour());
                self.restart_build_next_tick =
                    seeddesk_core::clock::behaviour() + RESTART_BUILD_TICK;
                // The band carries failures and states that need attention.
                // A build that is running is visible in the header, so the
                // confirmation sentence goes rather than being replaced.
                if self.notice.as_ref().is_some_and(|notice| {
                    notice.is_navigation("notice.restart_build_confirmation")
                        || notice.raw_text() == Some(RESTART_BUILD_CONFIRMATION)
                }) {
                    self.notice = None;
                }
                let _ = diagnostic_line("mutator_restart_build_started\n".to_owned());
            }
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_build_the_canonical_runtime_for_this_r_99f089",
                    format!("{error:#}"),
                ));
            }
        }
        self.frames.invalidate();
    }

    fn start_restart_request(&mut self) {
        let targets = self.restart_notice_targets();
        match spawn_restart_request(
            self.workers.restart_request_sender.clone(),
            self.chat_store.clone(),
            targets,
            self.project_root.clone(),
        ) {
            Ok(()) => {
                self.restart_request_pending = true;
                self.notice = None;
                let _ = diagnostic_line("mutator_restart_request_started\n".to_owned());
            }
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_start_the_restart_request_the_running_a53327",
                    format!("{error:#}"),
                ));
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn poll_restart_build(&mut self) {
        let Some(started) = self.restart_build_started else {
            return;
        };
        let Ok(result) = self.workers.restart_build_receiver.try_recv() else {
            if seeddesk_core::clock::behaviour() >= self.restart_build_next_tick {
                self.restart_build_next_tick =
                    seeddesk_core::clock::behaviour() + RESTART_BUILD_TICK;
                self.frames.invalidate();
            }
            return;
        };
        self.restart_build_started = None;
        let _ = diagnostic_line(format!(
            "mutator_restart_build_finished succeeded={} seconds={}\n",
            result.outcome.is_ok(),
            seeddesk_core::clock::behaviour_since(started).as_secs()
        ));
        match result.outcome {
            Ok(()) => self.start_restart_request(),
            Err(reason) => {
                self.notice = Some(Notice::raw(reason));
                self.frames.invalidate();
            }
        }
    }

    /// Use transcript holds_the_turn rather than live voice for mixed chats: resumed parked hosts
    /// lack a live voice until a turn starts.
    pub(super) fn restart_notice_targets(&self) -> Vec<RestartNoticeTarget> {
        self.chats
            .iter()
            .filter(|entry| !entry.chat.archived && entry.agent_is_running())
            .filter_map(|entry| {
                Some(RestartNoticeTarget {
                    identity: entry.identity().to_owned(),
                    model: restart_notice_model(entry.chat.agent, entry.chat.holds_the_turn())?,
                })
            })
            .collect()
    }

    /// Resumes idle interrupted chats so their newly started host delivers the restart notice;
    /// chats already hosted by any window need nothing.
    pub(super) fn poll_restart_notices(&mut self) {
        if self.restart_notices.is_empty()
            || seeddesk_core::clock::behaviour() < self.restart_notices.next_check
        {
            return;
        }
        self.restart_notices.next_check =
            seeddesk_core::clock::behaviour() + RESTART_NOTICE_POLL_INTERVAL;
        self.resume_interrupted_chats();
        self.disarm_spent_restart_notices();
    }

    fn resume_interrupted_chats(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        let mut starting = self
            .chats
            .iter()
            .filter(|entry| {
                entry.shared.host_start_pending
                    && self.restart_notices.due.contains_key(entry.identity())
            })
            .count();
        for identity in self.restart_notices.due.keys().cloned().collect::<Vec<_>>() {
            let Some(index) = self
                .chats
                .iter()
                .position(|entry| entry.identity() == identity)
            else {
                // A chat this window has not listed yet. Its notice keeps.
                continue;
            };
            let entry = &self.chats[index];
            match restart_resume_action(
                entry.chat.archived,
                entry.shared.host_start_pending,
                &entry.shared.liveness,
            ) {
                RestartResumeAction::Wait => continue,
                RestartResumeAction::Done => {
                    self.restart_notices.due.remove(&identity);
                }
                RestartResumeAction::Retire => {
                    self.restart_notices.due.remove(&identity);
                    self.queue_disarm_restart_notices(vec![identity]);
                }
                RestartResumeAction::Start => {
                    if starting >= MAX_RESTART_RESUMES_AT_ONCE {
                        break;
                    }
                    let resume = self.restart_notices.due.get(&identity);
                    if resume.is_some_and(|resume| now < resume.next_attempt) {
                        continue;
                    }
                    let attempts = resume.map_or(0, |resume| resume.attempts) + 1;
                    let started =
                        self.start_chat_host(index, FrontendHostStartPurpose::RestartNotice);
                    // Count the attempt before reading its outcome, so a
                    // startup this window cannot even ask for stops being
                    // asked for as surely as one the guardian refuses.
                    if let Some(resume) = self.restart_notices.due.get_mut(&identity) {
                        resume.attempts = attempts;
                        resume.next_attempt = now
                            + RESTART_RESUME_RETRY_INITIAL
                                .saturating_mul(1u32 << attempts.min(4).saturating_sub(1));
                    }
                    match started {
                        Ok(()) => {
                            starting += 1;
                            let _ = diagnostic_line(format!(
                                "mutator_restart_notice_resuming chat={identity} attempt={attempts}\n"
                            ));
                        }
                        Err(error) => {
                            let detail = format!("{error:#}");
                            let _ = diagnostic_line(format!(
                                "mutator_restart_notice_resume_deferred chat={identity} reason={}\n",
                                serde_json::to_string(&detail).unwrap_or_default()
                            ));
                            self.note_restart_resume_failure(&identity, &detail);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn note_restart_resume_failure(&mut self, identity: &str, error: &str) {
        let Some(resume) = self.restart_notices.due.get(identity) else {
            return;
        };
        if resume.attempts < MAX_RESTART_RESUME_ATTEMPTS {
            return;
        }
        self.restart_notices.due.remove(identity);
        if matches!(self.chat_store.read_restart_notice(identity), Ok(None))
            && !holds_a_saved_wait(&self.chat_store, identity)
            && matches!(self.chat_store.read_chat_queued(identity), Ok(queued) if queued.is_empty())
        {
            // Somebody else's window took this chat up and its host delivered
            // the message while this window was still trying. Nothing failed.
            return;
        }
        let Some(index) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
        else {
            return;
        };
        self.report_chat_failure(
            index,
            format!(
                "SeedDesk was restarted while this chat was working, and it could not be \
                 started again by itself. Write to it to take it up. ({error})"
            ),
        );
    }

    /// Retire a notice whose chat has stopped working without a restart. The
    /// window that armed it is gone; what it was about is over.
    fn disarm_spent_restart_notices(&mut self) {
        if self.restart_request_pending || self.restart_notices.armed.is_empty() {
            return;
        }
        let mut spent = Vec::new();
        for identity in &self.restart_notices.armed {
            let Some(entry) = self
                .chats
                .iter()
                .find(|entry| entry.identity() == identity.as_str())
            else {
                continue;
            };
            let answered = matches!(entry.shared.liveness, SharedLiveness::Live { .. });
            if entry.chat.archived || (answered && !entry.agent_is_running()) {
                spent.push(identity.clone());
            }
        }
        for identity in &spent {
            self.restart_notices.armed.remove(identity);
        }
        self.queue_disarm_restart_notices(spent);
    }

    fn queue_disarm_restart_notices(&mut self, identities: Vec<String>) {
        if identities.is_empty() {
            return;
        }
        let store = self.chat_store.clone();
        let queued = self.filesystem(
            "restart-disarm".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || disarm_restart_notices(&store, &identities),
            |_, ()| {},
        );
        self.disk_error(queued);
    }

    pub(super) fn held_launch_restart(&self) -> Option<String> {
        self.launch_restart
            .as_ref()
            .map(|held| held.request.clone())
    }

    /// Arms restart notices for working chats before sudo make run replaces the session, answering
    /// only once written to disk since the launcher waits for that reply.
    pub(super) fn answer_launch_restart(&mut self, request: String) {
        let targets = self.restart_notice_targets();
        let session = current_seeddesk_session();
        let store = self.chat_store.clone();
        let answered = request.clone();
        let queued = self.filesystem(
            format!("launch-restart-{request}"),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                let armed = write_restart_notices(&store, &targets, session.as_deref());
                if let Err(error) = store.answer_launch_restart(&answered, armed.len()) {
                    let _ = diagnostic_line(format!(
                        "mutator_launch_restart_unanswered reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
                (answered, armed)
            },
            |window, (request, armed)| window.launch_restart_armed(&request, armed),
        );
        if queued.is_ok() {
            self.launch_restart = Some(LaunchRestartArming {
                request,
                armed: None,
                withdrawn: false,
            });
        }
        self.disk_error(queued);
    }

    fn launch_restart_armed(&mut self, request: &str, armed: Vec<ArmedRestartNotice>) {
        let _ = diagnostic_line(format!(
            "mutator_launch_restart_armed chats={}\n",
            armed.len()
        ));
        let Some(held) = self
            .launch_restart
            .as_mut()
            .filter(|held| held.request == request)
        else {
            // A later launch's request has replaced this one, and its notices
            // are written over these.
            return;
        };
        if held.withdrawn {
            self.launch_restart = None;
            self.queue_disarm_exact_restart_notices(armed);
        } else {
            held.armed = Some(armed);
        }
    }

    /// The launch that made `request` came back, and this window is still
    /// running, so nothing replaced the session: take back what was written.
    pub(super) fn withdraw_launch_restart(&mut self, request: &str) {
        let Some(held) = self
            .launch_restart
            .as_mut()
            .filter(|held| held.request == request)
        else {
            return;
        };
        let _ = diagnostic_line("mutator_launch_restart_withdrawn\n".to_owned());
        match held.armed.take() {
            Some(armed) => {
                self.launch_restart = None;
                self.queue_disarm_exact_restart_notices(armed);
            }
            None => held.withdrawn = true,
        }
    }

    fn queue_disarm_exact_restart_notices(&mut self, armed: Vec<ArmedRestartNotice>) {
        if armed.is_empty() {
            return;
        }
        let store = self.chat_store.clone();
        let queued = self.filesystem(
            "restart-disarm".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || disarm_exact_restart_notices(&store, &armed),
            |_, ()| {},
        );
        self.disk_error(queued);
    }

    pub(super) fn cancel_restart_confirmation(&mut self) {
        if !self.restart_confirmation {
            return;
        }
        self.restart_confirmation = false;
        if self.notice.as_ref().is_some_and(|notice| {
            RESTART_CONFIRMATION_KEYS
                .iter()
                .any(|key| notice.is_navigation(key))
                || matches!(
                    notice.raw_text(),
                    Some(RESTART_CONFIRMATION | RESTART_BUILD_CONFIRMATION)
                )
        }) {
            self.notice = None;
        }
        self.frames.invalidate();
        let _ = diagnostic_line("mutator_restart_confirmation_cancelled\n".to_owned());
    }

    pub(super) fn poll_restart_request(&mut self) {
        if let Some(outcome) = self.workers.restart_probe.reload.poll() {
            if let Err(error) = outcome {
                self.notice = Some(Notice::navigation_detail(
                    "notice.reload_failed",
                    error.clone(),
                ));
            }
            self.workers.restart_probe.next_check = seeddesk_core::clock::behaviour();
            self.frames.invalidate();
        }
        if !self.restart_request_pending {
            return;
        }
        let Ok(result) = self.workers.restart_request_receiver.try_recv() else {
            return;
        };
        self.restart_request_pending = false;
        self.notice = match result.outcome {
            Ok(status) if status.success() => None,
            // Since a successful session replacement kills this window, any status returned here
            // means the previous version is still running on screen.
            Ok(_) => Some(Notice::navigation_text("notice.restart_failed")),
            Err(error) => Some(Notice::navigation_detail(
                "notice.restart_send_failed",
                error.to_string(),
            )),
        };
        // A successful return needs fresh facts, not a failure-coloured notice.
        self.workers.restart_probe.next_check = seeddesk_core::clock::behaviour();
        self.frames.invalidate();
        let _ = diagnostic_line("mutator_restart_request_returned\n".to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_chat_store;

    fn targets(store: &ChatStore) -> Vec<RestartNoticeTarget> {
        let _ = store;
        vec![RestartNoticeTarget {
            identity: "00000000000000000000000000000021".to_owned(),
            model: AgentModel::ClaudeOpus,
        }]
    }

    #[test]
    fn account_restart_requests_the_exact_build_without_authorization() {
        let head = "a".repeat(40);
        let command = restart_command_for(
            Path::new("/account/controller"),
            Path::new("/checkout"),
            &head,
        );
        assert_eq!(command.get_program(), "/account/controller");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "account-restart",
                "--project-root",
                "/checkout",
                "--expected-head",
                head.as_str()
            ]
        );
    }

    #[test]
    fn a_refused_restart_takes_back_exactly_what_it_armed() {
        let (_temporary, store) = test_chat_store();
        let targets = targets(&store);
        let notice_path = store.restart_notice_path(&targets[0].identity);
        let mut refuses = Command::new("/bin/sh");
        refuses.arg("-c").arg(format!(
            "test -e {} || exit 3; exit 126",
            notice_path.display()
        ));
        let mut answered = None;
        run_restart_request(
            &store,
            &targets,
            Some("the-session-that-asked"),
            refuses,
            Duration::ZERO,
            |outcome| answered = Some(outcome),
        );
        let code = answered.expect("the window is always answered").unwrap();
        assert_eq!(
            code.code(),
            Some(126),
            "the notice has to be on disk before the restart is requested"
        );
        assert_eq!(
            store.read_restart_notice(&targets[0].identity).unwrap(),
            None,
            "a restart that did not happen owes nobody a message"
        );
    }

    #[test]
    fn nothing_is_armed_when_no_session_can_be_named() {
        let (_temporary, store) = test_chat_store();
        let targets = targets(&store);
        assert!(arm_restart_notices(&store, &targets, None).is_empty());
        assert_eq!(
            store.read_restart_notice(&targets[0].identity).unwrap(),
            None
        );
        assert_eq!(
            arm_restart_notices(&store, &targets, Some("run-1")),
            vec![targets[0].identity.clone()]
        );
        let armed = store
            .read_restart_notice(&targets[0].identity)
            .unwrap()
            .expect("armed");
        assert_eq!(armed.session, "run-1");
        assert_eq!(armed.model, AgentModel::ClaudeOpus);
    }

    #[test]
    fn a_refused_restart_preserves_a_newer_requests_notice() {
        let (_temporary, store) = test_chat_store();
        let targets = targets(&store);
        let mut refuses = Command::new("/bin/sh");
        refuses.args(["-c", "exit 126"]);
        let mut newer = None;
        run_restart_request(
            &store,
            &targets,
            Some("first-session"),
            refuses,
            Duration::ZERO,
            |outcome| {
                assert_eq!(outcome.unwrap().code(), Some(126));
                let first = store
                    .read_restart_notice(&targets[0].identity)
                    .unwrap()
                    .unwrap();
                let armed = write_restart_notices(&store, &targets, Some("next-session"));
                assert_ne!(armed[0].notice, first.id);
                newer = store.read_restart_notice(&targets[0].identity).unwrap();
            },
        );
        assert!(newer.is_some());
        assert_eq!(
            store.read_restart_notice(&targets[0].identity).unwrap(),
            newer
        );
    }

    #[test]
    fn startup_loads_all_old_and_same_session_notices() {
        let (_temporary, store) = test_chat_store();
        let mut due = BTreeSet::new();
        let mut armed = BTreeSet::new();
        for number in 1..=300 {
            let identity = format!("{number:032x}");
            let session = if number % 3 == 0 { "current" } else { "old" };
            store
                .write_restart_notice(
                    &identity,
                    &DurableRestartNotice::new(session, AgentModel::ClaudeOpus),
                )
                .unwrap();
            if session == "old" {
                due.insert(identity);
            } else {
                armed.insert(identity);
            }
        }
        let notices = RestartNotices::load(&store, Some("current"));
        assert_eq!(notices.due.keys().cloned().collect::<BTreeSet<_>>(), due);
        assert_eq!(notices.armed, armed);
        assert_eq!(MAX_RESTART_RESUMES_AT_ONCE, 2);
        assert_eq!(store.list_restart_notices().unwrap().len(), 300);
    }

    #[test]
    fn a_chat_is_resumed_as_whoever_was_answering_it() {
        assert_eq!(
            restart_notice_model(ChatAgent::chosen(AgentModel::CodexSol), None),
            Some(AgentModel::CodexSol),
            "a chat with one agent is resumed as that agent"
        );
        assert_eq!(
            restart_notice_model(ChatAgent::Mixed, Some(AgentModel::ClaudeOpus)),
            Some(AgentModel::ClaudeOpus),
            "a mixed chat is resumed as the model that held the turn"
        );
        assert_eq!(
            restart_notice_model(ChatAgent::Mixed, None),
            None,
            "a mixed chat nobody was answering had no turn to interrupt"
        );
    }

    #[test]
    fn only_a_chat_nothing_answers_for_is_taken_up_again() {
        let live = SharedLiveness::Live {
            status: "ready".to_owned(),
            accepts_handover: true,
            submission_fenced: false,
        };
        assert_eq!(
            restart_resume_action(false, false, &SharedLiveness::Dormant),
            RestartResumeAction::Start
        );
        assert_eq!(
            restart_resume_action(false, false, &live),
            RestartResumeAction::Done,
            "a host that answers read the same notice when it opened"
        );
        assert_eq!(
            restart_resume_action(false, true, &SharedLiveness::Dormant),
            RestartResumeAction::Wait,
            "a chat already starting must not be started twice"
        );
        assert_eq!(
            restart_resume_action(false, false, &SharedLiveness::Unknown),
            RestartResumeAction::Wait,
            "nothing has proved yet whether a host answers"
        );
        assert_eq!(
            restart_resume_action(true, false, &SharedLiveness::Dormant),
            RestartResumeAction::Retire,
            "an archived chat is giving its host up rather than taking one"
        );
    }

    #[test]
    fn a_restart_startup_never_starts_a_model_before_its_message_exists() {
        assert!(
            FrontendHostStartPurpose::RestartNotice.defers_the_provider(),
            "the host queues the restart message first and starts the model for it"
        );
    }

    #[test]
    fn restart_confirmation_names_the_effect_on_running_apps() {
        assert!(RESTART_CONFIRMATION.contains("closes every running app"));
        assert!(RESTART_CONFIRMATION.contains("Confirm restart"));
    }
    #[test]
    fn restart_queue_reaches_the_old_prefix_tail_with_only_two_starts_pending() {
        seeddesk_test_seal::seal_test!();
        let (temp, repo) = crate::tests_prelude::test_repository();
        let mut h = crate::frontend::headless::HeadlessMutator::open_with_guardian(temp, repo);
        for number in 1..=300 {
            h.mutator
                .chat_store
                .write_restart_notice(
                    &format!("{number:032x}"),
                    &DurableRestartNotice::new("old-session", AgentModel::CodexSol61),
                )
                .unwrap();
        }
        for number in [1, 2, 300] {
            let at = h.store_chat(&format!("{number:032x}"));
            h.mutator.chats[at].shared.liveness = SharedLiveness::Dormant;
        }
        h.mutator.restart_notices =
            RestartNotices::load(&h.mutator.chat_store, Some("new-session"));
        h.mutator.resume_interrupted_chats();
        h.settle_filesystem();
        let first = h.guardian_request().unwrap();
        let second = h.guardian_request().unwrap();
        assert!(h.guardian_request().is_none());
        assert_eq!(
            h.mutator
                .chats
                .iter()
                .filter(|entry| entry.shared.host_start_pending)
                .count(),
            2
        );
        h.refuse_guardian(first);
        h.mutator.resume_interrupted_chats();
        h.settle_filesystem();
        let tail = h.guardian_request().unwrap();
        assert_eq!(tail.identity, format!("{:032x}", 300));
        assert!(h.guardian_request().is_none());
        assert_eq!(
            h.mutator
                .chats
                .iter()
                .filter(|entry| entry.shared.host_start_pending)
                .count(),
            2
        );
        h.refuse_guardian(second);
        h.refuse_guardian(tail);
    }

    #[test]
    fn four_restart_start_failures_keep_the_notice_and_report_the_failure() {
        seeddesk_test_seal::seal_test!();
        let (temp, repo) = crate::tests_prelude::test_repository();
        let mut h = crate::frontend::headless::HeadlessMutator::open_with_guardian(temp, repo);
        let id = "00000000000000000000000000000300";
        let at = h.store_chat(id);
        h.mutator.chats[at].shared.liveness = SharedLiveness::Dormant;
        let notice = DurableRestartNotice::new("old-session", AgentModel::CodexSol61);
        h.mutator
            .chat_store
            .write_restart_notice(id, &notice)
            .unwrap();
        h.mutator.restart_notices =
            RestartNotices::load(&h.mutator.chat_store, Some("new-session"));
        for attempt in 1..=4 {
            h.mutator.resume_interrupted_chats();
            h.settle_filesystem();
            let request = h.guardian_request().unwrap();
            h.refuse_guardian(request);
            if attempt < 4 {
                let next = h.mutator.restart_notices.due[id].next_attempt;
                h.advance(next.saturating_duration_since(seeddesk_core::clock::behaviour()));
            }
        }
        assert!(!h.mutator.restart_notices.due.contains_key(id));
        assert_eq!(
            h.mutator.chat_store.read_restart_notice(id).unwrap(),
            Some(notice)
        );
        assert!(h.mutator.chats[at]
            .shared
            .reported_failure
            .as_ref()
            .unwrap()
            .0
            .contains("could not be started again"));
        h.mutator.resume_interrupted_chats();
        assert!(h.guardian_request().is_none());
    }

    #[test]
    fn loading_a_saved_wait_schedules_its_host_without_a_restart_notice() {
        let (_temporary, store) = test_chat_store();
        let id = "00000000000000000000000000000301";
        let wait = crate::restart_wait::DurableRestartWait {
            id: "00000000000000000000000000000302".into(),
            model: AgentModel::CodexSol61,
            commit: None,
            called_session: "old-session".into(),
            timer: None,
            woke: None,
            running: crate::restart_wait::RunningSession {
                session: "old-session".into(),
                ..Default::default()
            },
        };
        store.write_restart_wait(id, &wait).unwrap();
        let notices = RestartNotices::load(&store, Some("new-session"));
        assert!(notices.due.contains_key(id));
        assert!(notices.armed.is_empty());
        assert!(store.read_restart_notice(id).unwrap().is_none());
        assert_eq!(store.read_restart_wait(id).unwrap(), Some(wait));
    }

    #[test]
    fn a_failed_providers_unspent_continuation_is_recovered_without_a_restart_notice() {
        seeddesk_test_seal::seal_test!();
        let (temp, repo) = crate::tests_prelude::test_repository();
        let mut h = crate::frontend::headless::HeadlessMutator::open_with_guardian(temp, repo);
        let id = "00000000000000000000000000000303";
        let at = h.store_chat(id);
        h.mutator.chats[at].shared.liveness = SharedLiveness::Dormant;
        h.mutator.chats[at].chat.status = ChatStatus::Failed("Codex resume failed".into());
        let queued = crate::QueuedMessageRecord::Instruction {
            item: "gate-result:failed-resume".into(),
            text: "The gate finished. Continue the task.".into(),
            recorded: true,
            prompt: None,
            carried: Vec::new(),
            dispatch_unknown: crate::ProviderDispatchState::Ready,
        };
        h.mutator
            .chat_store
            .write_chat_queued(id, &[queued])
            .unwrap();
        h.mutator.restart_notices =
            RestartNotices::load(&h.mutator.chat_store, Some("new-session"));
        assert!(h.mutator.restart_notices.due.contains_key(id));
        assert!(h
            .mutator
            .chat_store
            .read_restart_notice(id)
            .unwrap()
            .is_none());
        h.mutator.resume_interrupted_chats();
        h.settle_filesystem();
        let request = h.guardian_request().unwrap();
        assert_eq!(request.identity, id);
        assert!(matches!(
            request.operation,
            FrontendGuardianOperation::Start {
                purpose: FrontendHostStartPurpose::RestartNotice,
                ..
            }
        ));
        h.refuse_guardian(request);
        h.mutator.resume_interrupted_chats();
        assert!(
            h.guardian_request().is_none(),
            "startup retries keep their backoff"
        );
    }

    #[test]
    fn a_stopped_or_archived_chat_is_not_restarted_for_its_old_outbox() {
        seeddesk_test_seal::seal_test!();
        let (temp, repo) = crate::tests_prelude::test_repository();
        let mut h = crate::frontend::headless::HeadlessMutator::open_with_guardian(temp, repo);
        let id = "00000000000000000000000000000304";
        let at = h.store_chat(id);
        h.mutator.chats[at].shared.liveness = SharedLiveness::Dormant;
        let queued = crate::QueuedMessageRecord::Instruction {
            item: "gate-result:stopped".into(),
            text: "Continue the task.".into(),
            recorded: true,
            prompt: None,
            carried: Vec::new(),
            dispatch_unknown: crate::ProviderDispatchState::Ready,
        };
        h.mutator
            .chat_store
            .write_chat_queued(id, &[queued])
            .unwrap();
        // Stop retires its outbox before releasing the host.
        h.mutator.chat_store.write_chat_queued(id, &[]).unwrap();
        h.mutator.restart_notices =
            RestartNotices::load(&h.mutator.chat_store, Some("new-session"));
        assert!(!h.mutator.restart_notices.due.contains_key(id));
        // Even an old unspent record never starts an archived chat.
        h.mutator
            .chat_store
            .write_chat_queued(
                id,
                &[crate::QueuedMessageRecord::Instruction {
                    item: "gate-result:archived".into(),
                    text: "Continue the task.".into(),
                    recorded: true,
                    prompt: None,
                    carried: Vec::new(),
                    dispatch_unknown: crate::ProviderDispatchState::Ready,
                }],
            )
            .unwrap();
        h.mutator.chats[at].chat.archived = true;
        h.mutator.restart_notices =
            RestartNotices::load(&h.mutator.chat_store, Some("new-session"));
        h.mutator.resume_interrupted_chats();
        assert!(!h.mutator.restart_notices.due.contains_key(id));
        assert!(h.guardian_request().is_none());
    }
}
