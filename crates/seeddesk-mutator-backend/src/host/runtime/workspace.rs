use super::{
    ChatHostRuntime, ChatSession, AWAITED_CHAT_PROBE_LIFETIME, MAX_CATALOG_CHAT_LOG_OPENS_PER_PASS,
    MAX_CATALOG_CHAT_LOG_OPEN_TIME, WORKSPACE_REFRESH_INTERVAL,
};
use crate::events::mpsc::SyncSender;
#[cfg(feature = "fault-injection")]
use crate::hold_slow_mutator_observation;
use crate::{
    agent_is_working, build_input_stamp, candidate_claims_active_preview, count_base_advance,
    diagnostic_line, inspect_build_readiness, merge_conflict_status_clause, mutator_panic_detail,
    open_chat_log_with_pending_limit, refresh_incoming_merge_forecast, BaseAdvance,
    BrokerBuildState, BuildInputStamp, BuildReadiness, CandidateAction, CandidateRequest,
    ChatMergeIndicator, ChatSpend, ChatStore, ChatWorkspace, DiagnosticConsentWire,
    DurableHostStop, GuardianHostedChatDescriptor, HotReloadEligibility, IncomingMergeForecast,
    LoadedChatLog, MergeRepairState, MessageDisposition, PreparedChatConsentWire, PreparedFleet,
    PreparedMessagesRead, StartAccounts, WorkspaceAssessment, MAX_CHAT_TAIL_READ_BYTES_PER_POLL,
};
use anyhow::{bail, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::Instant,
};

pub enum WorkspaceObservation {
    Local {
        // Keep observations small as the independently classified workspace
        // gains evidence such as its root-code paths.
        assessment: Box<WorkspaceAssessment>,
        build_input_stamp: BuildInputStamp,
        build_readiness: BuildReadiness,
        build_state_revision: u64,
        /// Advisory trial merge against incoming work, or None if unmeasured; never used for
        /// authorization, and boxed so rare conflict lists do not widen channel observations.
        incoming_merge_forecast: Option<Box<IncomingMergeForecast>>,
    },
    Shared {
        base_advance: BaseAdvance,
        build_proof_available: bool,
    },
}

pub struct WorkspaceObservationResult {
    pub serial: u64,
    pub chat_identity: String,
    pub workspace_path: PathBuf,
    pub workspace_epoch: Option<u64>,
    pub outcome: Result<WorkspaceObservation>,
    pub spend_observation: Option<(ChatSpend, crate::SpendObservation)>,
    /// Whether every part of the observation reached an answer. One that
    /// did not is repeated at the next request, as every observation was.
    pub settled: bool,
    /// The chat's worktrees standing away from its branch, when the worker
    /// could read where they stand.
    pub checkout_departures: Option<Vec<crate::CheckoutDeparture>>,
}

#[derive(Clone, Copy, Debug)]
pub struct HostWorkspaceObservationPending {
    pub serial: u64,
    pub workspace_epoch: u64,
    pub provider_turn_epoch: u64,
    pub required_before_dispatch: bool,
}

#[derive(Clone)]
pub struct ChatSidecarQuery {
    pub identity: String,
    pub revision: u64,
    pub transcript_publication_pending: bool,
    pub workspace_path: PathBuf,
    pub workspace_present: bool,
    /// The chat's directory is a workspace, whose worktree record says
    /// whether it opened its worktree.
    pub worktrees_on_demand: bool,
    pub owner_socket: Option<PathBuf>,
    pub custom_name: Option<String>,
    pub archived: bool,
    pub deleting: bool,
    pub excuse: Option<crate::ChatExcuse>,
    pub high_priority: bool,
    pub side_queue: bool,
    pub auto_merge: bool,
    pub keep_worktree: bool,
    pub done: Option<crate::ChatDone>,
    pub coordinator: Option<crate::CoordinatorSetting>,
    /// The chat's Keep Going setting; one the store cannot read is off.
    pub keep_going: crate::KeepGoingSetting,
    /// The extra files and folders the chat was given; a list the store
    /// cannot read gives none.
    pub path_access: crate::ChatPathAccess,
    /// The record of the coordinator that started the chat; one the store
    /// cannot read is none.
    pub child: Option<crate::ChildSetting>,
    pub subtree_collapsed: bool,
    pub merged: Option<String>,
    pub order: Option<u32>,
    pub group: Option<String>,
    pub spend: ChatSpend,
    pub spend_persisted: ChatSpend,
    pub spend_availability: crate::SpendAvailability,
    pub fleet: PreparedFleet,
    pub start_accounts: StartAccounts,
    pub pending_diagnostic: Option<DiagnosticConsentWire>,
    pub pending_prepared_chat: Option<PreparedChatConsentWire>,
}

pub struct ChatSidecarObservation {
    pub restart_resume_needed: bool,
    pub subagent_limit: Option<crate::SubagentLimitSetting>,
    pub subagent_limit_pending: bool,
    pub query: ChatSidecarQuery,
    pub log_present: bool,
    pub workspace_present: bool,
    pub custom_name: Option<String>,
    pub archived: bool,
    pub deleting: bool,
    pub excuse: Option<crate::ChatExcuse>,
    pub high_priority: bool,
    pub side_queue: bool,
    pub auto_merge: bool,
    pub keep_worktree: bool,
    /// The chat's done mark; one the store cannot read is none.
    pub done: Option<crate::ChatDone>,
    /// The chat's coordinator setting; one the store cannot read is none.
    pub coordinator: Option<crate::CoordinatorSetting>,
    /// The chat's Keep Going setting; one the store cannot read is off.
    pub keep_going: crate::KeepGoingSetting,
    /// The extra files and folders the chat was given; a list the store
    /// cannot read gives none.
    pub path_access: crate::ChatPathAccess,
    /// The record of the coordinator that started the chat; one the store
    /// cannot read is none.
    pub child: Option<crate::ChildSetting>,
    /// Whether the store says the person folded the chats under this one
    /// away on the sidebar.
    pub subtree_collapsed: bool,
    /// The plan the chat's agent keeps, which only its host writes, so it is
    /// adopted whenever it differs; one the store cannot read is none.
    pub plan: Option<crate::plan::Plan>,
    /// What the chat last reported to its coordinator, which only its host
    /// writes; one the store cannot read is none.
    pub child_report: Option<crate::ChildReport>,
    pub merged: Option<String>,
    pub order: Option<u32>,
    /// The group the store says this chat stands in. Like the order it is
    /// queried back, because the reader may group, regroup and ungroup a
    /// chat from any window.
    pub group: Option<String>,
    /// The chat the store says prepared this one. Like a group it is never
    /// queried back: a window only ever learns a descent it has not seen yet.
    pub spawned_by: Option<String>,
    /// What the terminal that prepared the chat wrote to it and its host has
    /// not taken yet. The command writing it replaces the inbox beside the
    /// chat, which is what has a window read the chat's records again.
    pub terminal_messages: Vec<crate::question_routing::ParentMessage>,
    pub spend: ChatSpend,
    pub spend_persisted: ChatSpend,
    pub spend_availability: crate::SpendAvailability,
    pub prepared: PreparedMessagesRead,
    pub fleet: PreparedFleet,
    pub start_accounts: StartAccounts,
    pub owner: Option<(GuardianHostedChatDescriptor, bool, Option<String>)>,
    pub pending_diagnostic: Result<Option<DiagnosticConsentWire>, String>,
    pub pending_prepared_chat: Result<Option<PreparedChatConsentWire>, String>,
    pub worktree: Option<crate::ChatWorktreeRecord>,
    pub app_worktrees: Vec<crate::ChatWorktreeRecord>,
}

pub struct DiscoveredChatObservation {
    pub identity: String,
    pub path: PathBuf,
    pub outcome: Result<Option<LoadedChatCatalogEntry>>,
}

pub struct LoadedChatCatalogEntry {
    pub log: LoadedChatLog,
    pub records: ChatCatalogRecords,
}

/// Per-chat metadata (~30 small files plus an archived-workspace scan) preloaded on the discovery
/// worker within [MAX_CATALOG_CHAT_LOG_OPEN_TIME] so the window thread never stalls for tens of
/// seconds reading thousands of chats.
pub struct ChatCatalogRecords {
    pub custom_name: Option<String>,
    pub subagent_limit: Result<crate::SubagentLimitSetting, String>,
    pub subagent_limit_pending: bool,
    pub archived: bool,
    pub deleting: bool,
    pub excuse: Option<crate::ChatExcuse>,
    pub high_priority: bool,
    pub side_queue: bool,
    pub auto_merge: bool,
    pub keep_worktree: bool,
    pub done: Option<crate::ChatDone>,
    pub coordinator: Result<Option<crate::CoordinatorSetting>, String>,
    /// The Keep Going setting; one that cannot be read is off.
    pub keep_going: crate::KeepGoingSetting,
    /// The extra files and folders; a list that cannot be read gives none.
    pub path_access: crate::ChatPathAccess,
    pub child: Option<crate::ChildSetting>,
    pub quarantine: crate::QuarantineState,
    pub subtree_collapsed: bool,
    pub plan: Option<crate::plan::Plan>,
    pub child_report: Option<crate::ChildReport>,
    pub merged: Option<String>,
    pub order: Option<u32>,
    pub group: Option<String>,
    pub spawned_by: Option<String>,
    /// A question or message between chats waits on the chat's host; never
    /// set for an archived or departing chat.
    pub question_routing_work: bool,
    /// What the terminal that prepared the chat wrote to it and its host has
    /// not taken yet; none for an archived or departing chat.
    pub terminal_messages: Vec<crate::question_routing::ParentMessage>,
    pub spend: crate::SpendObservation,
    pub prepared: PreparedMessagesRead,
    pub fleet: PreparedFleet,
    pub start_accounts: StartAccounts,
    pub owner: Option<crate::ChatOwnerRecord>,
    /// Where the owner record says the chat's host listens; empty when no
    /// record says.
    pub owner_socket: PathBuf,
    pub activity_path: PathBuf,
    pub workspace_present: bool,
    pub pending_prepared_chat: Option<PreparedChatConsentWire>,
    pub pending_diagnostic: Option<DiagnosticConsentWire>,
    /// A workspace chat's worktree record; none for a chat that is no
    /// workspace, or whose record cannot be read.
    pub worktrees: Option<crate::ChatWorktrees>,
    pub worktree_allocated_bytes: Option<u64>,
    pub filesystem_allocated_bytes: BTreeMap<u64, u64>,
    pub allocated_bytes: Option<u64>,
    /// An archived chat nobody holds whose workspace, history artifacts and
    /// app worktrees are verifiably gone, so its entry needs no cleanup.
    pub history_reclaimed: bool,
}

