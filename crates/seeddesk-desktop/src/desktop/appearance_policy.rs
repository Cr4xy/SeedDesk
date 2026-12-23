//! Appearance mutations and image decoding are generation policy. The broker's
//! existing authenticated service relay carries only the request and answer.
use super::*;
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use seeddesk_ui::appearance::{
    self as visual,
    service::{Operation, Output, Reply, Request},
    theme::daylight::Step,
    Image, Store,
};
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt, sync::mpsc, thread};

pub(super) const APPEARANCE_RECOVERY_ARGUMENT: &str = "--seeddesk-recover-appearance";

thread_local! {
    pub(super) static APPEARANCE_RECOVERY: Cell<bool> = const { Cell::new(false) };
    /// Process-wide flag (unlike one-shot APPEARANCE_RECOVERY): a recovery worker may be restored
    /// multiple times before adoption.
    pub(super) static RECOVERY_REPLACEMENT: Cell<bool> = const { Cell::new(false) };
    /// The theme recovery replaced with Original, from the moment this worker
    /// committed Original until its recovering restore asks for the theme's
    /// investigation.
    pub(super) static ABANDONED_THEME: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Only the replacement worker enters after its predecessor stops. Non-Original themes switch back
/// to Original and record the abandoned theme for investigation; Original keeps saved preferences
/// intact and starts fresh without transient state.
pub(super) fn recover_appearance() -> std::result::Result<(), String> {
    let store = store()?;
    recover_appearance_in(&store)
}

pub(super) fn recover_appearance_in(store: &Store) -> std::result::Result<(), String> {
    with_preferences_lock(
        store,
        CrossProcessLockPurpose::AppearancePreferencesRecovery,
        false,
        |store| {
            let snapshot = store.load()?;
            if snapshot.preferences.theme.is_original() {
                ABANDONED_THEME.with(|theme| theme.replace(None));
                return Ok(());
            }
            let abandoned = snapshot.preferences.theme.as_str().to_owned();
            let preferences = visual::Preferences {
                theme: Default::default(),
                ..snapshot.preferences
            };
            store.commit(snapshot.revision, preferences)?;
            ABANDONED_THEME.with(|theme| theme.replace(Some(abandoned)));
            Ok(())
        },
    )
}

struct Job {
    id: u64,
    owner: DesktopApplicationInstance,
    result: mpsc::Receiver<Reply>,
    completed: Option<Reply>,
    /// Whether a Poll took the answer: one already given is not kept for
    /// another once a newer job replaces this one.
    taken: bool,
}

thread_local! {
    static APPEARANCE_CLIENT: RefCell<Option<visual::Client>> = const { RefCell::new(None) };
    static THEME_CATALOGUE: RefCell<Option<visual::theme::repository::CatalogueClient>> = const { RefCell::new(None) };
    static APPEARANCE_JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
    static APPEARANCE_QUERY: RefCell<Vec<QueryJob>> = const { RefCell::new(Vec::new()) };
    static APPEARANCE_QUERY_WAITING: RefCell<Vec<QueryWanted>> = const { RefCell::new(Vec::new()) };
    /// Random per-generation job ID base so Polls for a predecessor's jobs are not misidentified as
    /// ours.
    static FIRST_APPEARANCE_JOB: u64 = first_appearance_job();
    static NEXT_APPEARANCE_JOB: Cell<u64> = Cell::new(FIRST_APPEARANCE_JOB.with(|first| *first));
}

/// A random start for this generation's jobs, with room for more jobs after
/// it than any generation starts.
fn first_appearance_job() -> u64 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let mut start = [0; 8];
    start.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(start) >> 2
}

fn started_here(job: u64) -> bool {
    FIRST_APPEARANCE_JOB.with(|first| job > *first)
        && NEXT_APPEARANCE_JOB.with(|next| job <= next.get())
}

struct QueryWanted {
    id: u64,
    owner: DesktopApplicationInstance,
    store: Store,
    /// The owner's earlier Queries this one replaced: a Poll for one of
    /// them is answered with this one's snapshot, the same current one.
    superseded: Vec<u64>,
}

struct QueryJob {
    id: u64,
    owner: Option<DesktopApplicationInstance>,
    superseded: Vec<u64>,
    result: mpsc::Receiver<std::result::Result<visual::Snapshot, String>>,
    completed: Option<std::result::Result<visual::Snapshot, String>>,
}

fn next_appearance_job() -> Option<u64> {
    NEXT_APPEARANCE_JOB.with(|next| {
        let id = next.get().checked_add(1)?;
        next.set(id);
        Some(id)
    })
}

fn start_query(wanted: QueryWanted) -> QueryJob {
    let (sender, result) = mpsc::sync_channel(1);
    let started = thread::Builder::new()
        .name("appearance-read".into())
        .spawn(move || {
            let _ = sender.send(wanted.store.load());
            // A Poll held for this answer is answered on the wake it rings.
            crate::desktop::ring_doorbell();
        });
    QueryJob {
        id: wanted.id,
        owner: Some(wanted.owner),
        superseded: wanted.superseded,
        result,
        completed: started.err().map(|error| {
            eprintln!("appearance_reader_not_started error={error}");
            Err("The appearance preferences could not be read. Close and reopen Settings to try again.".into())
        }),
    }
}

const MAX_SUPERSEDED_QUERIES: usize = 4;

/// The Queries a newer one answers for once it replaced the Query `older`
/// with the ones that answered for: the most recent of them, oldest first.
fn superseding(older: u64, older_superseded: Vec<u64>, newer_superseded: Vec<u64>) -> Vec<u64> {
    let mut superseded = older_superseded;
    superseded.push(older);
    superseded.extend(newer_superseded);
    let excess = superseded.len().saturating_sub(MAX_SUPERSEDED_QUERIES);
    superseded.drain(..excess);
    superseded
}

fn queue_appearance_query(mut wanted: QueryWanted) {
    APPEARANCE_QUERY_WAITING.with(|held| {
        let mut waiting = held.borrow_mut();
        if let Some(index) = waiting.iter().position(|old| old.owner == wanted.owner) {
            let older = waiting.remove(index);
            wanted.superseded = superseding(
                older.id,
                older.superseded,
                std::mem::take(&mut wanted.superseded),
            );
        }
        waiting.push(wanted);
    });
}

fn observe_query_results(held: &mut [QueryJob]) {
    for job in held.iter_mut().filter(|job| job.completed.is_none()) {
        match job.result.try_recv() {
            Ok(result) => job.completed = Some(result),
            Err(mpsc::TryRecvError::Disconnected) => job.completed = Some(Err("The appearance preferences could not be read. Close and reopen Settings to try again.".into())),
            Err(mpsc::TryRecvError::Empty) => {},
        }
    }
}

fn advance_queries_with(mut start: impl FnMut(QueryWanted) -> QueryJob) {
    APPEARANCE_QUERY.with(|held| {
        let mut held = held.borrow_mut();
        observe_query_results(&mut held);
        APPEARANCE_QUERY_WAITING.with(|waiting| {
            let mut waiting = waiting.borrow_mut();
            let requested = std::mem::take(&mut *waiting);
            for mut wanted in requested {
                if let Some(index) = held.iter().position(|job| job.owner == Some(wanted.owner)) {
                    if held[index].completed.is_none() {
                        waiting.push(wanted);
                        continue;
                    }
                    let older = held.remove(index);
                    wanted.superseded = superseding(
                        older.id,
                        older.superseded,
                        std::mem::take(&mut wanted.superseded),
                    );
                }
                if let Some(orphan) = held
                    .iter_mut()
                    .find(|job| job.owner.is_none() && job.completed.is_none())
                {
                    orphan.owner = Some(wanted.owner);
                    orphan.id = wanted.id;
                    orphan.superseded = wanted.superseded;
                } else {
                    held.push(start(wanted));
                }
            }
        });
        held.retain(|job| job.owner.is_some() || job.completed.is_none());
    });
}

