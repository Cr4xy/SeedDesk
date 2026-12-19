//! Ordered disk transactions. Only the returned projection runs on Wayland.
use super::*;
use smithay_client_toolkit::reexports::calloop::ping::{make_ping, Ping};

pub(crate) use seeddesk_mutator_locale::progress::ProgressLabel;

/// What a transaction's completion may change in the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach {
    /// Anything, the chats' models among them, so the window reconciles
    /// every chat after it and draws again.
    Models,
    /// Changes only the requesting panel and invalidates the frame without reconciling every chat,
    /// avoiding full-roster churn on periodic panel reads.
    Panel,
}

pub(super) struct Completion {
    reach: Reach,
    apply: Box<dyn FnOnce(&mut Mutator) + Send>,
}
type Work = Box<dyn FnOnce() -> Completion + Send>;
const CAPACITY: usize = 128;

/// 500ms delay before a pending save claims the header, avoiding single-frame status flicker on
/// typical few-millisecond saves.
const LABEL_DELAY: Duration = Duration::from_millis(500);

/// How long a label, once it took the header, keeps it, even when its
/// transaction finished sooner, so that it is never there for a single frame.
const LABEL_MINIMUM: Duration = Duration::from_millis(500);

pub(super) struct Filesystem {
    sender: SyncSender<(String, Work)>,
    receiver: Receiver<(String, Completion)>,
    pending: BTreeMap<String, PendingKey>,
    outstanding: usize,
    /// The label the header shows, and since when; see [`LABEL_DELAY`].
    shown: Option<(ProgressLabel, Instant)>,
    pub(super) close_requested: bool,
}

struct PendingKey {
    count: usize,
    label: ProgressLabel,
    /// When the oldest of them was admitted: the reader has been waiting on
    /// this key since then.
    admitted: Instant,
}

#[cfg(test)]
pub(super) struct FilesystemExecutor {
    requests: Receiver<(String, Work)>,
    results: mpsc::Sender<(String, Completion)>,
}

#[cfg(test)]
impl FilesystemExecutor {
    pub(super) fn execute_next(&self) -> Option<(String, Completion)> {
        let (key, work) = self.requests.try_recv().ok()?;
        Some((key, work()))
    }

    pub(super) fn deliver(&self, completion: (String, Completion)) {
        self.results.send(completion).unwrap();
    }
}