pub fn load_chat_catalog_entry(store: &ChatStore, log: LoadedChatLog) -> LoadedChatCatalogEntry {
    let identity = log.header.uuid.as_str();
    // The entry's directory is the one its identity line names, whether it
    // is the chat's worktree or the workspace holding its worktrees.
    let directory = log.header.worktree.as_path();
    let archived = store.read_chat_archived(identity);
    let deleting = store.read_chat_deleting(identity);
    let owner = store.read_owner_record(identity).ok().flatten();
    let workspace_present =
        chat_workspace_is_present(directory, log.header.worktrees_on_demand, archived);
    // Verify reclaimed history here once rather than starting another
    // cleanup for every old row after the window opens. Uncertain or
    // remaining artifacts still use the ordinary fenced cleanup path.
    let history_reclaimed = archived
        && !deleting
        && !workspace_present
        && !owner.as_ref().is_some_and(|record| record.active)
        && !archived_chat_artifacts_may_exist(store, identity)
        && !crate::archived_app_worktrees_may_remain(identity, directory);
    let records = ChatCatalogRecords {
        custom_name: store.read_chat_name(identity),
        subagent_limit: store
            .read_subagent_limit(identity)
            .map_err(|error| format!("{error:#}")),
        subagent_limit_pending: store
            .read_subagent_handoff(identity)
            .ok()
            .flatten()
            .is_some(),
        archived,
        deleting,
        excuse: store.read_chat_excuse(identity),
        high_priority: store.read_chat_high_priority(identity),
        side_queue: store.read_chat_side_queue(identity),
        auto_merge: store.read_chat_auto_merge(identity),
        keep_worktree: store.read_chat_keep_worktree(identity),
        done: store.read_chat_done(identity),
        coordinator: store
            .read_coordinator_setting(identity)
            .map_err(|error| format!("{error:#}")),
        keep_going: store.read_keep_going(identity).unwrap_or_default(),
        path_access: store.read_path_access(identity).unwrap_or_default(),
        child: store.read_child_setting(identity).ok().flatten(),
        quarantine: store.quarantine_state(identity),
        subtree_collapsed: store.read_chat_subtree_collapsed(identity),
        plan: store.read_plan(identity).ok().flatten(),
        child_report: store.read_child_report(identity).ok().flatten(),
        merged: store.read_chat_merged(identity),
        order: store.read_chat_order(identity),
        group: store.read_chat_group(identity),
        spawned_by: store.read_chat_spawned_by(identity),
        question_routing_work: !archived && !deleting && store.has_question_routing_work(identity),
        terminal_messages: if archived || deleting {
            Vec::new()
        } else {
            store
                .pending_terminal_messages(identity)
                .unwrap_or_default()
        },
        spend: store.load_chat_spend(identity),
        prepared: store.read_chat_prepared_state(identity),
        fleet: store.read_chat_fleet(identity),
        start_accounts: store.read_chat_start_accounts(identity),
        owner_socket: owner
            .as_ref()
            .map(|record| store.directory.join(&record.host.ipc_socket_name))
            .unwrap_or_default(),
        activity_path: store.activity_path(identity),
        owner,
        workspace_present,
        pending_prepared_chat: store
            .read_prepared_chat_request(identity)
            .ok()
            .flatten()
            .and_then(|request| request.awaiting_wire()),
        pending_diagnostic: store
            .read_diagnostic_request(identity)
            .ok()
            .flatten()
            .and_then(|request| request.awaiting_wire()),
        worktrees: log
            .header
            .worktrees_on_demand
            .then(|| store.read_chat_worktrees(identity).ok())
            .flatten(),
        worktree_allocated_bytes: store.read_chat_worktree_usage(identity, directory),
        filesystem_allocated_bytes: store
            .read_chat_filesystem_usages(identity, directory)
            .unwrap_or_default(),
        allocated_bytes: store.read_chat_allocated_bytes(identity, directory),
        history_reclaimed,
    };
    LoadedChatCatalogEntry { log, records }
}

/// Whether anything an archived chat's history kept may still be on disk.
/// An inspection failure says it may: the fenced cleanup reports it.
pub fn archived_chat_artifacts_may_exist(store: &ChatStore, identity: &str) -> bool {
    store.shared_state_directory.parent().is_none_or(|common| {
        seeddesk_workflow::worktree_storage::artifacts::chat_artifacts_present(common, identity)
            .unwrap_or(true)
    })
}

/// Loads offered chats via [load_chat_catalog_entry] until [MAX_CATALOG_CHAT_LOG_OPEN_TIME] from
/// started elapses (always reading the first unless already_read), returning unread chats to the
/// front of the store queue.
fn read_discovered_chats(
    store: &ChatStore,
    logs: Vec<(String, PathBuf)>,
    started: Instant,
    already_read: bool,
    mut load: impl FnMut(&ChatStore, LoadedChatLog) -> LoadedChatCatalogEntry,
) -> (Vec<DiscoveredChatObservation>, bool) {
    let mut discoveries = Vec::new();
    let mut logs = logs.into_iter();
    while let Some((identity, path)) = logs.next() {
        if (already_read || !discoveries.is_empty())
            && seeddesk_core::clock::behaviour_since(started) >= MAX_CATALOG_CHAT_LOG_OPEN_TIME
        {
            let unread: Vec<_> = std::iter::once((identity, path)).chain(logs).collect();
            store.return_unread_chat_logs(unread);
            return (discoveries, false);
        }
        let outcome = open_chat_log_with_pending_limit(&path, MAX_CHAT_TAIL_READ_BYTES_PER_POLL)
            .and_then(|log| match log {
                Some(log) if log.header.uuid == identity => Ok(Some(load(store, log))),
                Some(_) => {
                    bail!("stored chat identity does not match its filename")
                }
                None => Ok(None),
            });
        discoveries.push(DiscoveredChatObservation {
            identity,
            path,
            outcome,
        });
    }
    (discoveries, true)
}

pub enum AwaitedChatRead {
    Loaded(Box<LoadedChatCatalogEntry>),
    /// No log of that chat is there yet, or it could not be read as that
    /// chat's: the window goes on waiting until its deadline.
    Absent,
    /// The pass spent its time on the chats before it: asked again next time.
    Unread,
}

pub struct AwaitedChatObservation {
    pub identity: String,
    pub read: AwaitedChatRead,
}

pub struct ChatStoreObservationResult {
    pub serial: u64,
    pub sidecars: Vec<ChatSidecarObservation>,
    /// The chats the window waits for by name, read ahead of the traversal.
    pub awaited: Vec<AwaitedChatObservation>,
    pub discoveries: Vec<DiscoveredChatObservation>,
    /// Chats another window has just changed, taken from the shared change
    /// notices. These are read by name ahead of the metadata rotation.
    pub noticed: Vec<String>,
    /// The one noticed chat a press outside every window asked this window
    /// to open, claimed so that no other window opens it too.
    pub selection_requested: Option<String>,
    /// A `sudo make run` about to replace this session, asking for the
    /// working chats to be continued in the next one; claimed so that exactly
    /// one window answers it.
    pub launch_restart_requested: Option<String>,
    /// The launch request this window answered, whose launch came back
    /// without replacing the session.
    pub launch_restart_withdrawn: Option<String>,
    pub scan_error: Option<String>,
    pub discovery_cursor: Option<String>,
    /// This observation's slice reached the end of the store directory, so
    /// every chat that traversal passed has now been offered.
    pub discovery_traversal_finished: bool,
    /// How many archived chats the store's last complete listing found,
    /// once one has: the archive's size before its chats are all read.
    pub listed_archived: Option<usize>,
}

pub fn missing_log_proves_chat_deleted(
    publication_was_pending: bool,
    publication_is_pending: bool,
) -> bool {
    !publication_was_pending && !publication_is_pending
}