fn query_reply(
    state: &DesktopState,
    selection: Point,
    owner: DesktopApplicationInstance,
    id: u64,
) -> Option<Reply> {
    // A Query a newer one of the owner's replaced is answered with the
    // newer one's snapshot: both ask for the current one.
    let answers = |own: u64, superseded: &[u64]| own == id || superseded.contains(&id);
    if APPEARANCE_QUERY_WAITING.with(|waiting| {
        waiting
            .borrow()
            .iter()
            .any(|waiting| waiting.owner == owner && answers(waiting.id, &waiting.superseded))
    }) {
        return Some(Reply::Pending { job: id });
    }
    APPEARANCE_QUERY.with(|held| {
        let held = held.borrow();
        let job = held
            .iter()
            .find(|job| job.owner == Some(owner) && answers(job.id, &job.superseded))?;
        Some(match &job.completed {
            Some(Ok(snapshot)) => Reply::Current {
                warnings: snapshot
                    .warnings()
                    .into_iter()
                    .chain(background_warnings())
                    .collect(),
                snapshot: snapshot.clone(),
                outputs: screens(&state.displays, &state.outputs, selection),
            },
            Some(Err(reason)) => unavailable(reason.clone()),
            None => Reply::Pending { job: id },
        })
    })
}

/// A Poll for a job still running, answered when the job is done: the
/// caller waits on its reply instead of asking again on a timer of its own.
/// The job's worker rings the generation's doorbell when it has answered.
struct HeldPoll {
    request: u64,
    owner: DesktopApplicationInstance,
    job: u64,
    /// When it was held, so a job that never finishes is answered Pending
    /// after [`HELD_POLL_LIMIT`] and its caller decides for itself.
    since: std::time::Instant,
}

thread_local! {
    static HELD_POLLS: RefCell<Vec<HeldPoll>> = const { RefCell::new(Vec::new()) };
    /// Polls the generation this one replaced was holding: their jobs
    /// ended with it, so each is answered that the desktop was reloaded.
    static RELOADED_POLLS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    /// Held poll replies sent in the latest response; retried via OWED_ANSWERS if the broker
    /// discards it.
    static UNSETTLED_ANSWERS: RefCell<Vec<(u64, Reply)>> = const { RefCell::new(Vec::new()) };
    /// Answers to held Polls decided but not yet taken by the broker, given
    /// on the next turn: ones it discarded with the answer carrying them,
    /// and ones a replaced generation had decided.
    static OWED_ANSWERS: RefCell<Vec<(u64, Reply)>> = const { RefCell::new(Vec::new()) };
    /// Finished job answers held until their owner's Poll arrives, surviving job replacement.
    /// Replacing a finished job keeps only the owner's latest, though reloads can leave several per
    /// owner; capped at `MAX_HELD_POLLS` globally, dropping oldest first.
    static FINISHED_JOBS: RefCell<Vec<FinishedJob>> = const { RefCell::new(Vec::new()) };
    /// Generation ID so restoring our own export (e.g. catalog refresh) does not drop live held
    /// Polls.
    static HOLDER: String = uuid::Uuid::new_v4().simple().to_string();
}

/// Max Polls handed on at reload, matching the broker's waiting-request cap
/// (`MAX_DESKTOP_SERVICE_REQUESTS`). Running jobs hold Polls rather than replying Pending
/// immediately to avoid busy client retry round-trips.
pub(super) const MAX_HELD_POLLS: usize =
    seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_REQUESTS;
/// How soon a generation without a doorbell looks again at a job a Poll
/// waits for. Reading or saving preferences takes a few milliseconds.
const HELD_POLL_WAKE_MICROS: u64 = 20_000;
/// Must stay well below seeddesk-app-services's 4s call timeout so callers get Pending and retry
/// instead of timing out.
const HELD_POLL_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);
/// What a Poll held when the desktop was reloaded is answered: the job it
/// waited for ended with the generation that ran it. Every caller of the
/// service reads it, so it names none; Settings adds its own advice.
const RELOADED: &str = visual::service::RELOADED;
const REPLACED: &str = visual::service::REPLACED;

/// A job that finished and was replaced before its owner's Poll took its
/// answer.
struct FinishedJob {
    owner: DesktopApplicationInstance,
    job: u64,
    reply: Reply,
}

fn keep_finished(owner: DesktopApplicationInstance, job: u64, reply: Reply) {
    FINISHED_JOBS.with(|finished| {
        let mut finished = finished.borrow_mut();
        finished.retain(|kept| kept.owner != owner);
        if finished.len() == MAX_HELD_POLLS {
            finished.remove(0);
        }
        finished.push(FinishedJob { owner, job, reply });
    });
}

fn appearance_job_free(held: &mut Option<Job>) -> bool {
    held.as_mut().is_none_or(|job| {
        observe_job(job);
        job.completed.is_some()
    })
}

fn observe_job(job: &mut Job) {
    if job.completed.is_none() {
        match job.result.try_recv() {
            Ok(reply) => job.completed = Some(reply),
            Err(mpsc::TryRecvError::Disconnected) => job.completed = Some(unavailable("The appearance operation stopped before answering. Close and reopen Settings to see where things stand.")),
            Err(mpsc::TryRecvError::Empty) => {},
        }
    }
}

/// Starts `job` in place of the finished one `held` names, whose answer
/// waits for its owner's Poll: that Poll may not have come yet.
fn replace_appearance_job(held: &mut Option<Job>, job: Job) {
    if let Some(Job {
        id,
        owner,
        completed: Some(reply),
        taken: false,
        ..
    }) = held.take()
    {
        keep_finished(owner, id, reply);
    }
    *held = Some(job);
}

fn selection_of(state: &DesktopState, owner: DesktopApplicationInstance) -> Point {
    state
        .windows
        .iter()
        .find(|window| window.application_instance == Some(owner))
        .map_or(state.pointer, |window| Point {
            x: f64::from(window.rectangle.x + window.rectangle.width / 2),
            y: f64::from(window.rectangle.y + window.rectangle.height / 2),
        })
}

fn poll_reply(state: &DesktopState, owner: DesktopApplicationInstance, job: u64) -> Reply {
    advance_queries_with(start_query);
    job_reply(state, owner, job, true)
}

/// What `job` of `owner`'s answers now, Pending while it runs. A finished
/// job a newer one replaced answers what it finished with, once, if `take`.
fn job_reply(
    state: &DesktopState,
    owner: DesktopApplicationInstance,
    job: u64,
    take: bool,
) -> Reply {
    if let Some(reply) = query_reply(state, selection_of(state, owner), owner, job) {
        return reply;
    }
    APPEARANCE_JOB.with(|held| {
        let mut held = held.borrow_mut();
        let Some(current) = held
            .as_mut()
            .filter(|current| current.id == job && current.owner == owner)
        else {
            let finished = FINISHED_JOBS.with(|finished| {
                let mut finished = finished.borrow_mut();
                let index = finished
                    .iter()
                    .position(|kept| kept.owner == owner && kept.job == job)?;
                Some(if take {
                    finished.remove(index).reply
                } else {
                    finished[index].reply.clone()
                })
            });
            // Else a job this generation started was replaced by a newer
            // one, and any other ended with the generation that ran it.
            return finished.unwrap_or_else(|| {
                unavailable(if started_here(job) {
                    REPLACED
                } else {
                    RELOADED
                })
            });
        };
        observe_job(current);
        current.taken |= take && current.completed.is_some();
        current.completed.clone().unwrap_or(Reply::Pending { job })
    })
}

pub(super) fn answer_held_appearance_polls(state: &DesktopState) -> DesktopAction {
    let held = HELD_POLLS.with(|held| std::mem::take(&mut *held.borrow_mut()));
    let mut answers = OWED_ANSWERS
        .with(|discarded| std::mem::take(&mut *discarded.borrow_mut()))
        .into_iter()
        .chain(
            RELOADED_POLLS
                .with(|reloaded| std::mem::take(&mut *reloaded.borrow_mut()))
                .into_iter()
                .map(|request| (request, unavailable(RELOADED))),
        )
        .map(|(request, reply)| held_answer(request, reply))
        .collect::<Vec<_>>();
    let mut still = Vec::new();
    for poll in held {
        let reply = poll_reply(state, poll.owner, poll.job);
        if matches!(reply, Reply::Pending { .. })
            && seeddesk_core::clock::behaviour_since(poll.since) < HELD_POLL_LIMIT
        {
            still.push(poll);
        } else {
            answers.push(held_answer(poll.request, reply));
        }
    }
    HELD_POLLS.with(|held| held.borrow_mut().extend(still));
    desktop_actions(answers)
}

/// The answer to a held Poll, remembered until the broker settles the answer
/// carrying it.
fn held_answer(request: u64, reply: Reply) -> DesktopAction {
    UNSETTLED_ANSWERS.with(|unsettled| unsettled.borrow_mut().push((request, reply.clone())));
    answer(request, reply)
}

/// The broker took this generation's latest answer, and the answers to
/// held Polls it carried with it.
pub(super) fn settle_appearance_answers() {
    UNSETTLED_ANSWERS.with(|unsettled| unsettled.borrow_mut().clear());
}