impl Filesystem {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending
            .values()
            .filter(|pending| !pending.label.is_empty())
            .map(|pending| pending.admitted + LABEL_DELAY)
            .chain(self.shown.as_ref().map(|(_, since)| *since + LABEL_MINIMUM))
            .filter(|deadline| *deadline > seeddesk_core::clock::behaviour())
            .min()
    }

    #[cfg(test)]
    pub(super) fn manual() -> (Self, FilesystemExecutor) {
        let (sender, requests) = mpsc::sync_channel(CAPACITY);
        let (results, receiver) = mpsc::channel();
        (
            Self {
                sender,
                receiver,
                pending: BTreeMap::new(),
                outstanding: 0,
                shown: None,
                close_requested: false,
            },
            FilesystemExecutor { requests, results },
        )
    }

    pub(super) fn start(event_loop: &EventLoop<'static, Mutator>) -> Result<Self> {
        let (ping, source) = make_ping()?;
        event_loop
            .handle()
            .insert_source(source, |_, _, window| {
                window.poll_filesystem();
            })
            .map_err(|error| anyhow::anyhow!("register filesystem completions: {error}"))?;
        Self::with_ping(ping)
    }

    fn with_ping(ping: Ping) -> Result<Self> {
        let (sender, requests) = mpsc::sync_channel::<(String, Work)>(CAPACITY);
        let (results, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("mutator-filesystem".to_owned())
            .spawn(move || {
                while let Ok((key, work)) = requests.recv() {
                    let completed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                        .unwrap_or_else(|_| Completion { reach: Reach::Models, apply: Box::new(|window: &mut Mutator| {
                            window.notice = Some(Notice::navigation_text("notice.a_background_save_stopped_unexpectedly_its_outco_924aa2"));
                        }) });
                    if results.send((key, completed)).is_err() {
                        break;
                    }
                    ping.ping();
                }
            })
            .context("start Mutator filesystem worker")?;
        Ok(Self {
            sender,
            receiver,
            pending: BTreeMap::new(),
            outstanding: 0,
            shown: None,
            close_requested: false,
        })
    }

    pub(super) fn is_idle(&self) -> bool {
        self.outstanding == 0
    }

    pub(super) fn remaining_capacity(&self) -> usize {
        CAPACITY.saturating_sub(self.outstanding)
    }

    pub(super) fn pending(&self, key: &str) -> bool {
        self.pending.contains_key(key)
    }
    pub(super) fn pending_for_chat(&self, identity: &str) -> bool {
        self.pending.keys().any(|key| {
            key.rsplit_once(':')
                .is_some_and(|(_, target)| target == identity)
        })
    }
    /// Header text for pending disk work: shows closing status immediately when waiting on saves
    /// before close, otherwise the label settled by reveal_label.
    pub(super) fn label(&self) -> Option<&'static str> {
        if self.close_requested {
            Some(crate::localization::text("progress.Saving before closing…"))
        } else {
            self.shown.map(|(label, _)| label.text())
        }
    }

    /// The label any pending transaction carries, however briefly it has
    /// been pending: whether work claims the header at all, which periodic
    /// reads and background housekeeping never may.
    #[cfg(test)]
    pub(super) fn carried_label(&self) -> Option<&'static str> {
        self.pending
            .values()
            .map(|pending| pending.label.text())
            .find(|label| !label.is_empty())
    }

    fn admit(&mut self, key: String, label: ProgressLabel, now: Instant) {
        self.pending
            .entry(key)
            .and_modify(|pending| pending.count += 1)
            .or_insert(PendingKey {
                count: 1,
                label,
                admitted: now,
            });
        self.outstanding += 1;
    }

    fn complete(&mut self, key: &str) {
        let pending = self.pending.get_mut(key).expect("admitted disk operation");
        pending.count -= 1;
        if pending.count == 0 {
            self.pending.remove(key);
        }
        self.outstanding -= 1;
    }

    /// Updates the header label at now, enforcing LABEL_DELAY before showing and LABEL_MINIMUM once
    /// shown; returns whether it changed.
    pub(super) fn reveal_label(&mut self, now: Instant) -> bool {
        if self
            .shown
            .is_some_and(|(_, since)| now.saturating_duration_since(since) < LABEL_MINIMUM)
        {
            return false;
        }
        let due = self
            .pending
            .values()
            .filter(|pending| {
                !pending.label.is_empty()
                    && now.saturating_duration_since(pending.admitted) >= LABEL_DELAY
            })
            .min_by_key(|pending| pending.admitted)
            .map(|pending| pending.label);
        if due == self.shown.map(|(label, _)| label) {
            return false;
        }
        self.shown = due.map(|label| (label, now));
        true
    }
}

pub(super) const ADMISSION_RETRY_INSTRUCTION: &str = "Wait for them to finish and try again.";