/// Only ENOENT proves removal; permission or unsafe-path errors stay reported as present.
pub fn workspace_path_is_present(path: &Path) -> bool {
    !matches!(
        fs::symlink_metadata(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    )
}

/// Whether a chat's recorded directory is still present; an archived workspace chat only counts
/// while removal::workspace_holds_reclaimable_entries finds worktrees or generated files, treating
/// remaining user/agent files as reclaimed.
pub fn chat_workspace_is_present(path: &Path, worktrees_on_demand: bool, archived: bool) -> bool {
    if worktrees_on_demand && archived {
        seeddesk_workflow::worktree_storage::removal::workspace_holds_reclaimable_entries(path)
    } else {
        workspace_path_is_present(path)
    }
}

pub fn inspect_chat_sidecar(store: &ChatStore, query: ChatSidecarQuery) -> ChatSidecarObservation {
    // Only ENOENT proves deletion. An unreadable, replaced, or unsafe path is
    // still retained for the transcript reader to diagnose; metadata trouble
    // must never make a frontend silently forget a conversation.
    let log_present = !matches!(
        fs::symlink_metadata(store.log_path(&query.identity)),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    );
    if !log_present {
        return ChatSidecarObservation {
            restart_resume_needed: false,
            subagent_limit: None,
            subagent_limit_pending: false,
            workspace_present: workspace_path_is_present(&query.workspace_path),
            custom_name: None,
            archived: false,
            deleting: false,
            excuse: None,
            high_priority: false,
            side_queue: false,
            auto_merge: false,
            keep_worktree: false,
            done: None,
            coordinator: None,
            keep_going: crate::KeepGoingSetting::default(),
            path_access: crate::ChatPathAccess::default(),
            child: None,
            subtree_collapsed: false,
            plan: None,
            child_report: None,
            merged: None,
            order: None,
            group: None,
            spawned_by: None,
            terminal_messages: Vec::new(),
            spend: query.spend.clone(),
            spend_persisted: query.spend_persisted.clone(),
            spend_availability: query.spend_availability.clone(),
            prepared: PreparedMessagesRead::Loaded(Vec::new()),
            fleet: PreparedFleet::default(),
            start_accounts: StartAccounts::default(),
            owner: None,
            pending_diagnostic: Ok(None),
            pending_prepared_chat: Ok(None),
            worktree: None,
            app_worktrees: Vec::new(),
            query,
            log_present,
        };
    }
    let archived = store.read_chat_archived(&query.identity);
    let workspace_present =
        chat_workspace_is_present(&query.workspace_path, query.worktrees_on_demand, archived);
    let recorded_worktrees = query
        .worktrees_on_demand
        .then(|| store.read_chat_worktrees(&query.identity).ok())
        .flatten();
    // A window's figure may include several host snapshots. It is display
    // state, never a contribution to the host's fresh-charge ledger.
    let mut spend = store.load_chat_spend(&query.identity);
    spend.spend.absorb(&query.spend);
    let crate::SpendObservation {
        spend,
        persisted: spend_persisted,
        availability: spend_availability,
        ..
    } = spend;
    ChatSidecarObservation {
        restart_resume_needed: crate::restart_wait::chat_needs_restart_resume(
            store,
            &query.identity,
            crate::current_seeddesk_session().as_deref(),
        ),
        subagent_limit: store.read_subagent_limit(&query.identity).ok(),
        subagent_limit_pending: store
            .read_subagent_handoff(&query.identity)
            .ok()
            .flatten()
            .is_some(),
        workspace_present,
        custom_name: store.read_chat_name(&query.identity),
        archived,
        deleting: store.read_chat_deleting(&query.identity),
        excuse: store.read_chat_excuse(&query.identity),
        high_priority: store.read_chat_high_priority(&query.identity),
        side_queue: store.read_chat_side_queue(&query.identity),
        auto_merge: store.read_chat_auto_merge(&query.identity),
        keep_worktree: store.read_chat_keep_worktree(&query.identity),
        done: store.read_chat_done(&query.identity),
        coordinator: store
            .read_coordinator_setting(&query.identity)
            .ok()
            .flatten(),
        keep_going: store.read_keep_going(&query.identity).unwrap_or_default(),
        path_access: store.read_path_access(&query.identity).unwrap_or_default(),
        child: store.read_child_setting(&query.identity).ok().flatten(),
        subtree_collapsed: store.read_chat_subtree_collapsed(&query.identity),
        plan: store.read_plan(&query.identity).ok().flatten(),
        child_report: store.read_child_report(&query.identity).ok().flatten(),
        merged: store.read_chat_merged(&query.identity),
        order: store.read_chat_order(&query.identity),
        group: store.read_chat_group(&query.identity),
        spawned_by: store.read_chat_spawned_by(&query.identity),
        terminal_messages: store
            .pending_terminal_messages(&query.identity)
            .unwrap_or_default(),
        spend_persisted,
        spend_availability,
        prepared: store.read_chat_prepared_state(&query.identity),
        fleet: store.read_chat_fleet(&query.identity),
        start_accounts: store.read_chat_start_accounts(&query.identity),
        owner: store
            .read_owner_record(&query.identity)
            .ok()
            .flatten()
            .map(|record| {
                let explicit_stop = record
                    .last_stop
                    .as_ref()
                    .and_then(DurableHostStop::explicit_request_id)
                    .map(str::to_owned);
                (record.host, record.active, explicit_stop)
            }),
        pending_diagnostic: store
            .read_diagnostic_request(&query.identity)
            .map(|request| request.and_then(|request| request.awaiting_wire()))
            .map_err(|error| format!("{error:#}")),
        pending_prepared_chat: store
            .read_prepared_chat_request(&query.identity)
            .map(|request| request.and_then(|request| request.awaiting_wire()))
            .map_err(|error| format!("{error:#}")),
        worktree: recorded_worktrees
            .as_ref()
            .and_then(|recorded| {
                recorded
                    .repository(crate::SEEDDESK_REPOSITORY_NAME)
                    .cloned()
            })
            .filter(|record| record.opened),
        app_worktrees: recorded_worktrees
            .map(|recorded| {
                recorded
                    .worktrees
                    .into_iter()
                    .filter(|record| {
                        record.opened && record.repository != crate::SEEDDESK_REPOSITORY_NAME
                    })
                    .collect()
            })
            .unwrap_or_default(),
        query,
        log_present,
        spend,
    }
}

/// Reads awaited chats directly on the worker within [MAX_CATALOG_CHAT_LOG_OPEN_TIME] (always
/// reading the first present) so newly created chats appear without waiting seconds for sliced
/// directory-snapshot traversal, while keeping ~30-file reads off the window thread.
pub fn read_awaited_chats(
    store: &ChatStore,
    awaited: Vec<String>,
    started: Instant,
    mut load: impl FnMut(&ChatStore, LoadedChatLog) -> LoadedChatCatalogEntry,
) -> Vec<AwaitedChatObservation> {
    let mut loaded_any = false;
    awaited
        .into_iter()
        .map(|identity| {
            if loaded_any
                && seeddesk_core::clock::behaviour_since(started) >= MAX_CATALOG_CHAT_LOG_OPEN_TIME
            {
                return AwaitedChatObservation {
                    identity,
                    read: AwaitedChatRead::Unread,
                };
            }
            let read = match open_chat_log_with_pending_limit(
                &store.log_path(&identity),
                MAX_CHAT_TAIL_READ_BYTES_PER_POLL,
            ) {
                Ok(Some(log)) if log.header.uuid == identity => {
                    loaded_any = true;
                    AwaitedChatRead::Loaded(Box::new(load(store, log)))
                }
                // The creator has made the path but has not finished its
                // identity line, or something else holds that name. Both
                // belong to the traversal, which reports and retries them.
                Ok(_) => AwaitedChatRead::Absent,
                // A transient read failure says nothing about whether the
                // chat is coming, and the traversal already reports
                // unreadable logs.
                Err(_) => AwaitedChatRead::Absent,
            };
            AwaitedChatObservation { identity, read }
        })
        .collect()
}

/// Forget the chats a window waited for by name that it has listed since,
/// or that did not arrive by their deadline. Reads nothing: what arrived was
/// read by the window's store observation ([`read_awaited_chats`]).
pub fn expire_awaited_chats(
    awaited: &mut BTreeMap<String, Instant>,
    already_catalogued: impl Fn(&str) -> bool,
    now: Instant,
) {
    awaited.retain(|identity, deadline| {
        if already_catalogued(identity) {
            return false;
        }
        let keep_waiting = now < *deadline;
        if !keep_waiting {
            // The row still arrives on the ordinary discovery clock. Say that
            // the direct route gave up, so a slow appearance is diagnosable
            // rather than a mystery.
            let _ = diagnostic_line(format!(
                "mutator_awaited_chat_gave_up chat={identity} waited_ms={}\n",
                AWAITED_CHAT_PROBE_LIFETIME.as_millis()
            ));
        }
        keep_waiting
    });
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_chat_store_observation(
    serial: u64,
    store: ChatStore,
    queries: Vec<ChatSidecarQuery>,
    awaited: Vec<String>,
    known: std::sync::Arc<BTreeSet<String>>,
    discover: bool,
    notices: Vec<String>,
    unreadable: BTreeSet<String>,
    discovery_cursor: Option<String>,
    held_launch_restart: Option<String>,
    sender: SyncSender<ChatStoreObservationResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-chat-store-observation".to_owned())
        .spawn(move || {
            #[cfg(feature = "fault-injection")]
            hold_slow_mutator_observation();
            let _ = store.prune_chat_change_notices();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Recovery runs during discovery (not only startup) so an already-open second
                // window publishes a .ready transcript after a creator crash without restarting all
                // windows; the janitor is nonblocking and bounded.
                let janitor_error = discover
                    .then(|| store.cleanup_abandoned_chat_stages().err())
                    .flatten()
                    .map(|error| format!("recover transcript publication intents: {error:#}"));
                let sidecars = queries
                    .into_iter()
                    .map(|query| {
                        // Applies deferred archive changes once no removal holds the chat; normal
                        // holders settle before releasing, so this only catches crashes or races.
                        if let Err(error) =
                            store.settle_chat_archive_requests_if_free(&query.identity)
                        {
                            let _ = diagnostic_line(format!(
                                "mutator_archive_request_settle_failed chat={} reason={}\n",
                                query.identity,
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                        }
                        inspect_chat_sidecar(&store, query)
                    })
                    .collect();
                // Reading is the pass's own budget, behaviour time, and the
                // chats somebody waits for by name come first in it.
                let started = seeddesk_core::clock::behaviour();
                let awaited = read_awaited_chats(&store, awaited, started, load_chat_catalog_entry);
                let awaited_loaded = awaited
                    .iter()
                    .filter(|chat| matches!(chat.read, AwaitedChatRead::Loaded(_)))
                    .map(|chat| chat.identity.clone())
                    .collect::<BTreeSet<_>>();
                let mut discoveries = Vec::new();
                let mut scan_error = janitor_error;
                let mut traversal_finished = false;
                let mut listed_archived = None;
                if discover {
                    match store.scan_unknown_chat_logs(
                        &known,
                        &unreadable,
                        discovery_cursor.as_deref(),
                        MAX_CATALOG_CHAT_LOG_OPENS_PER_PASS,
                    ) {
                        Ok(slice) => {
                            listed_archived = slice.listed_archived;
                            // A chat read by name above is that chat's answer
                            // already.
                            let logs = slice
                                .logs
                                .into_iter()
                                .filter(|(identity, _)| !awaited_loaded.contains(identity))
                                .collect();
                            let (read, read_whole) = read_discovered_chats(
                                &store,
                                logs,
                                started,
                                !awaited_loaded.is_empty(),
                                load_chat_catalog_entry,
                            );
                            discoveries = read;
                            traversal_finished = slice.traversal_finished && read_whole;
                        }
                        Err(error) => scan_error = Some(format!("{error:#}")),
                    }
                }
                let discovery_cursor = discoveries
                    .last()
                    .map(|discovery| discovery.identity.clone());
                // Notices are read last to keep them out of the bounded traversal budget; any
                // changes made during this pass remain queued for the next.
                let noticed = notices;
                let selection_requested = store.take_chat_selection_request(&noticed);
                let launch_restart_requested = store.take_launch_restart_request(None);
                let launch_restart_withdrawn = held_launch_restart
                    .filter(|request| store.take_launch_restart_withdrawal(request));
                (
                    sidecars,
                    awaited,
                    discoveries,
                    noticed,
                    selection_requested,
                    launch_restart_requested,
                    launch_restart_withdrawn,
                    scan_error,
                    discovery_cursor,
                    traversal_finished,
                    listed_archived,
                )
            }));
            let (
                sidecars,
                awaited,
                discoveries,
                noticed,
                selection_requested,
                launch_restart_requested,
                launch_restart_withdrawn,
                scan_error,
                discovery_cursor,
                discovery_traversal_finished,
                listed_archived,
            ) = match outcome {
                Ok(parts) => parts,
                Err(payload) => (
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    None,
                    None,
                    Some(format!(
                        "chat-store observation panicked: {}",
                        mutator_panic_detail(payload.as_ref())
                    )),
                    None,
                    false,
                    None,
                ),
            };
            let _ = sender.send(ChatStoreObservationResult {
                serial,
                sidecars,
                awaited,
                discoveries,
                noticed,
                selection_requested,
                launch_restart_requested,
                launch_restart_withdrawn,
                scan_error,
                discovery_cursor,
                discovery_traversal_finished,
                listed_archived,
            });
        })
        .map(|_| ())
        .context("start chat-store observation")
}

pub fn inspect_workspace_observation(
    workspace: &ChatWorkspace,
    build_state: &BrokerBuildState,
    previous_forecast: Option<IncomingMergeForecast>,
) -> WorkspaceObservation {
    inspect_settled_workspace_observation(workspace, build_state, previous_forecast).0
}

/// [`inspect_workspace_observation`], and whether every part of it reached
/// an answer: an inspection or forecast that failed did not.
fn inspect_settled_workspace_observation(
    workspace: &ChatWorkspace,
    build_state: &BrokerBuildState,
    previous_forecast: Option<IncomingMergeForecast>,
) -> (WorkspaceObservation, bool) {
    let mut settled = true;
    let mut assessment = workspace
        .inspect()
        .unwrap_or_else(|error| WorkspaceAssessment::failed(format!("{error:#}")));
    // Only the chat's own SeedDesk worktree has merge history; the commit a
    // chat without one names is its gate checkout's.
    if workspace.has_worktree() && !assessment.dirty && !assessment.head_oid.is_empty() {
        workspace.observe_merge_history(&assessment.head_oid);
    }
    let build_input_stamp = build_input_stamp(workspace, &assessment.head_oid);
    let build_readiness = inspect_build_readiness(
        workspace,
        &assessment.head_oid,
        build_state.attestation.as_ref(),
    );
    if build_readiness == BuildReadiness::Ready {
        if let Some(reason) = crate::gate::repository_preview_offer_refusal(workspace, &assessment)
        {
            assessment.eligibility = HotReloadEligibility::PreviewUnavailable { reason };
        }
    }
    // A forecast that cannot be measured costs the chat its advisory clause
    // and nothing else, so it is reported and stepped over.
    // A chat without a worktree has no commit to forecast a merge of.
    let incoming_merge_forecast = if !workspace.has_worktree() {
        None
    } else {
        match refresh_incoming_merge_forecast(workspace, &assessment.head_oid, previous_forecast) {
            Ok(forecast) => forecast,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_incoming_merge_forecast_failed chat={} reason={}\n",
                    workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                settled = false;
                None
            }
        }
    };
    settled &= !matches!(
        assessment.eligibility,
        HotReloadEligibility::InspectionFailed(_)
    );
    let observation = WorkspaceObservation::Local {
        assessment: Box::new(assessment),
        build_input_stamp,
        build_readiness,
        build_state_revision: build_state.revision,
        incoming_merge_forecast: incoming_merge_forecast.map(Box::new),
    };
    (observation, settled)
}