/// The broker discarded this generation's latest answer: the answers to
/// held Polls it carried are given again on the next turn.
pub(super) fn discard_appearance_answers() {
    let discarded =
        UNSETTLED_ANSWERS.with(|unsettled| std::mem::take(&mut *unsettled.borrow_mut()));
    if discarded.is_empty() {
        return;
    }
    OWED_ANSWERS.with(|again| {
        let mut again = again.borrow_mut();
        let later = std::mem::replace(&mut *again, discarded);
        again.extend(later);
    });
    if doorbell_available() {
        crate::desktop::ring_doorbell();
    }
}

#[cfg(test)]
pub(super) fn held_appearance_poll_requests() -> Vec<u64> {
    let mut requests =
        RELOADED_POLLS.with(|reloaded| reloaded.borrow().iter().copied().collect::<Vec<_>>());
    OWED_ANSWERS.with(|owed| {
        requests.extend(owed.borrow().iter().map(|(request, _)| *request));
    });
    HELD_POLLS.with(|held| requests.extend(held.borrow().iter().map(|poll| poll.request)));
    distinct_and_bounded(requests)
}

/// What an export hands the generation replacing this one, so every
/// request it owes is answered and no job that finished is reported lost.
pub(super) struct AppearanceHandOff {
    /// Every request owed. Those without a decided answer are answered that
    /// the desktop was reloaded: their jobs end with this generation.
    pub(super) requests: Vec<u64>,
    pub(super) answered: Vec<(u64, serde_json::Value)>,
    pub(super) finished: Vec<FinishedAppearanceJob>,
    pub(super) holder: String,
}

/// What this generation's export hands on: each request once, and no more
/// than [`MAX_HELD_POLLS`] of each kind. A request past the bound keeps
/// waiting until its caller's own bound gives up on it.
pub(super) fn appearance_hand_off(state: &DesktopState) -> AppearanceHandOff {
    // What finished meanwhile hands on its answer, whether or not a Poll is
    // held for it, and nothing starts.
    APPEARANCE_QUERY.with(|held| observe_query_results(&mut held.borrow_mut()));
    APPEARANCE_JOB.with(|held| {
        if let Some(job) = held.borrow_mut().as_mut() {
            observe_job(job);
        }
    });
    let encode = |reply: &Reply| serde_json::to_value(reply).expect("an appearance reply encodes");
    let mut answered = OWED_ANSWERS.with(|owed| {
        owed.borrow()
            .iter()
            .map(|(request, reply)| (*request, encode(reply)))
            .collect::<Vec<_>>()
    });
    let mut requests =
        RELOADED_POLLS.with(|reloaded| reloaded.borrow().iter().copied().collect::<Vec<_>>());
    let held = HELD_POLLS.with(|held| {
        held.borrow()
            .iter()
            .map(|poll| (poll.request, poll.owner, poll.job))
            .collect::<Vec<_>>()
    });
    // The jobs whose answer a held Poll's request already carries.
    let mut given = Vec::new();
    for (request, owner, job) in held {
        match job_reply(state, owner, job, false) {
            Reply::Pending { .. } => requests.push(request),
            reply => {
                answered.push((request, encode(&reply)));
                given.push((request, owner, job));
            }
        }
    }
    let mut decided = Vec::new();
    answered.retain(|(request, _)| {
        if decided.contains(request) || decided.len() == MAX_HELD_POLLS {
            return false;
        }
        decided.push(*request);
        true
    });
    // Each answer is handed on once: with its request, or else as its job's.
    given.retain(|(request, ..)| decided.contains(request));
    let given = |by: DesktopApplicationInstance, finished: u64| {
        given
            .iter()
            .any(|(_, owner, job)| (*owner, *job) == (by, finished))
    };
    // Include decided requests in requests for backward compatibility with older generations that
    // only read requests.
    decided.extend(requests);
    let requests = decided;
    let mut finished = FINISHED_JOBS.with(|finished| {
        finished
            .borrow()
            .iter()
            .filter(|kept| !given(kept.owner, kept.job))
            .map(|kept| FinishedAppearanceJob {
                owner: kept.owner,
                job: kept.job,
                reply: encode(&kept.reply),
            })
            .collect::<Vec<_>>()
    });
    APPEARANCE_JOB.with(|held| {
        if let Some(Job {
            id,
            owner,
            completed: Some(reply),
            taken: false,
            ..
        }) = &*held.borrow()
        {
            if !given(*owner, *id) {
                finished.push(FinishedAppearanceJob {
                    owner: *owner,
                    job: *id,
                    reply: encode(reply),
                });
            }
        }
    });
    let excess = finished.len().saturating_sub(MAX_HELD_POLLS);
    finished.drain(..excess);
    AppearanceHandOff {
        requests: distinct_and_bounded(requests),
        answered,
        finished,
        holder: HOLDER.with(Clone::clone),
    }
}

fn distinct_and_bounded(requests: Vec<u64>) -> Vec<u64> {
    let mut distinct = Vec::with_capacity(requests.len().min(MAX_HELD_POLLS));
    for request in requests {
        if distinct.len() == MAX_HELD_POLLS {
            break;
        }
        if !distinct.contains(&request) {
            distinct.push(request);
        }
    }
    distinct
}

/// Adopts held Polls from restored state to answer on `appearance_wake` (restore itself sends no
/// broker reply). Ignores self-written exports; another process's export replaces earlier ones
/// because full reload restores twice (warmup and commit).
pub(super) fn adopt_reloaded_appearance_polls(state: &mut DesktopState) {
    let generation = generation_state(state);
    let (requests, answered, finished, holder) = (
        generation.held_appearance_polls.clone(),
        generation.answered_appearance_polls.clone(),
        generation.finished_appearance_jobs.clone(),
        generation.held_appearance_polls_holder.clone(),
    );
    if !requests.is_empty() || !answered.is_empty() || !finished.is_empty() || holder.is_some() {
        update_generation_state(state, |generation| {
            generation.held_appearance_polls.clear();
            generation.answered_appearance_polls.clear();
            generation.finished_appearance_jobs.clear();
            generation.held_appearance_polls_holder = None;
        });
    }
    if holder.is_some_and(|holder| HOLDER.with(|own| *own == holder)) {
        return;
    }
    let mut taken = HELD_POLLS.with(|held| {
        held.borrow()
            .iter()
            .map(|poll| poll.request)
            .collect::<Vec<_>>()
    });
    // An answer that does not read as one says the desktop was reloaded.
    let decode = |reply: serde_json::Value| {
        serde_json::from_value::<Reply>(reply).unwrap_or_else(|_| unavailable(RELOADED))
    };
    let mut owed = Vec::new();
    for (request, reply) in answered {
        if owed.len() < MAX_HELD_POLLS && !taken.contains(&request) {
            taken.push(request);
            owed.push((request, decode(reply)));
        }
    }
    let requests = distinct_and_bounded(
        requests
            .into_iter()
            .filter(|request| !taken.contains(request))
            .collect(),
    );
    let mut kept = Vec::new();
    for job in finished.into_iter().rev() {
        if kept.len() < MAX_HELD_POLLS
            && !kept
                .iter()
                .any(|kept: &FinishedJob| (kept.owner, kept.job) == (job.owner, job.job))
        {
            kept.insert(
                0,
                FinishedJob {
                    owner: job.owner,
                    job: job.job,
                    reply: decode(job.reply),
                },
            );
        }
    }
    let any = !requests.is_empty() || !owed.is_empty();
    RELOADED_POLLS.with(|reloaded| *reloaded.borrow_mut() = requests);
    OWED_ANSWERS.with(|answers| *answers.borrow_mut() = owed);
    FINISHED_JOBS.with(|jobs| *jobs.borrow_mut() = kept);
    if any && doorbell_available() {
        crate::desktop::ring_doorbell();
    }
}

pub(super) fn appearance_request_closed(request: u64) {
    HELD_POLLS.with(|held| held.borrow_mut().retain(|poll| poll.request != request));
    RELOADED_POLLS.with(|reloaded| reloaded.borrow_mut().retain(|held| *held != request));
    OWED_ANSWERS.with(|discarded| {
        discarded
            .borrow_mut()
            .retain(|(answered, _)| *answered != request);
    });
}