impl Mutator {
    /// Admit bounded work before taking anything out of its field.
    /// The worker keeps transactions in arrival order, including their reads,
    /// locks, file/directory syncs and cleanup. No lock is carried back to UI.
    pub(super) fn filesystem<T: Send + 'static>(
        &mut self,
        key: String,
        label: ProgressLabel,
        work: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&mut Self, T) + Send + 'static,
    ) -> Result<bool> {
        self.filesystem_reaching(Reach::Models, key, label, work, complete)
    }

    fn filesystem_reaching<T: Send + 'static>(
        &mut self,
        reach: Reach,
        key: String,
        label: ProgressLabel,
        work: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&mut Self, T) + Send + 'static,
    ) -> Result<bool> {
        ensure!(
            self.workers.filesystem.outstanding < CAPACITY,
            "Mutator is still saving earlier changes. {ADMISSION_RETRY_INSTRUCTION}"
        );
        let job: Work = Box::new(move || {
            let result = work();
            Completion {
                reach,
                apply: Box::new(move |window| complete(window, result)),
            }
        });
        self.workers
            .filesystem
            .sender
            .try_send((key.clone(), job))
            .map_err(|_| {
                anyhow::anyhow!(
                    "Mutator could not queue the filesystem operation; nothing was changed"
                )
            })?;
        self.workers
            .filesystem
            .admit(key, label, seeddesk_core::clock::behaviour());
        // A panel's silent reading shows nothing while it is pending.
        if reach == Reach::Models {
            self.frames.invalidate();
        }
        Ok(true)
    }

    pub(super) fn poll_filesystem(&mut self) {
        for _ in 0..CAPACITY {
            let Ok((key, complete)) = self.workers.filesystem.receiver.try_recv() else {
                break;
            };
            let _operation = self.operation_span(Operation::FilesystemCompletion);
            self.workers.filesystem.complete(&key);
            (complete.apply)(self);
            if complete.reach == Reach::Models {
                self.models_changed();
                self.readiness.drafts = true;
            }
            // A failed save must remain visible, especially when it leaves
            // the only copy of an edit in a field. A later explicit close
            // can still dismiss the window after the reader sees it.
            if self.notice.is_some()
                || self.settings.error.is_some()
                || !self.settings.provider_errors.is_empty()
                || self.template_store_error.is_some()
                || self
                    .new_app
                    .as_ref()
                    .is_some_and(|form| form.error.is_some())
                || matches!(
                    self.template_dialog,
                    Some(
                        TemplateDialog::Naming { error: Some(_), .. }
                            | TemplateDialog::Choosing { error: Some(_), .. }
                    )
                )
            {
                self.workers.filesystem.close_requested = false;
            }
            if complete.reach == Reach::Models {
                self.frames.invalidate();
            }
        }
        self.progress_deferred_broadcast_preparations();
        self.prepare_wishlist_detail();
        // Every turn of the window polls here, so a transaction that has kept
        // the reader waiting brings its label up within a turn of becoming
        // due, and a label that has stood long enough goes the same way.
        if self
            .workers
            .filesystem
            .reveal_label(seeddesk_core::clock::behaviour())
        {
            self.frames.invalidate();
        }
        self.progress_window_close();
    }

    pub(super) fn filesystem_once<T: Send + 'static>(
        &mut self,
        key: String,
        label: ProgressLabel,
        work: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&mut Self, T) + Send + 'static,
    ) -> Result<bool> {
        if self.workers.filesystem.pending(&key) {
            return Ok(false);
        }
        self.filesystem(key, label, work, complete)
    }

    pub(super) fn panel_reading_once<T: Send + 'static>(
        &mut self,
        key: String,
        work: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&mut Self, T) + Send + 'static,
    ) -> Result<bool> {
        if self.workers.filesystem.pending(&key) {
            return Ok(false);
        }
        self.filesystem_reaching(Reach::Panel, key, ProgressLabel::silent(), work, complete)
    }

    pub(super) fn disk_error(&mut self, result: Result<bool>) {
        if let Err(error) = result {
            self.notice = Some(Notice::raw(format!("{error:#}")));
            self.frames.invalidate();
        }
    }
}

impl Mutator {
    pub(super) fn refresh_accounts(&mut self, provider: crate::AccountProvider) -> Result<()> {
        self.change_account(provider, |_| Ok(()))
    }

    pub(super) fn change_account(
        &mut self,
        provider: crate::AccountProvider,
        change: impl FnOnce(&crate::AccountsStore) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        self.filesystem(
            format!("accounts:{}", provider.diagnostic_name()),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Updating accounts…"),
            move || {
                let store = crate::AccountsStore::discover(provider)?;
                change(&store)?;
                store.read()
            },
            move |window, result| match result {
                Ok(accounts) => {
                    window
                        .settings
                        .accounts
                        .get_mut(provider)
                        .adopt_accounts(accounts);
                    window.settings.provider_scroll = window
                        .settings
                        .provider_scroll
                        .min(crate::account_scroll_limit(&window.settings, provider));
                    window.readiness.usage = true;
                    window.next_usage_refresh = seeddesk_core::clock::behaviour();
                }
                Err(error) => {
                    window.settings.error = Some(crate::ui::view::panels_localization::notice(
                        "field.error.018",
                        &[],
                        Some(format!("{:#}", error)),
                    ))
                }
            },
        )?;
        Ok(())
    }
}