pub fn inspect_shared_workspace_observation(
    repository: &Path,
    branch: &str,
    base_branch: &str,
    build_proof_path: &Path,
) -> WorkspaceObservation {
    WorkspaceObservation::Shared {
        base_advance: count_base_advance(repository, &format!("refs/heads/{branch}"), base_branch),
        build_proof_available: build_proof_path.is_dir(),
    }
}

/// Writes the same durable landing marker as a direct merge when
/// [ChatWorkspace::own_work_on_canonical] sees work landed via another chat (short-circuiting if
/// already marked so idle hosts do not recheck every second). Advisory only (never gates offers);
/// failures log and return unsettled to retry.
fn record_own_work_on_canonical(
    store: &ChatStore,
    workspace: &ChatWorkspace,
    assessment: &WorkspaceAssessment,
) -> bool {
    let identity = workspace.identity.as_str();
    if store.read_chat_merged(identity).is_some() {
        return true;
    }
    let canonical_oid = match workspace.own_work_on_canonical(assessment) {
        Ok(Some(canonical_oid)) => canonical_oid,
        Ok(None) => return true,
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_own_work_on_canonical_failed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            return false;
        }
    };
    match store.write_chat_merged_if_unchanged(identity, &canonical_oid, None) {
        Ok(true) => {
            let _ = diagnostic_line(format!(
                "mutator_chat_merged_through_another_chat chat={identity} oid={canonical_oid}\n"
            ));
            store.publish_chat_change(identity);
            true
        }
        // Another landing was recorded meanwhile, which says the same thing.
        Ok(false) => true,
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_own_work_on_canonical_failed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_workspace_observation(
    serial: u64,
    chat_identity: String,
    workspace: ChatWorkspace,
    build_state: BrokerBuildState,
    workspace_epoch: u64,
    previous_forecast: Option<IncomingMergeForecast>,
    spend_query: (
        ChatSpend,
        ChatSpend,
        crate::SpendAvailability,
        crate::ProviderSpendBaselines,
    ),
    store: ChatStore,
    working_tree: Option<std::sync::Arc<super::observation_inputs::WorkingTree>>,
    sender: SyncSender<WorkspaceObservationResult>,
) -> Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    if super::external_completions_are_held() {
        return Ok(());
    }
    let workspace_path = workspace.path.clone();
    thread::Builder::new()
        .name("mutator-workspace-observation".to_owned())
        .spawn(move || {
            #[cfg(feature = "fault-injection")]
            hold_slow_mutator_observation();
            let mut settled = false;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Watch before reading so changes after the read are caught by the watch.
                if let Some(working_tree) = &working_tree {
                    working_tree.prepare();
                }
                let (observation, inspected) = inspect_settled_workspace_observation(
                    &workspace,
                    &build_state,
                    previous_forecast,
                );
                settled = inspected;
                if let WorkspaceObservation::Local { assessment, .. } = &observation {
                    settled &= record_own_work_on_canonical(&store, &workspace, assessment);
                }
                observation
            }))
            .map_err(|payload| {
                anyhow::anyhow!(
                    "workspace observation panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                )
            });
            let (current, persisted, availability, baselines) = spend_query;
            let observed = store
                .reconcile_chat_spend_with_provider_baselines(
                    &chat_identity,
                    &current,
                    &persisted,
                    &availability,
                    &baselines,
                )
                .unwrap_or_else(|error| {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_spend_unstored chat={} reason={}\n",
                        chat_identity,
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    store.load_chat_spend(&chat_identity)
                });
            let spend_observation = Some((current, observed));
            let checkout_departures = crate::chat_checkout_departures(&workspace).ok();
            let _ = sender.send(WorkspaceObservationResult {
                serial,
                chat_identity,
                workspace_path,
                workspace_epoch: Some(workspace_epoch),
                outcome,
                spend_observation,
                settled,
                checkout_departures,
            });
        })
        .map(|_| ())
        .context("start workspace observation")
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_shared_workspace_observation(
    serial: u64,
    chat_identity: String,
    workspace_path: PathBuf,
    repository: PathBuf,
    branch: String,
    base_branch: String,
    store: crate::ChatStore,
    sender: SyncSender<WorkspaceObservationResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-shared-workspace-observation".to_owned())
        .spawn(move || {
            #[cfg(feature = "fault-injection")]
            hold_slow_mutator_observation();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let build_proof_path = store.build_proof_path(&chat_identity)?;
                Ok(inspect_shared_workspace_observation(
                    &repository,
                    &branch,
                    &base_branch,
                    &build_proof_path,
                ))
            }))
            .map_err(|payload| {
                anyhow::anyhow!(
                    "shared workspace observation panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                )
            })
            .and_then(|outcome| outcome);
            let _ = sender.send(WorkspaceObservationResult {
                serial,
                chat_identity,
                workspace_path,
                workspace_epoch: None,
                outcome,
                spend_observation: None,
                settled: true,
                checkout_departures: None,
            });
        })
        .map(|_| ())
        .context("start shared workspace observation")
}