pub(super) fn appearance_owner_exited(owner: DesktopApplicationInstance) {
    HELD_POLLS.with(|held| held.borrow_mut().retain(|poll| poll.owner != owner));
    FINISHED_JOBS.with(|finished| finished.borrow_mut().retain(|kept| kept.owner != owner));
    // Its job's answer has nobody left to take it: a finished job goes, and
    // one still running, which still keeps another from starting, leaves
    // none behind.
    APPEARANCE_JOB.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(job) = held.as_mut().filter(|job| job.owner == owner) {
            observe_job(job);
            job.taken = true;
            if job.completed.is_some() {
                *held = None;
            }
        }
    });
    APPEARANCE_QUERY_WAITING
        .with(|waiting| waiting.borrow_mut().retain(|wanted| wanted.owner != owner));
    APPEARANCE_QUERY.with(|held| {
        for job in held
            .borrow_mut()
            .iter_mut()
            .filter(|job| job.owner == Some(owner))
        {
            job.owner = None;
        }
    });
}

fn store() -> std::result::Result<Store, String> {
    let home = session_home().ok_or("The desktop has not finished starting. Try again shortly.")?;
    Ok(Store::new(visual::directory_for_home(home)).showing(SHOWN_DAYLIGHT.with(Clone::clone)))
}

thread_local! {
    /// The step of the day this generation publishes the chosen theme at,
    /// which every store it makes shares with the workers it hands them to.
    static SHOWN_DAYLIGHT: visual::ShownDaylight = visual::ShownDaylight::default();
    static PUBLISHED_DAYLIGHT: Cell<Option<Step>> = const { Cell::new(None) };
}

fn daylight_at(hour: u8, minute: u8) -> Step {
    Step::at(hour, minute)
}

fn daylight_now() -> Step {
    let seconds = libc::time_t::try_from(seeddesk_core::clock::wall_since_epoch().as_secs())
        .unwrap_or_default();
    seeddesk_core::clock::local_time(seconds).map_or(Step::DAY, |tm| {
        daylight_at(
            u8::try_from(tm.tm_hour).unwrap_or_default(),
            u8::try_from(tm.tm_min).unwrap_or_default(),
        )
    })
}

/// Updates the published theme when the daylight step advances: `visual::theme::daylight` themes
/// trigger redraws at most a few dozen times a day while others skip identical writes. Retries on
/// the next tick if another process holds the lock.
pub(super) fn follow_daylight(time: WallClockTime) {
    if APPEARANCE_CLIENT.with(|held| held.borrow().is_none()) {
        return;
    }
    if let Ok(store) = store() {
        follow_daylight_in(&store, time);
    }
}

fn follow_daylight_in(store: &Store, time: WallClockTime) {
    let step = daylight_at(time.hour, time.minute);
    if PUBLISHED_DAYLIGHT.with(Cell::get) == Some(step) {
        return;
    }
    store.daylight.set(step);
    if !store.path().exists() || with_write_lock(store, Store::republish_theme).is_ok() {
        PUBLISHED_DAYLIGHT.with(|published| published.set(Some(step)));
    }
}

fn publish_catalogue_themes(
    store: &Store,
    themes: Arc<visual::theme::repository::AvailableThemes>,
) -> std::result::Result<(), String> {
    visual::theme::repository::adopt_available(themes);
    with_write_lock(store, Store::republish_theme)
}

pub(super) fn initialize_appearance() -> Result<()> {
    let store = store().map_err(anyhow::Error::msg)?;
    let home =
        session_home().ok_or_else(|| anyhow::anyhow!("The desktop has no home directory."))?;
    let publication_store = store.clone();
    let catalogue = visual::theme::repository::CatalogueClient::new_with_inactive_update(
        home.to_owned(),
        move |snapshot| publish_catalogue_themes(&publication_store, snapshot),
    )
    .map_err(anyhow::Error::msg)?;
    visual::theme::repository::adopt_available(catalogue.snapshot());
    // The theme is published at the hour it is, not first at noon, before
    // the appearance reader loads its initial snapshot and before the
    // catalogue watcher begins background publication on the same write lock.
    let step = daylight_now();
    SHOWN_DAYLIGHT.with(|shown| shown.set(step));
    republish_theme(&store);
    PUBLISHED_DAYLIGHT.with(|published| published.set(Some(step)));
    // The reader rings when the person's appearance changes, so the desktop
    // takes it in at once rather than looking on a timer.
    let client = visual::Client::notifying(store.clone(), Arc::new(ring_doorbell))
        .map_err(anyhow::Error::msg)?;
    APPEARANCE_CLIENT.with(|held| *held.borrow_mut() = Some(client));
    particles::warm_theme_sprites();
    catalogue.activate_updates();
    THEME_CATALOGUE.with(|held| *held.borrow_mut() = Some(catalogue));
    Ok(())
}

/// Republishes the chosen theme so running apps receive updated theme files and pre-theme profiles
/// gain one. Skips identical writes and missing preferences (rendered as Original), and yields if a
/// predecessor's save holds the lock.
fn republish_theme(store: &Store) {
    if !store.path().exists() {
        return;
    }
    if let Err(error) = with_write_lock(store, Store::republish_theme) {
        eprintln!("the chosen theme could not be published: {error}");
    }
}

pub(super) fn appearance_wake_pending() -> bool {
    RELOADED_POLLS.with(|reloaded| !reloaded.borrow().is_empty())
        || OWED_ANSWERS.with(|discarded| !discarded.borrow().is_empty())
        || HELD_POLLS.with(|held| !held.borrow().is_empty())
        || APPEARANCE_QUERY.with(|held| held.borrow().iter().any(|job| job.completed.is_none()))
        || (!doorbell_available() && APPEARANCE_CLIENT.with(|held| held.borrow().is_some()))
}

pub(super) fn appearance_wake(state: &mut DesktopState) {
    // Use a timer wake for reloaded/owed polls because a restore's doorbell can ring before the
    // broker listens.
    if RELOADED_POLLS.with(|reloaded| !reloaded.borrow().is_empty())
        || OWED_ANSWERS.with(|discarded| !discarded.borrow().is_empty())
    {
        request_wake(state, HELD_POLL_WAKE_MICROS);
    }
    let oldest = HELD_POLLS.with(|held| held.borrow().iter().map(|poll| poll.since).min());
    if let Some(oldest) = oldest {
        let left = HELD_POLL_LIMIT.saturating_sub(seeddesk_core::clock::behaviour_since(oldest));
        let micros = u64::try_from(left.as_micros()).unwrap_or(u64::MAX);
        request_wake(
            state,
            if doorbell_available() {
                micros
            } else {
                micros.min(HELD_POLL_WAKE_MICROS)
            },
        );
    }
    advance_queries_with(start_query);
    if APPEARANCE_QUERY.with(|held| held.borrow().iter().any(|job| job.completed.is_none())) {
        request_wake(state, 200_000);
    }
    // A desktop the reader can ring needs no look on a timer.
    if !doorbell_available() && APPEARANCE_CLIENT.with(|held| held.borrow().is_some()) {
        request_wake(state, 200_000);
    }
}

pub(super) fn poll_appearance() -> bool {
    crate::appearance_import::reap_stopping();
    let catalogue_changed = THEME_CATALOGUE.with(|held| {
        let mut held = held.borrow_mut();
        let Some(catalogue) = held.as_mut() else {
            return false;
        };
        if !catalogue.poll() {
            return false;
        }
        visual::theme::repository::adopt_available(catalogue.snapshot());
        if let Some(error) = catalogue.error() {
            eprintln!("theme_catalogue_update_failed error={error}");
        }
        true
    });
    let appearance_changed = APPEARANCE_CLIENT.with(|held| {
        held.borrow_mut()
            .as_mut()
            .is_some_and(|client| client.poll(seeddesk_core::clock::behaviour()))
    });
    let changed = catalogue_changed || appearance_changed;
    if changed {
        particles::warm_theme_sprites();
    }
    changed
}

/// Describes the adopted snapshot without polling the worker or reading the preference store (a
/// published file does not prove this Client consumed it or released its input hold). Only exposes
/// connector keys admitted by `displays`.
pub(super) fn adopted_appearance_value(displays: &[DesktopDisplay]) -> WidgetValue {
    let unknown = || WidgetValue::Resource {
        namespace: String::new(),
        identity: String::new(),
        incarnation: String::new(),
        complete: false,
    };
    APPEARANCE_CLIENT.with(|held| {
        let held = held.borrow();
        let Some(client) = held.as_ref() else {
            return unknown();
        };
        let snapshot = client.snapshot();
        if snapshot.validate().is_err()
            || snapshot
                .preferences
                .outputs
                .keys()
                .any(|name| !displays.iter().any(|display| display.name == *name))
        {
            return unknown();
        }
        let namespace = "appearance.adopted".to_owned();
        let identity = serde_json::to_string(snapshot).expect("appearance snapshot serializes");
        let incarnation = if client.settling() {
            "settling"
        } else {
            "settled"
        }
        .to_owned();
        if namespace.len() + identity.len() + incarnation.len()
            > seeddesk_core::widget_inspection::MAX_WIDGET_VALUE_BYTES
        {
            return unknown();
        }
        WidgetValue::Resource {
            namespace,
            identity,
            incarnation,
            complete: true,
        }
    })
}