/// Complete the retained chat transaction before exposing the row to input.
pub(super) fn create_retained_chat(
    store: &ChatStore,
    agent: ChatAgent,
    id: u64,
    workspace: ChatWorkspace,
    repair: Option<MutatorRepairBinding>,
    attachment_bundle: Option<PublishedAttachmentBundle>,
) -> Result<ChatEntry> {
    let retained_path = workspace.directory.clone();
    let identity = workspace.identity.clone();
    let branch = workspace.branch.clone();
    let base_branch = workspace.base_branch.clone();
    let base_oid = workspace.base_oid.clone();
    let created_unix_ms = now_unix_ms();
    // A chat created with its worktrees open says so before it is published,
    // so its first host takes them up rather than starting without.
    for record in workspace.created_worktree_records()? {
        store
            .write_chat_worktree(&identity, &record)
            .with_context(|| {
                format!(
                    "record the new chat's worktree; it is retained at {}",
                    workspace.path.display()
                )
            })?;
    }
    let recorder = store
        .create_recorder(&TranscriptRecord::Created {
            schema: CHAT_LOG_SCHEMA,
            uuid: identity.clone(),
            chat: id,
            agent: Some(agent),
            backend: None,
            model: None,
            branch: branch.clone(),
            worktree: retained_path.clone(),
            base_branch: base_branch.clone(),
            base_oid: base_oid.clone(),
            workspace_deferred: false,
            worktrees_on_demand: workspace.layout == crate::WorkspaceLayout::Workspace,
            created_unix_ms,
            repair: repair.clone().map(Box::new),
            duplicated_from: None,
            duplicated_messages: None,
            duplicate_request_id: None,
        })
        .with_context(|| {
            format!(
                "record the chat in the shared history store; \
                     the worktree is retained at {}",
                retained_path.display()
            )
        })?;
    let publication = recorder.publication;
    let transcript_path = recorder.path.clone();
    let loaded = open_chat_log(&transcript_path)?
        .context("new retained chat has no complete identity record")?;
    let mut entry = shared_entry_from_log(store, loaded);
    let shared = &mut entry.shared;
    if publication == TranscriptPublication::Pending {
        shared.liveness = SharedLiveness::PublicationPending {
            launch_after_publication: true,
            next_retry: seeddesk_core::clock::behaviour(),
            problem: "the final history name is not durable yet; retrying automatically".to_owned(),
        };
    }
    // Releasing the stage lock allows this window's bounded retry and any
    // other window's janitor to finish the already-committed intent.
    drop(recorder);
    if let Some(attachment_bundle) = attachment_bundle {
        if let Err(error) = attachment_bundle.commit() {
            // Bundle and chat are already committed; ignore failure here since the janitor cleans
            // up the marker.
            let _ = diagnostic_line(format!(
                "mutator_attachment_bundle_retirement_deferred chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    let event = if publication == TranscriptPublication::Pending {
        "mutator_chat_publication_pending"
    } else {
        "mutator_chat_created"
    };
    // The retained transaction has finished; host startup is admitted later.
    let _ = diagnostic_line(format!(
        "{event} chat={id} identity={identity} backend={} model={} frontend_pid={} host_pid=0 worktree={} branch={branch} base_branch={base_branch} base_oid={base_oid}\n",
        agent.diagnostic_backend(), agent.diagnostic_model(), std::process::id(), retained_path.display(),
    ));
    Ok(entry)
}

impl Mutator {
    pub(super) fn adopt_created_chat(
        &mut self,
        entry: ChatEntry,
        select: bool,
        launch: bool,
    ) -> Option<usize> {
        let identity = entry.identity().to_owned();
        self.adopt_discovered_chat(&identity, entry);
        let index = self
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)?;
        self.finish_adopted_chat(index, select, launch);
        Some(index)
    }

    /// Select and launch a newly created or duplicated chat once it is listed,
    /// whether this window loaded it directly or the shared store watcher
    /// discovered it first.
    pub(super) fn finish_adopted_chat(&mut self, index: usize, select: bool, launch: bool) {
        if select {
            self.transition_active_chat(Some(index));
            self.manager_open = false;
            self.manager_detail = None;
            self.settings_open = false;
            self.archive_open = false;
            self.ensure_active_chat_visible();
            self.restart_caret();
        }
        if matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::PublicationPending { .. }
        ) {
            self.poll_pending_chat_publications();
        } else if launch {
            if let Err(error) = self.start_chat_host(index, FrontendHostStartPurpose::NewChat) {
                self.report_chat_failure(
                    index,
                    format!("The chat is saved, but its agent could not be started: {error:#}"),
                );
            }
        }
        self.frames.invalidate();
    }
}

pub(crate) use seeddesk_mutator_paint::FrontendThread;

#[cfg(test)]
#[path = "filesystem_tests.rs"]
mod tests;