pub const READY_TO_TRY_STATUS: &str = "generation-only; ready to Try";
pub const PREVIEW_LOADED_STATUS: &str = "preview activated; approval only while it stays loaded";
pub const APPROVED_STATUS: &str = "approved and queued";
pub const APPROVED_UNTESTED_STATUS: &str = "approved untested; restart SeedDesk after it lands";
pub const CHECK_REQUIRED_STATUS: &str = "generation-only; run make check after the final commit";
pub const NO_CHANGES_STATUS: &str = "no changes yet";

pub fn merge_untested_status(first_stable_path: Option<&str>) -> String {
    format!(
        "stable-boundary ({}); no preview, merge untested",
        first_stable_path.unwrap_or("stable files changed")
    )
}

/// The status line of a chat this session offers no preview for. Before its
/// gate the line keeps the gate's guidance: a range can now be refused a
/// preview before its exact commit was checked.
pub fn preview_disabled_status(reason: &str, build_readiness: BuildReadiness) -> String {
    match build_readiness {
        BuildReadiness::Required => {
            format!("preview disabled: {reason}; run make check after the final commit")
        }
        BuildReadiness::Ready => format!("preview disabled: {reason}"),
    }
}

pub fn workspace_status_text(
    session: &ChatSession,
    merge_repair: Option<MergeRepairState>,
    merge_accepted: bool,
) -> String {
    let status = eligibility_status_text(session, merge_repair, merge_accepted);
    match forecast_status_clause(
        &session.workspace_assessment,
        session.incoming_merge_forecast.as_ref(),
        &session.workspace.base_branch,
        merge_repair,
    ) {
        Some(clause) => format!("{status}{clause}"),
        None => status,
    }
}

/// The status line of a chat whose proposal the merge manager returned to it
/// to resolve a merge conflict. It offers nothing to press: its resolution
/// goes back into that proposal by itself.
pub fn delegated_conflict_status_text(build_readiness: BuildReadiness) -> String {
    match build_readiness {
        BuildReadiness::Ready => {
            "merge conflict resolved and checked; it returns to the merge queue once the agent finishes"
                .to_owned()
        }
        BuildReadiness::Required => {
            "resolving a merge conflict; it returns to the merge queue once make check accepts the resolution"
                .to_owned()
        }
    }
}

/// Advisory conflict clause appended only in the three merge-eligible states and only when HEAD
/// matches the exact commit the forecast measured.
fn forecast_status_clause(
    assessment: &WorkspaceAssessment,
    forecast: Option<&IncomingMergeForecast>,
    base_branch: &str,
    merge_repair: Option<MergeRepairState>,
) -> Option<String> {
    if merge_repair.is_some()
        || !matches!(
            assessment.eligibility,
            HotReloadEligibility::HotReloadable
                | HotReloadEligibility::DocumentationOnly
                | HotReloadEligibility::MergeWithoutPreview { .. }
        )
    {
        return None;
    }
    let forecast = forecast?;
    if forecast.head_oid != assessment.head_oid {
        return None;
    }
    merge_conflict_status_clause(forecast, base_branch)
}

fn eligibility_status_text(
    session: &ChatSession,
    merge_repair: Option<MergeRepairState>,
    merge_accepted: bool,
) -> String {
    match merge_repair {
        Some(MergeRepairState::Pending) if session.build_readiness == BuildReadiness::Ready => {
            return "merge repair gate passed; ready for explicit use".to_owned();
        }
        Some(MergeRepairState::Pending) => {
            return "merge repair; commit the result and run make check".to_owned();
        }
        Some(MergeRepairState::Concluded) => {
            return "merge repair no longer pending".to_owned();
        }
        None => {}
    }
    if session
        .candidate
        .as_ref()
        .is_some_and(|candidate| candidate.approved)
    {
        if matches!(
            session.workspace_assessment.eligibility,
            HotReloadEligibility::MergeWithoutPreview { .. }
        ) {
            return APPROVED_UNTESTED_STATUS.to_owned();
        }
        if matches!(
            session.workspace_assessment.eligibility,
            HotReloadEligibility::DocumentationOnly
        ) {
            return "documentation approved and queued".to_owned();
        }
        return APPROVED_STATUS.to_owned();
    }
    // The chat itself forgets an approval when its host is replaced, and a
    // proposal outlives that by design. Saying so keeps the line honest about
    // why nothing here is being updated or offered any more.
    if merge_accepted {
        return "queued with the merge manager".to_owned();
    }
    if session
        .candidate
        .as_ref()
        .is_some_and(candidate_claims_active_preview)
    {
        return PREVIEW_LOADED_STATUS.to_owned();
    }
    // A chat with commits in an asset repository is offered what its range
    // classifies for, like any other; what it waits for says that work is
    // part of it.
    if session.workspace_assessment.has_app_commits()
        && matches!(
            (
                &session.workspace_assessment.eligibility,
                session.build_readiness,
            ),
            (
                HotReloadEligibility::HotReloadable,
                BuildReadiness::Required
            )
        )
    {
        return "with asset repository work; run make check after the final commit".to_owned();
    }
    match &session.workspace_assessment.eligibility {
        HotReloadEligibility::NoWorktree => {
            "no worktree yet; the agent opens one when its work needs it".to_owned()
        }
        HotReloadEligibility::NoChanges => NO_CHANGES_STATUS.to_owned(),
        HotReloadEligibility::CommitRequired => "commit changes before Try".to_owned(),
        HotReloadEligibility::DocumentationOnly
            if session.build_readiness == BuildReadiness::Required =>
        {
            "Markdown-only; run make check after the final commit".to_owned()
        }
        HotReloadEligibility::DocumentationOnly => {
            "Markdown-only; accepted and ready to merge".to_owned()
        }
        HotReloadEligibility::HotReloadable
            if session.build_readiness == BuildReadiness::Required =>
        {
            CHECK_REQUIRED_STATUS.to_owned()
        }
        HotReloadEligibility::MergeWithoutPreview { .. }
            if session.build_readiness == BuildReadiness::Required =>
        {
            "stable-boundary; run make check after the final commit".to_owned()
        }
        HotReloadEligibility::MergeWithoutPreview { source_refusal: Some(reason), .. } => format!(
            "could not determine what a preview carries: {reason}; merge without a preview, then restart SeedDesk after it lands"
        ),
        HotReloadEligibility::MergeWithoutPreview { stable_paths, .. } => {
            merge_untested_status(stable_paths.first().map(String::as_str))
        }
        HotReloadEligibility::HotReloadable => READY_TO_TRY_STATUS.to_owned(),
        HotReloadEligibility::PreviewUnavailable { reason } => {
            preview_disabled_status(reason, session.build_readiness)
        }
        HotReloadEligibility::PreviewIncompatible { candidate, running }
            if session.workspace_assessment.base_advance == BaseAdvance::Commits(0) =>
        {
            format!(
                "candidate desktop contract {}/state {}, running SeedDesk uses {}/{}; restart from the canonical checkout",
                candidate.api_version,
                candidate.state_schema,
                running.api_version,
                running.state_schema,
            )
        }
        HotReloadEligibility::PreviewIncompatible { candidate, running } => format!(
            "updating automatically: candidate desktop contract {}/state {}, running SeedDesk uses {}/{}; merging {} and rebuilding",
            candidate.api_version,
            candidate.state_schema,
            running.api_version,
            running.state_schema,
            session.workspace.base_branch,
        ),
        HotReloadEligibility::ManualRequired { reasons } => format!(
            "manual merge required: {}",
            reasons
                .first()
                .map(String::as_str)
                .unwrap_or("stable files changed")
        ),
        HotReloadEligibility::InspectionFailed(error) => {
            format!("workspace inspection failed: {error}")
        }
    }
}