/// Which theme the adopted appearance draws with, in the words the broker's
/// performance record may use for it.
pub(super) fn theme_tag() -> seeddesk_core::desktop_protocol::ThemeTag {
    theme_tag_of(visual::current().preferences.theme.as_str())
}

/// Maps a preference to a `ThemeTag`: shipped names map directly, `repository:` prefixes to
/// `AssetRepository`, and others to unknown. Judging repository references by prefix alone ensures
/// even malformed ones never leak repository or theme names.
pub(super) fn theme_tag_of(preference: &str) -> seeddesk_core::desktop_protocol::ThemeTag {
    use seeddesk_core::desktop_protocol::ThemeTag;
    if preference.starts_with("repository:") {
        return ThemeTag::AssetRepository;
    }
    match visual::theme::ThemeName::new(preference) {
        Ok(name)
            if name.is_shipped() && seeddesk_core::performance::valid_sample_name(preference) =>
        {
            ThemeTag::BuiltIn(preference.to_owned())
        }
        _ => ThemeTag::Unknown,
    }
}

#[cfg(test)]
#[path = "appearance_held_poll_tests.rs"]
mod appearance_held_poll_tests;
#[cfg(test)]
#[path = "appearance_observation_tests.rs"]
mod appearance_observation_tests;
#[cfg(test)]
#[path = "daylight_tests.rs"]
mod daylight_tests;

#[cfg(test)]
#[path = "repository_theme_tests.rs"]
mod repository_theme_tests;

fn answer(request: u64, reply: Reply) -> DesktopAction {
    json_service_reply(request, reply)
}

fn unavailable(reason: impl Into<String>) -> Reply {
    Reply::Unavailable {
        reason: reason.into(),
    }
}

pub(super) fn handle_appearance_service(
    state: &DesktopState,
    request: u64,
    owner: DesktopApplicationInstance,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let call = serde_json::from_slice::<Request>(body);
    let Ok(call) = call else {
        return answer(
            request,
            unavailable(
                "Settings sent a request this desktop could not read. Close and reopen it.",
            ),
        );
    };
    if descriptor || call.service != "appearance" || call.version != 1 {
        return answer(
            request,
            unavailable("Settings and the desktop need matching versions."),
        );
    }
    let reply = match call.operation {
        Operation::Query => {
            advance_queries_with(start_query);
            let wanted = match (store(), next_appearance_job()) {
                (Ok(store), Some(id)) => QueryWanted {
                    id,
                    owner,
                    store,
                    superseded: Vec::new(),
                },
                (Err(reason), _) => return answer(request, unavailable(reason)),
                (_, None) => return answer(request, unavailable("The appearance operation cannot be started. Close and reopen Settings.")),
            };
            let id = wanted.id;
            queue_appearance_query(wanted);
            advance_queries_with(start_query);
            Reply::Pending { job: id }
        },
        Operation::Poll { job } => {
            let reply = poll_reply(state, owner, job);
            // Holds one Poll per owner so one app cannot exhaust the broker's shared
            // waiting-request budget for all apps. Holds the newer Poll and answers the older
            // Pending (unseen by sequential callers).
            if matches!(reply, Reply::Pending { .. }) {
                let older = HELD_POLLS.with(|held| {
                    let mut held = held.borrow_mut();
                    let older = held
                        .iter()
                        .position(|poll| poll.owner == owner && poll.job == job)
                        .map(|index| held.remove(index));
                    held.push(HeldPoll {
                        request,
                        owner,
                        job,
                        since: seeddesk_core::clock::behaviour(),
                    });
                    older
                });
                return older.map_or(DesktopAction::None, |older| {
                    held_answer(older.request, Reply::Pending { job })
                });
            }
            reply
        }
        operation => APPEARANCE_JOB.with(|held| {
            let mut held = held.borrow_mut();
            if !appearance_job_free(&mut held) {
                return unavailable("Another appearance change is still being prepared. Wait for it to finish, then try again.");
            }
            let store = match store() { Ok(store) => store, Err(reason) => return unavailable(reason) };
            let Some(id) = next_appearance_job() else { return unavailable("The appearance operation cannot be started. Close and reopen Settings."); };
            let (sender, result) = mpsc::sync_channel(1);
            // Only the broker's displays travel to the worker thread; the
            // generation's private states stay on this one.
            let background_state = state.public().clone();
            let known_themes = visual::theme::repository::available();
            let started = thread::Builder::new().name("appearance-write".into()).spawn(move || {
                visual::theme::repository::adopt_available(known_themes);
                // Apply runs off the event thread. Resolve repository choices
                // against installed data here, rather than that thread's default catalogue.
                if let Some(home) = session_home() {
                    let mut catalogue = visual::theme::repository::CatalogueCache::new(home.to_owned());
                    catalogue.refresh();
                    if catalogue.error().is_none() { visual::theme::repository::adopt_available(catalogue.snapshot()); }
                }
                let reply = match operation {
                    Operation::Apply { expected, preferences } => {
                        validate_images(&store, &preferences)
                            .and_then(|()| prepare_background_change(&background_state, &preferences, &store))
                            .and_then(|()| commit_preferences(&store, expected, preferences))
                            .map(|snapshot| Reply::Saved { snapshot })
                    }
                    Operation::Import { path } => import_image(&store, &path),
                    _ => unreachable!("query and poll are answered without a worker"),
                }.unwrap_or_else(unavailable);
                let _ = sender.send(reply);
                // A Poll held for this answer is answered on the wake it rings.
                crate::desktop::ring_doorbell();
            });
            if let Err(error) = started { return unavailable(format!("The appearance change could not be started: {error}")); }
            replace_appearance_job(&mut held, Job { id, owner, result, completed: None, taken: false });
            Reply::Pending { job: id }
        }),
    };
    answer(request, reply)
}

/// Builds screen info for Settings: place/size use the logical layout rectangle, while resolution
/// uses scanout mode because `logical * scale` is off-by-one wherever division rounded. Mirrored
/// screens are excluded since they share their source's background.
fn screens(displays: &[DesktopDisplay], outputs: &[Rect], selection: Point) -> Vec<Output> {
    displays
        .iter()
        .zip(outputs)
        .filter(|(display, _)| display.mirror_of.is_none())
        .map(|(display, output)| {
            let (pixel_width, pixel_height) = display
                .orientation
                .size(display.mode.width, display.mode.height);
            Output {
                name: display.name.clone(),
                x: output.x,
                y: output.y,
                width: output.width.max(0) as u32,
                height: output.height.max(0) as u32,
                pixel_width: pixel_width.max(0) as u32,
                pixel_height: pixel_height.max(0) as u32,
                scale_percent: display.scale_percent,
                selected: output.contains(selection),
            }
        })
        .collect()
}

/// Kernel lock covers revision check and publication across overlapping workers during generation
/// reload.
fn commit_preferences(
    store: &Store,
    expected: u64,
    preferences: visual::Preferences,
) -> std::result::Result<visual::Snapshot, String> {
    with_write_lock(store, |store| store.commit(expected, preferences))
}

/// Applies a Start quick-action theme choice on its own worker under the same lock used by Settings
/// saves, so concurrent changes never overwrite each other. Every app redraws when the reader
/// rings.
pub(super) fn choose_theme(reference: &str) {
    let Ok(name) = visual::theme::ThemeName::new(reference) else {
        return;
    };
    // A test never writes the appearance of whoever runs it.
    #[cfg(test)]
    {
        CHOSEN_THEME.with(|chosen| *chosen.borrow_mut() = Some(name.as_str().to_owned()));
    }
    #[cfg(not(test))]
    choose_theme_in_store(name);
}

#[cfg(test)]
thread_local! {
    pub(super) static CHOSEN_THEME: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(not(test))]