impl ChatHostRuntime {
    /// Holds new user work until an at-rest observation clears stale candidate/build state after a
    /// turn or agent announcement, except Steer messages which join the active turn (observations
    /// never run mid-turn, so holding Steer would block it until turn end; offers still wait).
    pub(in crate::host::runtime) fn post_turn_barrier_holds_messages(&self) -> bool {
        !self.provider_parked()
            && self.refresh_before_dispatch
            && self.host.session.disposition(&self.core) != MessageDisposition::Steer
    }

    /// Schedules a bounded background Git/build observation so snapshots stay nonblocking and the
    /// host keeps polling providers and accepting Stop while Git is slow; turn completion marks it
    /// as a pre-dispatch barrier.
    pub(in crate::host::runtime) fn request_workspace_observation(&mut self, force: bool) -> bool {
        let force = force || self.self_landing_wait_needs_refresh();
        if force {
            if !self.refresh_before_dispatch {
                self.next_workspace_refresh = seeddesk_core::clock::behaviour();
            }
            self.refresh_before_dispatch = true;
            if let Some(pending) = self.workspace_observation_pending.as_mut() {
                pending.required_before_dispatch = true;
            }
        }
        if self.transcript_durability_frozen
            || self.shutdown_requested_at.is_some()
            || self.automatic_sync_pending.is_some()
            || self.workspace_observation_pending.is_some()
        {
            return false;
        }
        let now = seeddesk_core::clock::behaviour();
        if now < self.next_workspace_refresh {
            return false;
        }
        // Background tasks stop blocking observations once their quiet spell expires; otherwise a
        // non-terminating task would prevent the observation that lowers the pre-dispatch barrier,
        // stalling offers and queued messages forever.
        if agent_is_working(
            &self.core.status,
            self.core.background_tasks,
            self.core.live_subordinate_agents,
        ) && (self.core.live_subordinate_agents > 0 || !self.background_tasks_overdue())
        {
            return false;
        }
        let build_state = self.host.session.build_broker.build_state();
        let workspace_epoch = self.host.session.workspace_observation_epoch;
        // Only what may have changed is worth the processes: a forced
        // observation, or one the post-turn barrier waits for, always runs.
        if !force
            && !self.refresh_before_dispatch
            && !self
                .observation_inputs
                .observation_due(build_state.revision, workspace_epoch)
        {
            return false;
        }
        let working_tree = self.observation_inputs.observing(
            &self.host.session.workspace,
            build_state.revision,
            workspace_epoch,
        );
        let serial = self.next_workspace_observation_serial;
        self.next_workspace_observation_serial = self
            .next_workspace_observation_serial
            .wrapping_add(1)
            .max(1);
        let provider_turn_epoch = self.provider_turn_epoch();
        match spawn_workspace_observation(
            serial,
            self.host.session.workspace.identity.clone(),
            self.host.session.workspace.clone(),
            build_state,
            workspace_epoch,
            self.host.session.incoming_merge_forecast.clone(),
            (
                self.core.spend.clone(),
                self.core.spend_persisted.clone(),
                self.core.spend_availability.clone(),
                self.core.spend_provider_baselines.clone(),
            ),
            self.host.session.ownership.store.clone(),
            working_tree,
            self.workspace_observation_sender.clone(),
        ) {
            Ok(()) => {
                self.workspace_observation_pending = Some(HostWorkspaceObservationPending {
                    serial,
                    workspace_epoch,
                    provider_turn_epoch,
                    required_before_dispatch: force,
                });
                self.next_workspace_refresh = now + WORKSPACE_REFRESH_INTERVAL;
                true
            }
            Err(error) => {
                self.observation_inputs.unsettled();
                self.next_workspace_refresh = now + WORKSPACE_REFRESH_INTERVAL;
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_workspace_observation_start_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                false
            }
        }
    }