fn choose_theme_in_store(name: visual::theme::ThemeName) {
    let store = match store() {
        Ok(store) => store,
        Err(error) => {
            eprintln!("theme_choice_unavailable error={error}");
            return;
        }
    };
    let started = thread::Builder::new()
        .name("appearance-theme".into())
        .spawn(move || {
            let chosen = with_write_lock(&store, |store| {
                let snapshot = store.load()?;
                if snapshot.preferences.theme == name {
                    return Ok(());
                }
                let mut preferences = snapshot.preferences;
                preferences.theme = name;
                store.commit(snapshot.revision, preferences).map(|_| ())
            });
            if let Err(error) = chosen {
                eprintln!("theme_choice_failed error={error}");
            }
        });
    if let Err(error) = started {
        eprintln!("theme_choice_unstartable error={error}");
    }
}

fn with_write_lock<T>(
    store: &Store,
    write: impl FnOnce(&Store) -> std::result::Result<T, String>,
) -> std::result::Result<T, String> {
    with_preferences_lock(
        store,
        CrossProcessLockPurpose::AppearancePreferencesWrite,
        true,
        write,
    )
}

fn with_preferences_lock<T>(
    store: &Store,
    purpose: CrossProcessLockPurpose,
    nonblocking: bool,
    write: impl FnOnce(&Store) -> std::result::Result<T, String>,
) -> std::result::Result<T, String> {
    use seeddesk_core::lock_diagnostics::{self as locks, HeldFlock, LockMode, LockProvenance};
    store.prepare()?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(store.directory.join("write.lock"))
        .map_err(|error| {
            format!("The appearance preferences could not be protected while saving: {error}")
        })?;
    let lock = match HeldFlock::acquire(lock, LockMode::Exclusive, nonblocking, purpose)
        .map_err(|error| error.to_string())?
    {
        Ok(lock) => lock,
        Err((lock, _contended_or_interrupted)) => {
            eprintln!(
                "appearance write contended: requested={}, published={:?}",
                purpose.as_str(),
                locks::read_lock_context(&lock)
            );
            return Err("Another appearance change is being saved. Wait a moment, reload the current choices, then try again.".into());
        }
    };
    if let Err(error) = locks::publish_lock_context(
        lock.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    ) {
        eprintln!("could not publish appearance lock acquisition context: {error}");
    }
    let written = write(store);
    drop(lock);
    written
}

fn validate_images(
    store: &Store,
    preferences: &visual::Preferences,
) -> std::result::Result<(), String> {
    preferences.validate()?;
    let independent = match &preferences.lock_background {
        visual::LockBackground::Desktop => None,
        visual::LockBackground::Independent(background) => Some(background),
    };
    let mut checked = BTreeSet::new();
    for background in std::iter::once(&preferences.background)
        .chain(preferences.outputs.values())
        .chain(independent)
    {
        if let visual::Background::Image { asset, .. } = background {
            if checked.insert(asset) {
                Image::read(&store.directory.join(format!("{asset}.rgba")))?;
            }
        }
    }
    Ok(())
}

/// The supervisor owns publication. A stopped or timed-out decoder cannot
/// change a preference or publish an asset after its caller reports failure.
fn import_image(store: &Store, path: &str) -> std::result::Result<Reply, String> {
    if path.len() > 4096 || !Path::new(path).is_absolute() || path.contains('\0') {
        return Err("Choose an image using its full local path.".into());
    }
    // Acquire write lock blocking (held briefly) so leftover scratch cleanup cannot race a live
    // import creating its lease.
    let scratch = with_preferences_lock(
        store,
        CrossProcessLockPurpose::AppearancePreferencesWrite,
        false,
        |store| crate::appearance_import::Scratch::claim(&store.directory),
    )?;
    crate::appearance_import::prepare(path, scratch.path())?;
    let staged = scratch.path().join("image.rgba");
    adopt_prepared_image(store, &staged)
}

#[cfg(test)]
mod import_tests {
    use super::*;

    #[test]
    fn an_import_removes_a_dead_imports_scratch_folder_and_leaves_none_of_its_own() {
        let _serial = crate::appearance_import::IMPORT_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fixture = tempfile::tempdir().unwrap();
        let store = Store::new(fixture.path().join("appearance"));
        store.prepare().unwrap();
        let leftover = store.directory.join(".import-leftover");
        fs::create_dir(&leftover).unwrap();
        // Its lease is there, and nothing holds it any more.
        seeddesk_atomic_file::write(leftover.join("lease"), b"").unwrap();
        seeddesk_atomic_file::write(leftover.join("decoded.png"), b"left over").unwrap();
        let source = fixture.path().join("picture.ppm");
        seeddesk_atomic_file::write(&source, b"P6\n1 1\n255\n\0\0\xff").unwrap();
        let Reply::Imported {
            asset,
            width,
            height,
        } = import_image(&store, source.to_str().unwrap()).unwrap()
        else {
            panic!("the import did not answer with an image");
        };
        assert_eq!((width, height), (1, 1));
        let image = Image::read(&store.directory.join(format!("{asset}.rgba"))).unwrap();
        assert_eq!(image.pixels, [0, 0, 255, 255]);
        let scratch = fs::read_dir(&store.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.as_encoded_bytes().starts_with(b".import-"))
            .collect::<Vec<_>>();
        assert!(scratch.is_empty(), "{scratch:?}");
    }
}

/// Install the native image the existing disposable decoder already produced.
/// This is also Wallpaper's ingress: it never decodes the source a second time.
pub(super) fn adopt_prepared_image(
    store: &Store,
    staged: &Path,
) -> std::result::Result<Reply, String> {
    let image = Image::read(staged)?;
    let asset = uuid::Uuid::new_v4().simple().to_string();
    let destination = store.directory.join(format!("{asset}.rgba"));
    if staged.starts_with(&store.directory) {
        std::fs::rename(staged, &destination)
            .map_err(|error| format!("The background image could not be kept: {error}"))?;
    } else {
        store.prepare()?;
        let mut kept = tempfile::NamedTempFile::new_in(&store.directory)
            .map_err(|error| format!("The background image could not be kept: {error}"))?;
        image.write(kept.as_file_mut())?;
        kept.persist(&destination)
            .map_err(|error| format!("The background image could not be kept: {error}"))?;
    }
    if let Err(error) =
        std::fs::File::open(&store.directory).and_then(|directory| directory.sync_all())
    {
        let _ = fs::remove_file(&destination);
        return Err(format!("The background image could not be kept reliably. Your previous background remains in use: {error}"));
    }
    Ok(Reply::Imported {
        asset,
        width: image.width,
        height: image.height,
    })
}

/// Run on Wallpaper's bounded background worker after fresh consent. The same
/// lock, native image checks, display budgets and publication serve Settings.
pub(super) fn apply_prepared_wallpaper(
    state: &ProtocolDesktopState,
    staged: &Path,
    target: portal::WallpaperTarget,
    permit: &crate::portal_documents::wallpaper::CommitPermit,
    helper: &seeddesk_core::desktop_protocol::DesktopServiceProcess,
) -> std::result::Result<(), String> {
    let helper_alive = || {
        fs::read_to_string(format!("/proc/{}/stat", helper.pid))
            .ok()
            .and_then(|stat| seeddesk_core::session_control::process_start_ticks(&stat).ok())
            == Some(helper.start_ticks)
    };
    if !helper_alive() {
        return Err("The application preparing the background has ended.".into());
    }
    let store = store()?;
    with_write_lock(&store, |store| {
        let snapshot = store.load()?;
        let Reply::Imported { asset, .. } = adopt_prepared_image(store, staged)? else {
            unreachable!("native image adoption returns an asset")
        };
        let mut publication_started = false;
        let result = (|| {
            let mut preferences = snapshot.preferences;
            let background = visual::Background::Image {
                asset: asset.clone(),
                placement: visual::Placement::Fill,
                position: [500, 500],
                backing: [18, 22, 28],
            };
            crate::portal_documents::wallpaper::apply_target(&mut preferences, target, background)
                .map_err(|error| error.to_string())?;
            validate_images(store, &preferences)?;
            prepare_background_change(state, &preferences, store)?;
            if !helper_alive() || !permit.claim() {
                return Err("The background request was cancelled.".into());
            }
            publication_started = true;
            store.commit(snapshot.revision, preferences)?;
            Ok(())
        })();
        if result.is_err() && !publication_started {
            let _ = fs::remove_file(store.directory.join(format!("{asset}.rgba")));
        }
        result
    })
}

/// Set XIM IM module only when an IME is active so X11 GTK/Chromium route through XMODIFIERS
/// instead of GTK's default UTF-8 composer.
pub(super) fn desktop_x_settings(
    state: &DesktopState,
) -> BTreeMap<String, seeddesk_core::desktop_protocol::DesktopXSetting> {
    let mut settings = appearance_x_settings();
    if chosen_input_method(state).is_some() {
        settings.insert(
            "Gtk/IMModule".into(),
            seeddesk_core::desktop_protocol::DesktopXSetting::String("xim".into()),
        );
    }
    settings
}

/// X server ownership stays with the broker; all preference decisions live in
/// this replaceable generation. The DPI values control typography separately
/// from the immutable device coordinate scale.
pub(super) fn appearance_x_settings(
) -> BTreeMap<String, seeddesk_core::desktop_protocol::DesktopXSetting> {
    x_settings_naming(installed_x_cursor_theme().as_deref())
}

pub(super) fn x_settings_naming(
    cursor_theme: Option<&str>,
) -> BTreeMap<String, seeddesk_core::desktop_protocol::DesktopXSetting> {
    use seeddesk_core::desktop_protocol::DesktopXSetting as Setting;
    let snapshot = visual::current();
    let preferences = &snapshot.preferences;
    let fonts = crate::appearance::theme_fonts::active();
    let font = crate::appearance::theme_fonts::interface_font_name(&snapshot, fonts.is_some());
    let dpi = 96 * 1024 * preferences.text_size.percent() as i32 / 100;
    let mut settings = BTreeMap::from([
        (
            "Net/ThemeName".into(),
            Setting::String(crate::appearance::gtk_theme::active_name()),
        ),
        ("Gtk/FontName".into(), Setting::String(format!("{font} 10"))),
        (
            "Gtk/DecorationLayout".into(),
            Setting::String(crate::appearance::WINDOW_BUTTON_LAYOUT.into()),
        ),
        ("Gdk/UnscaledDPI".into(), Setting::Integer(dpi)),
        // GTK 3 reads it as `gtk-enable-animations`: off while the person
        // asked for reduced motion.
        (
            "Gtk/EnableAnimations".into(),
            Setting::Integer(i32::from(!preferences.reduced_motion)),
        ),
        ("Xft/DPI".into(), Setting::DeviceScaledInteger(dpi)),
        // Device-scaled for GTK3 and Chromium (which queries GTK before Xcursor.size, overriding
        // settings.ini); GTK4 divides by scale.
        (
            "Gtk/CursorThemeSize".into(),
            Setting::DeviceScaledInteger(x_cursor_size()),
        ),
    ]);
    // Bumping Fontconfig/Timestamp triggers live fontconfig reloads in running GTK apps (omitted
    // when 0).
    let serial = crate::appearance::theme_fonts::serial(fonts.as_deref());
    if serial != 0 {
        settings.insert("Fontconfig/Timestamp".into(), Setting::Integer(serial));
    }
    // Chromium reads Gtk/CursorThemeName before Xcursor.theme.
    if let Some(theme) = cursor_theme {
        settings.insert(
            "Gtk/CursorThemeName".into(),
            Setting::String(theme.to_owned()),
        );
    }
    settings
}

/// Nominal X11 cursor size (24 desktop px), matching the desktop's `CURSOR_POLYGON` arrow height
/// including outline. Resolved into each server's device pixels across every toolkit cursor-size
/// channel.
pub(super) const X_CURSOR_SIZE: i32 = 24;

pub(super) fn x_cursor_size() -> i32 {
    let percent = i32::try_from(seeddesk_ui::appearance::cursor_size().percent()).unwrap_or(100);
    X_CURSOR_SIZE * percent / 100
}

/// Publishes the private X server's X resource database in device pixels. Xcursor, Chromium, and Qt
/// read cursor size here rather than XSETTINGS, without which cursors render tiny on scaled
/// desktops.
pub(super) fn appearance_x_resources(
) -> BTreeMap<String, seeddesk_core::desktop_protocol::DesktopXResource> {
    x_resources_naming(installed_x_cursor_theme().as_deref())
}