    pub fn poll_workspace_observation_result(&mut self) -> bool {
        let Ok(result) = self.workspace_observation_receiver.try_recv() else {
            return false;
        };
        let Some(pending) = self.workspace_observation_pending else {
            return false;
        };
        if result.serial != pending.serial {
            return false;
        }
        self.workspace_observation_pending = None;
        let settled = result.settled;
        // Adopt spend_observation before workspace-epoch checks; git epochs must not discard
        // committed cost recovery.
        let mut changed = false;
        if let Some((queried, mut observed)) = result
            .spend_observation
            .filter(|_| result.chat_identity == self.host.session.workspace.identity)
        {
            // Preserve charges that arrived after the worker took its query.
            // Historic recovery must become the host's new baseline too.
            observed.spend.add(&self.core.spend.difference(&queried));
            changed = !self.core.spend_availability_known
                || self.core.spend_availability != observed.availability
                || self.core.spend != observed.spend;
            self.core.spend.absorb(&observed.spend);
            self.core.spend_persisted = observed.persisted;
            self.core.spend_availability = observed.availability;
            self.core.spend_availability_known = true;
            for (model, baseline) in observed.provider_baselines {
                self.core
                    .spend_provider_baselines
                    .entry(model)
                    .and_modify(|current| {
                        if current.thread == baseline.thread {
                            current.total_usd = current.total_usd.max(baseline.total_usd);
                        }
                    })
                    .or_insert(baseline);
            }
        }
        if self.core.live_subordinate_agents > 0 {
            // Do not lower a post-work barrier while a descendant is live; collaboration-start may
            // have arrived mid-observation.
            self.observation_inputs.unsettled();
            self.next_workspace_refresh = seeddesk_core::clock::behaviour();
            return changed;
        }
        let valid_identity = result.chat_identity == self.host.session.workspace.identity;
        let valid_path = result.workspace_path == self.host.session.workspace.path;
        let valid_epoch = result.workspace_epoch == Some(pending.workspace_epoch)
            && pending.workspace_epoch == self.host.session.workspace_observation_epoch;
        let valid_turn = pending.provider_turn_epoch == self.provider_turn_epoch();
        let checkout_departures = result.checkout_departures;
        let outcome = match result.outcome {
            Ok(outcome) if valid_identity && valid_path && valid_epoch && valid_turn => outcome,
            Ok(_) => {
                self.observation_inputs.unsettled();
                self.next_workspace_refresh = seeddesk_core::clock::behaviour();
                return changed;
            }
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_workspace_observation_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.observation_inputs.unsettled();
                self.lower_dispatch_barrier(pending);
                self.next_workspace_refresh =
                    seeddesk_core::clock::behaviour() + WORKSPACE_REFRESH_INTERVAL;
                return true;
            }
        };
        let WorkspaceObservation::Local {
            assessment,
            build_input_stamp,
            build_readiness,
            build_state_revision,
            incoming_merge_forecast,
        } = outcome
        else {
            self.observation_inputs.unsettled();
            self.next_workspace_refresh = seeddesk_core::clock::behaviour();
            return changed;
        };
        if self.host.session.build_broker.build_state().revision != build_state_revision {
            self.observation_inputs.unsettled();
            self.next_workspace_refresh = seeddesk_core::clock::behaviour();
            return changed;
        }
        changed |= self.host.session.adopt_workspace_observation(
            *assessment,
            build_input_stamp,
            build_readiness,
            build_state_revision,
        );
        changed |= self
            .host
            .session
            .adopt_incoming_merge_forecast(incoming_merge_forecast.map(|forecast| *forecast));
        changed |= self.lower_dispatch_barrier(pending);
        // Read with the agent at rest, so a departure its turn made is
        // reported as the turn ends.
        if let Some(departures) = checkout_departures {
            changed |= self.note_checkout_departures(&departures);
        }
        if !settled {
            self.observation_inputs.unsettled();
        }
        if changed || !self.done_landing_checked {
            self.done_landing_checked = self.fill_done_mark_once_landed();
        }
        changed
    }

    /// Explain an accepted revision's source fallback or inspection refusal
    /// once, including when a dormant accepted chat is reopened. This never
    /// wakes an agent or turns a repository failure into merge authority.
    pub fn note_classification_attention(&mut self) -> bool {
        if self.refresh_before_dispatch
            || self.revision_left_this_chat()
            || agent_is_working(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            )
        {
            return false;
        }
        let session = &self.host.session;
        let assessment = &session.workspace_assessment;
        if assessment.uncommitted()
            || !matches!(
                assessment.eligibility,
                HotReloadEligibility::MergeWithoutPreview {
                    source_refusal: Some(_),
                    ..
                } | HotReloadEligibility::InspectionFailed(_)
                    | HotReloadEligibility::ManualRequired { .. }
            )
        {
            return false;
        }
        let state = session.build_broker.build_state();
        // A failed repository inspection may not even have established HEAD.
        // Its last durable acceptance is still worth explaining, but is never
        // presented as proof that this unreadable worktree can be merged.
        let accepted = if session.build_readiness == BuildReadiness::Ready {
            Some(assessment.head_oid.as_str())
        } else {
            state
                .attestation
                .as_ref()
                .filter(|proof| {
                    matches!(
                        assessment.eligibility,
                        HotReloadEligibility::InspectionFailed(_)
                    ) && (assessment.head_oid.is_empty() || assessment.head_oid == proof.head_oid)
                })
                .map(|proof| proof.head_oid.as_str())
        };
        let Some(revision) = accepted.filter(|oid| !oid.is_empty()) else {
            return false;
        };
        if self.core.classification_notice_revisions.contains(revision) {
            return false;
        }
        let text = match &assessment.eligibility {
            HotReloadEligibility::MergeWithoutPreview { source_refusal: Some(reason), .. } => {
                let stops = seeddesk_workflow::preview_closure::root_code_stops_automatic_merges(
                    &session.ownership.store.shared_state_directory,
                );
                let action = assessment.root_code_changes.automatic_merge_refusal(stops).unwrap_or_else(||
                    "Use Merge untested, or let Auto merge queue it. After it lands, use Restart SeedDesk in the title bar.".to_owned());
                format!("The gate accepted this commit, but the running SeedDesk could not determine what a preview would carry. It is treated as a broker change, so no preview is available. {action} Reason: {reason}")
            }
            HotReloadEligibility::InspectionFailed(reason) => format!(
                "The gate accepted a commit in this chat, but SeedDesk could not inspect its changes. No merge or preview is offered, and Auto merge cannot proceed. Ask the agent to repair the repository inspection failure shown here; if a classifier repair has already landed, use Restart SeedDesk in the title bar. Reason: {reason}"
            ),
            HotReloadEligibility::ManualRequired { reasons } => format!(
                "The gate accepted this commit, but SeedDesk cannot merge its range automatically. Auto merge cannot proceed. Ask the agent to resolve this or integrate the work manually from {}. Reason: {}",
                session.workspace.path.display(), reasons.join("; ")
            ),
            _ => return false,
        };
        self.core.apply_and_record(crate::TranscriptRecord::Notice {
            item: format!("classification-attention:{revision}"),
            text,
            at_unix_ms: None,
        })
    }

    /// Lowers the post-turn barrier and must report changed even when the observation found no
    /// workspace diff: after a green gate readiness was already adopted, so failing to bump
    /// snapshot revision left windows polling NotModified with Try hidden. Both adopted and failed
    /// paths share this helper.
    fn lower_dispatch_barrier(&mut self, pending: HostWorkspaceObservationPending) -> bool {
        if !pending.required_before_dispatch || !self.refresh_before_dispatch {
            return false;
        }
        self.refresh_before_dispatch = false;
        true
    }

    /// Whether current HEAD was already handed to the merge manager (which rooted that exact
    /// commit, so rebasing/rebuilding it wastes a turn and gate); scoped to exact HEAD so
    /// subsequent commits resume normal work.
    pub fn revision_left_this_chat(&self) -> bool {
        crate::revision_left_this_chat(
            &self.host.session.workspace_assessment,
            self.host.session.candidate.as_ref(),
            self.merge_accepted_revision.as_deref(),
        )
    }

    /// Whether the merge manager returned this chat's proposal for conflict resolution (per the
    /// window's last report); the resolution is handed back automatically once gated and at rest.
    pub fn carries_delegated_conflict(&self) -> bool {
        self.merge_indicator == Some(ChatMergeIndicator::Conflict)
    }

    /// Single source of truth combining session candidate and merge-manager state so no caller sees
    /// half of a handoff. Automatic merge re-reads live store state (flake-hunt claim or auto-merge
    /// on self/coordinator) so a user message or toggle in another window disables it immediately.
    pub fn candidate_action(&self, request: CandidateRequest) -> Option<CandidateAction> {
        if crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        )
        .is_some()
        {
            return None;
        }
        if self.provider_parked() && !self.landing_wait_allows_merge() {
            return None;
        }
        // Conflict resolution returns to the existing merge-manager proposal automatically once
        // gated; offering a separate merge here would queue the same revision twice.
        if self.host.session.subagent_handoff.is_some() || self.carries_delegated_conflict() {
            return None;
        }
        // Child chats integrate only via their parent branch (self-landing coordinator children
        // have parent_chat() == None); suppress all Try/merge/auto-merge offers so a child range
        // containing unlanded parent work cannot be queued.
        if self.host.session.workspace.parent_chat().is_some() {
            return None;
        }
        if request == CandidateRequest::AutomaticMerge {
            if self
                .host
                .session
                .workspace_assessment
                .root_code_changes
                .automatic_merge_refusal(
                    seeddesk_workflow::preview_closure::root_code_stops_automatic_merges(
                        &self.host.session.ownership.store.shared_state_directory,
                    ),
                )
                .is_some()
            {
                return None;
            }
            let store = &self.host.session.ownership.store;
            let identity = &self.host.session.workspace.identity;
            if !crate::coordination::auto_merge_in_effect(store, identity)
                && (self.hunt_authority_veto
                    || !crate::flake_hunt::chat_is_automatic(
                        &store.shared_state_directory,
                        identity,
                    ))
            {
                return None;
            }
        }
        self.host.session.candidate_action(
            &self.core,
            self.merge_accepted_revision.as_deref(),
            request,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{
        commit_file, run_git, test_chat_store, test_created_record, test_repository,
    };
    use crate::MergeSource;

    #[test]
    fn a_disabled_preview_keeps_the_check_guidance_until_the_gate_passes() {
        let reason = crate::gate::RELEASE_AWAITS_APPROVAL_BEFORE_PREVIEW;
        assert_eq!(
            preview_disabled_status(reason, BuildReadiness::Required),
            format!("preview disabled: {reason}; run make check after the final commit")
        );
        assert_eq!(
            preview_disabled_status(reason, BuildReadiness::Ready),
            format!("preview disabled: {reason}")
        );
    }

    /// Verifies unread chats past the pass time budget are returned to the front of the store queue
    /// while loaded entries carry complete records so windows need no disk reads.
    #[test]
    fn discovery_reads_each_chats_records_within_the_passs_budget() {
        let (temporary, store) = test_chat_store();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let identities: Vec<String> = (0..4_u32)
            .map(|index| format!("{:032x}", 0xd15c_0000 + index))
            .collect();
        for (index, identity) in identities.iter().enumerate() {
            drop(
                store
                    .create_recorder(&test_created_record(identity, 1))
                    .unwrap(),
            );
            store
                .write_chat_name(identity, &format!("Chat {index}"))
                .unwrap();
        }
        store.write_chat_archived(&identities[1], true).unwrap();
        let slice = store
            .scan_unknown_chat_logs(
                &BTreeSet::new(),
                &BTreeSet::new(),
                None,
                MAX_CATALOG_CHAT_LOG_OPENS_PER_PASS,
            )
            .unwrap();
        let offered: Vec<String> = slice.logs.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(offered.len(), identities.len());

        // Every chat's records cost the pass half its budget.
        let mut loaded = 0;
        let started = seeddesk_core::clock::behaviour();
        let (read, read_whole) =
            read_discovered_chats(&store, slice.logs, started, false, |store, log| {
                let entry = load_chat_catalog_entry(store, log);
                loaded += 1;
                clock.advance(MAX_CATALOG_CHAT_LOG_OPEN_TIME / 2);
                entry
            });
        assert!(!read_whole, "the budget ran out before the slice did");
        assert_eq!(loaded, 2);
        let read_identities: Vec<&str> = read.iter().map(|chat| chat.identity.as_str()).collect();
        assert_eq!(read_identities, offered[..2]);
        for discovery in &read {
            let index = identities
                .iter()
                .position(|identity| identity == &discovery.identity)
                .unwrap();
            let entry = discovery.outcome.as_ref().unwrap().as_ref().unwrap();
            assert_eq!(
                entry.records.custom_name.as_deref(),
                Some(format!("Chat {index}").as_str()),
                "the worker reads the sidecars with the log"
            );
            assert_eq!(entry.records.archived, index == 1);
        }

        // What the pass had no time for is offered first next time.
        let known: BTreeSet<String> = read.iter().map(|chat| chat.identity.clone()).collect();
        let next = store
            .scan_unknown_chat_logs(
                &known,
                &BTreeSet::new(),
                None,
                MAX_CATALOG_CHAT_LOG_OPENS_PER_PASS,
            )
            .unwrap();
        let next: Vec<String> = next.logs.into_iter().map(|(id, _)| id).collect();
        assert_eq!(next[..2], offered[2..]);
    }

    /// Verifies awaited-chat budget edge cases: first is always read, budget overflow yields
    /// Unread, missing logs yield Absent, and discovery sharing the exhausted budget reads nothing.
    #[test]
    fn awaited_chats_are_read_whole_first_within_the_passs_budget() {
        let (temporary, store) = test_chat_store();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let identities: Vec<String> = (0..4_u32)
            .map(|index| format!("{:032x}", 0xa3a1_0000 + index))
            .collect();
        for (index, identity) in identities.iter().enumerate() {
            drop(
                store
                    .create_recorder(&test_created_record(identity, 1))
                    .unwrap(),
            );
            store
                .write_chat_name(identity, &format!("Awaited {index}"))
                .unwrap();
        }
        let missing = format!("{:032x}", 0xa3a1_ffff_u32);
        let mut awaited = vec![missing.clone()];
        awaited.extend(identities.iter().cloned());

        let started = seeddesk_core::clock::behaviour();
        let mut loaded = 0;
        let read = read_awaited_chats(&store, awaited, started, |store, log| {
            let entry = load_chat_catalog_entry(store, log);
            loaded += 1;
            clock.advance(MAX_CATALOG_CHAT_LOG_OPEN_TIME / 2);
            entry
        });
        assert_eq!(loaded, 2, "the budget bounds the reads");
        let answered: Vec<(&str, &str)> = read
            .iter()
            .map(|chat| {
                (
                    chat.identity.as_str(),
                    match &chat.read {
                        AwaitedChatRead::Loaded(_) => "loaded",
                        AwaitedChatRead::Absent => "absent",
                        AwaitedChatRead::Unread => "unread",
                    },
                )
            })
            .collect();
        assert_eq!(
            answered,
            [
                (missing.as_str(), "absent"),
                (identities[0].as_str(), "loaded"),
                (identities[1].as_str(), "loaded"),
                (identities[2].as_str(), "unread"),
                (identities[3].as_str(), "unread"),
            ]
        );
        for (chat, index) in read[1..3].iter().zip(0..) {
            let AwaitedChatRead::Loaded(entry) = &chat.read else {
                unreachable!();
            };
            assert_eq!(
                entry.records.custom_name.as_deref(),
                Some(format!("Awaited {index}").as_str()),
                "the worker reads the sidecars with the log"
            );
        }

        // The traversal of the same pass has no budget left for a read.
        let slice = store
            .scan_unknown_chat_logs(
                &BTreeSet::new(),
                &BTreeSet::new(),
                None,
                MAX_CATALOG_CHAT_LOG_OPENS_PER_PASS,
            )
            .unwrap();
        let (discovered, read_whole) =
            read_discovered_chats(&store, slice.logs, started, true, |_, _| {
                unreachable!("a spent budget reads nothing more")
            });
        assert!(discovered.is_empty());
        assert!(!read_whole);
    }

    /// A chat whose work another chat carried to canonical gets the durable
    /// landing marker its own landing would have written, which is what puts
    /// Canon on its row; a landing already recorded is never replaced.
    #[test]
    fn work_another_chat_landed_is_recorded_as_this_chats_landing() {
        let (_temporary, repository) = test_repository();
        let (_store_directory, store) = test_chat_store();
        let workspace = ChatWorkspace::create(&repository, 49).unwrap();
        let head_of = |checkout: &Path| {
            crate::tests_prelude::test_git_stdout(checkout, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_owned()
        };
        commit_file(&workspace.path, "work.txt", "this chat's work\n", "Work");
        let work = head_of(&workspace.path);

        let assessment = workspace.inspect().unwrap();
        record_own_work_on_canonical(&store, &workspace, &assessment);
        assert_eq!(
            store.read_chat_merged(&workspace.identity),
            None,
            "work still outstanding has not landed"
        );

        // -x gives the cherry-pick a distinct commit OID even within the same second.
        run_git(&repository, &["cherry-pick", "-x", &work]);
        run_git(
            &workspace.path,
            &["merge", "-q", "--no-edit", "--no-ff", "main"],
        );
        let assessment = workspace.inspect().unwrap();
        record_own_work_on_canonical(&store, &workspace, &assessment);
        assert_eq!(
            store.read_chat_merged(&workspace.identity),
            Some(head_of(&repository))
        );

        let own_landing = "e".repeat(40);
        store
            .write_chat_merged(&workspace.identity, &own_landing)
            .unwrap();
        record_own_work_on_canonical(&store, &workspace, &assessment);
        assert_eq!(
            store.read_chat_merged(&workspace.identity),
            Some(own_landing)
        );
    }

    #[track_caller]
    fn send_recovered_spend_observation(
        runtime: &mut ChatHostRuntime,
        workspace_epoch: u64,
        required_before_dispatch: bool,
    ) {
        let pending = HostWorkspaceObservationPending {
            serial: 1,
            workspace_epoch,
            provider_turn_epoch: runtime.provider_turn_epoch(),
            required_before_dispatch,
        };
        runtime.workspace_observation_pending = Some(pending);
        let mut queried = ChatSpend::default();
        queried.add_claude_usd(0.5);
        runtime.core.spend = queried.clone();
        runtime.core.spend.add_claude_usd(0.25);
        let mut recovered = queried.clone();
        recovered.add_claude_usd(9.0);
        runtime
            .workspace_observation_sender
            .send(WorkspaceObservationResult {
                serial: pending.serial,
                chat_identity: runtime.host.session.workspace.identity.clone(),
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_epoch: Some(pending.workspace_epoch),
                spend_observation: Some((
                    queried,
                    crate::SpendObservation {
                        spend: recovered.clone(),
                        persisted: recovered,
                        availability: crate::SpendAvailability::Readable,
                        provider_baselines: crate::ProviderSpendBaselines::default(),
                    },
                )),
                outcome: Ok(WorkspaceObservation::Local {
                    assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                    build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                    build_readiness: runtime.host.session.build_readiness,
                    build_state_revision: runtime.host.session.build_state_revision,
                    incoming_merge_forecast: None,
                }),
                settled: true,
                checkout_departures: None,
            })
            .unwrap();
    }

    #[test]
    fn recovered_cost_becomes_the_hosts_baseline_without_losing_later_charges() {
        let mut rig =
            crate::host::runtime::test_support::HostTestRig::single_socket(2393, "i-cost.sock");
        rig.runtime.core.spend_availability = crate::SpendAvailability::Unreadable {
            reason: "unreadable".to_owned(),
        };
        let epoch = rig.runtime.host.session.workspace_observation_epoch;
        send_recovered_spend_observation(&mut rig.runtime, epoch, false);
        assert!(rig.runtime.poll_workspace_observation_result());
        assert_eq!(rig.runtime.core.spend.claude_usd, 9.75);
        assert_eq!(rig.runtime.core.spend_persisted.claude_usd, 9.5);
        assert!(!rig.runtime.core.spend_availability.unreadable());
        rig.runtime.core.spend.add_claude_usd(0.25);
        assert_eq!(rig.runtime.core.spend.claude_usd, 10.0);
    }

    #[test]
    fn a_superseded_workspace_result_still_adopts_its_durable_cost_baseline() {
        let mut rig = crate::host::runtime::test_support::HostTestRig::single_socket(
            2396,
            "i-cost-stale.sock",
        );
        rig.runtime.refresh_before_dispatch = true;
        let stale_epoch = rig.runtime.host.session.workspace_observation_epoch + 1;
        send_recovered_spend_observation(&mut rig.runtime, stale_epoch, true);
        assert!(rig.runtime.poll_workspace_observation_result());
        assert_eq!(rig.runtime.core.spend.claude_usd, 9.75);
        assert_eq!(rig.runtime.core.spend_persisted.claude_usd, 9.5);
        assert!(
            rig.runtime.refresh_before_dispatch,
            "stale workspace facts still cannot lower the barrier"
        );
    }

    #[test]
    fn the_status_line_carries_the_conflict_clause_only_beside_the_measured_commit() {
        let head = "c".repeat(40);
        let assessment = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            head_oid: head.clone(),
            proposal_base_oid: "b".repeat(40),
            dirty: false,
            changed_paths: vec!["src/notepad.rs".to_owned()],
            eligibility: HotReloadEligibility::HotReloadable,
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        };
        let forecast = IncomingMergeForecast {
            head_oid: head.clone(),
            incoming_oid: "d".repeat(40),
            source: MergeSource::Integration,
            conflicts: vec!["src/notepad.rs".to_owned()],
            conflict_count: 1,
            merged_tree: "f".repeat(40),
        };
        assert_eq!(
            forecast_status_clause(&assessment, Some(&forecast), "main", None).as_deref(),
            Some("; currently conflicts with the Merge Manager's integration (one file)")
        );

        // A clean forecast, a forecast for a commit the chat has left, a chat
        // whose revision is a merge repair, and a range that cannot be merged
        // all say nothing.
        let clean = IncomingMergeForecast {
            conflicts: Vec::new(),
            conflict_count: 0,
            ..forecast.clone()
        };
        assert_eq!(
            forecast_status_clause(&assessment, Some(&clean), "main", None),
            None
        );
        let stale = IncomingMergeForecast {
            head_oid: "e".repeat(40),
            ..forecast.clone()
        };
        assert_eq!(
            forecast_status_clause(&assessment, Some(&stale), "main", None),
            None
        );
        assert_eq!(
            forecast_status_clause(
                &assessment,
                Some(&forecast),
                "main",
                Some(MergeRepairState::Pending)
            ),
            None
        );
        let unmergeable = WorkspaceAssessment {
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                paths: Vec::new(),
            },
            eligibility: HotReloadEligibility::CommitRequired,
            ..assessment.clone()
        };
        assert_eq!(
            forecast_status_clause(&unmergeable, Some(&forecast), "main", None),
            None
        );
    }

    #[test]
    fn an_absent_final_log_never_deletes_a_chat_whose_publication_is_in_flight() {
        assert!(!missing_log_proves_chat_deleted(true, false));
        assert!(!missing_log_proves_chat_deleted(false, true));
        assert!(missing_log_proves_chat_deleted(false, false));
    }
}