/// Builds the X resource database naming `cursor_theme` once installed. Cursor size alone fails if
/// a toolkit finds no named theme, falling back to a fixed-size core cursor-font glyph.
pub(super) fn x_resources_naming(
    cursor_theme: Option<&str>,
) -> BTreeMap<String, seeddesk_core::desktop_protocol::DesktopXResource> {
    use seeddesk_core::desktop_protocol::DesktopXResource as Resource;
    let mut resources = BTreeMap::from([(
        "Xcursor.size".into(),
        Resource::DeviceScaledInteger(x_cursor_size()),
    )]);
    if let Some(theme) = cursor_theme {
        resources.insert("Xcursor.theme".into(), Resource::String(theme.to_owned()));
    }
    resources
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guards that both XSETTINGS and X resources carry the desktop-pixel cursor size (resolved per
    /// server into device pixels), because Chromium checks GTK's setting before X resources and
    /// stops at the first answer.
    #[test]
    fn x_programs_are_told_a_device_scaled_cursor_size() {
        use seeddesk_core::desktop_protocol::{DesktopXResource, DesktopXSetting};
        assert_eq!(
            appearance_x_resources().get("Xcursor.size"),
            Some(&DesktopXResource::DeviceScaledInteger(X_CURSOR_SIZE))
        );
        assert_eq!(
            appearance_x_settings().get("Gtk/CursorThemeSize"),
            Some(&DesktopXSetting::DeviceScaledInteger(X_CURSOR_SIZE))
        );
    }

    /// Guards that the cursor theme name is published on both channels only once installed: a
    /// toolkit told a missing theme name falls back to the core cursor font and does not look
    /// again.
    #[test]
    fn x_programs_are_told_the_desktops_cursor_theme_once_it_is_installed() {
        use seeddesk_core::desktop_protocol::{DesktopXResource, DesktopXSetting};
        let theme = "SeedDesk-0123456789abcdef";
        let resources = x_resources_naming(Some(theme));
        assert_eq!(
            resources.get("Xcursor.theme"),
            Some(&DesktopXResource::String(theme.to_owned()))
        );
        assert_eq!(
            resources.get("Xcursor.size"),
            Some(&DesktopXResource::DeviceScaledInteger(X_CURSOR_SIZE))
        );
        let settings = x_settings_naming(Some(theme));
        assert_eq!(
            settings.get("Gtk/CursorThemeName"),
            Some(&DesktopXSetting::String(theme.to_owned()))
        );
        assert_eq!(
            settings.get("Gtk/CursorThemeSize"),
            Some(&DesktopXSetting::DeviceScaledInteger(X_CURSOR_SIZE))
        );
        assert_eq!(
            x_resources_naming(None).keys().collect::<Vec<_>>(),
            ["Xcursor.size"]
        );
        assert!(!x_settings_naming(None).contains_key("Gtk/CursorThemeName"));
    }

    #[test]
    fn x_programs_are_told_whether_to_animate() {
        use seeddesk_core::desktop_protocol::DesktopXSetting;
        struct Restore(visual::Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                visual::adopt(self.0.clone());
            }
        }
        let _restore = Restore(visual::current());
        visual::adopt(visual::Snapshot::default());
        assert_eq!(
            x_settings_naming(None).get("Gtk/EnableAnimations"),
            Some(&DesktopXSetting::Integer(1))
        );
        let mut still = visual::Snapshot::default();
        still.preferences.reduced_motion = true;
        visual::adopt(still);
        assert_eq!(
            x_settings_naming(None).get("Gtk/EnableAnimations"),
            Some(&DesktopXSetting::Integer(0))
        );
    }

    fn display(
        name: &str,
        width: i32,
        height: i32,
        scale_percent: u32,
        orientation: DisplayOrientation,
    ) -> DesktopDisplay {
        let mode = DisplayMode {
            width,
            height,
            refresh_mhz: 60_000,
        };
        DesktopDisplay {
            adaptive_sync: Default::default(),
            adaptive_sync_state: Default::default(),
            physical: None,
            output_color: None,
            name: name.to_owned(),
            modes: vec![mode],
            mode,
            scale_percent,
            primary: false,
            orientation,
            mirror_of: None,
        }
    }

    #[test]
    fn a_scaled_screen_reports_its_own_pixels_beside_its_place_in_the_layout() {
        let displays = [
            display("card0-DP-1", 3840, 2160, 200, DisplayOrientation::Landscape),
            display("card0-DP-2", 3840, 2160, 200, DisplayOrientation::Portrait),
            display(
                "card0-HDMI-A-1",
                1366,
                768,
                150,
                DisplayOrientation::Landscape,
            ),
        ];
        let outputs = [
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            Rect {
                x: 1920,
                y: 0,
                width: 1080,
                height: 1920,
            },
            Rect {
                x: 3000,
                y: 0,
                width: 911,
                height: 512,
            },
        ];
        let screens = screens(&displays, &outputs, Point { x: 10.0, y: 10.0 });
        let sizes = screens
            .iter()
            .map(|screen| {
                (
                    screen.width,
                    screen.height,
                    screen.pixel_width,
                    screen.pixel_height,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sizes,
            [
                (1920, 1080, 3840, 2160),
                (1080, 1920, 2160, 3840),
                // Multiplying 911 back by 150% would say 1367.
                (911, 512, 1366, 768),
            ]
        );
        assert_eq!(
            screens
                .iter()
                .map(|screen| screen.selected)
                .collect::<Vec<_>>(),
            [true, false, false]
        );
    }

    #[test]
    fn a_mirrored_screen_is_not_offered_a_background_of_its_own() {
        let mut mirror = display("card0-DP-2", 1920, 1080, 100, DisplayOrientation::Landscape);
        mirror.mirror_of = Some("card0-DP-1".to_owned());
        let displays = [
            display("card0-DP-1", 1920, 1080, 100, DisplayOrientation::Landscape),
            mirror,
        ];
        let output = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let screens = screens(&displays, &[output, output], Point { x: -1.0, y: -1.0 });
        assert_eq!(
            screens
                .iter()
                .map(|screen| screen.name.as_str())
                .collect::<Vec<_>>(),
            ["card0-DP-1"]
        );
    }
}

#[cfg(test)]
mod query_tests {
    use super::*;

    #[test]
    fn appearance_queries_keep_each_owner_and_only_its_latest_waiting_query() {
        let owner = DesktopApplicationInstance::Launch { serial: 1 };
        let other = DesktopApplicationInstance::Launch { serial: 2 };
        let (sender, result) = mpsc::sync_channel(1);
        APPEARANCE_QUERY.with(|held| {
            *held.borrow_mut() = vec![QueryJob {
                id: 1,
                owner: Some(owner),
                superseded: Vec::new(),
                result,
                completed: None,
            }]
        });
        APPEARANCE_QUERY_WAITING.with(|held| held.borrow_mut().clear());
        queue_appearance_query(QueryWanted {
            id: 2,
            owner,
            store: Store::new(PathBuf::from("/not-read")),
            superseded: Vec::new(),
        });
        queue_appearance_query(QueryWanted {
            id: 3,
            owner,
            store: Store::new(PathBuf::from("/not-read")),
            superseded: Vec::new(),
        });
        queue_appearance_query(QueryWanted {
            id: 4,
            owner: other,
            store: Store::new(PathBuf::from("/not-read")),
            superseded: Vec::new(),
        });
        let (other_sender, other_result) = mpsc::sync_channel(1);
        let mut other_result = Some(other_result);
        advance_queries_with(|wanted| {
            assert_eq!(wanted.owner, other);
            assert_eq!(wanted.id, 4);
            QueryJob {
                id: wanted.id,
                owner: Some(wanted.owner),
                superseded: wanted.superseded,
                result: other_result.take().unwrap(),
                completed: None,
            }
        });
        let state = crate::desktop::tests::desk_state();
        let point = Point { x: 0.0, y: 0.0 };
        // The read still running and the Query the latest replaced are
        // both waited for: each is answered, never told it was replaced.
        for id in [1, 2, 3] {
            assert!(
                matches!(
                    query_reply(&state, point, owner, id),
                    Some(Reply::Pending { job }) if job == id
                ),
                "{id}"
            );
        }
        sender.send(Ok(visual::Snapshot::default())).unwrap();
        let (latest_sender, latest_result) = mpsc::sync_channel(1);
        let mut latest_result = Some(latest_result);
        advance_queries_with(|wanted| {
            assert_eq!(wanted.owner, owner);
            assert_eq!(wanted.id, 3);
            QueryJob {
                id: wanted.id,
                owner: Some(wanted.owner),
                superseded: wanted.superseded,
                result: latest_result.take().unwrap(),
                completed: None,
            }
        });
        assert!(APPEARANCE_QUERY_WAITING.with(|held| held.borrow().is_empty()));
        latest_sender.send(Ok(visual::Snapshot::default())).unwrap();
        other_sender.send(Ok(visual::Snapshot::default())).unwrap();
        advance_queries_with(|_| panic!("both owners already have their own reads"));
        // The earlier Queries the latest replaced are answered with its
        // snapshot, the same current one they asked for.
        for id in [1, 2, 3] {
            assert!(
                matches!(
                    query_reply(&state, point, owner, id),
                    Some(Reply::Current { .. })
                ),
                "{id}"
            );
        }
        assert!(matches!(
            query_reply(&state, point, other, 4),
            Some(Reply::Current { .. })
        ));
        appearance_owner_exited(owner);
        assert!(matches!(
            query_reply(&state, point, other, 4),
            Some(Reply::Current { .. })
        ));
        appearance_owner_exited(other);
        advance_queries_with(|_| panic!("closed owners have no queued reads"));
        assert!(APPEARANCE_QUERY.with(|held| held.borrow().is_empty()));
    }
    /// A Query answers for at most the four earlier Queries of its owner's
    /// it replaced, the most recent ones; an older one is not answered by it.
    #[test]
    fn a_query_answers_for_a_bounded_number_of_earlier_ones() {
        APPEARANCE_QUERY.with(|held| held.borrow_mut().clear());
        APPEARANCE_QUERY_WAITING.with(|held| held.borrow_mut().clear());
        let owner = DesktopApplicationInstance::Launch { serial: 51 };
        for id in 1..=6 {
            queue_appearance_query(QueryWanted {
                id,
                owner,
                store: Store::new(PathBuf::from("/not-read")),
                superseded: Vec::new(),
            });
        }
        let superseded = APPEARANCE_QUERY_WAITING.with(|held| {
            let held = held.borrow();
            assert_eq!(held.len(), 1);
            assert_eq!(held[0].id, 6);
            held[0].superseded.clone()
        });
        assert_eq!(superseded, [2, 3, 4, 5]);
        assert_eq!(superseded.len(), MAX_SUPERSEDED_QUERIES);
        let state = crate::desktop::tests::desk_state();
        let point = Point { x: 0.0, y: 0.0 };
        assert!(query_reply(&state, point, owner, 1).is_none());
        assert!(matches!(
            query_reply(&state, point, owner, 2),
            Some(Reply::Pending { job: 2 })
        ));
        APPEARANCE_QUERY_WAITING.with(|held| held.borrow_mut().clear());
    }

    #[test]
    fn an_orphaned_appearance_read_is_reused_by_the_next_owner() {
        APPEARANCE_QUERY.with(|held| held.borrow_mut().clear());
        APPEARANCE_QUERY_WAITING.with(|held| held.borrow_mut().clear());
        let first = DesktopApplicationInstance::Launch { serial: 21 };
        let next = DesktopApplicationInstance::Launch { serial: 22 };
        let (sender, result) = mpsc::sync_channel(1);
        APPEARANCE_QUERY.with(|held| {
            held.borrow_mut().push(QueryJob {
                id: 41,
                owner: Some(first),
                superseded: Vec::new(),
                result,
                completed: None,
            })
        });
        appearance_owner_exited(first);
        queue_appearance_query(QueryWanted {
            id: 42,
            owner: next,
            store: Store::new(PathBuf::from("/not-read")),
            superseded: Vec::new(),
        });
        advance_queries_with(|_| panic!("the next owner reuses the stuck reader"));
        let state = crate::desktop::tests::desk_state();
        let point = Point { x: 0.0, y: 0.0 };
        assert!(query_reply(&state, point, first, 41).is_none());
        assert!(matches!(
            query_reply(&state, point, next, 42),
            Some(Reply::Pending { job: 42 })
        ));
        assert_eq!(APPEARANCE_QUERY.with(|held| held.borrow().len()), 1);
        sender.send(Ok(visual::Snapshot::default())).unwrap();
        advance_queries_with(|_| panic!("completion starts no new reader"));
        assert!(matches!(
            query_reply(&state, point, next, 42),
            Some(Reply::Current { .. })
        ));
        appearance_owner_exited(next);
        advance_queries_with(|_| panic!("the completed orphan is retired"));
        assert!(APPEARANCE_QUERY.with(|held| held.borrow().is_empty()));
    }
}
